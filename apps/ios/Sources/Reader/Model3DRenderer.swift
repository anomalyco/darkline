import CoreGraphics
import Foundation
import Metal
import QuartzCore
import ReaderFFI
import UIKit
import os
import simd

/// One 3D viewport's Metal state: the five pipelines, the frame-uniform ring and the GPU copy of
/// one `Scene3D`.
///
/// All of it is main-actor: encoding the 10-30 draws a model needs is ~100-200 µs on an A-series
/// GPU, and a render thread would add cross-actor hops for resize and teardown plus races with a
/// page turn for no gain (Research #19, "Pacing"). The draw list, the mode flags and the lighting
/// are resolved exactly as crates/render-3d does for the desktop and the web, so the shader here
/// needs no mode switch: see `Shaders.metal`.
@MainActor
final class Model3DRenderer {
    /// Which pipeline a draw uses. The five come from the two fragment entry points in Shaders.metal.
    enum Pipeline: Hashable {
        /// Depth write, no blend.
        case opaque
        /// Depth test, no depth write, premultiplied blend.
        case transparent
        /// Depth only, for `HiddenWireframe`'s hidden-line removal.
        case depthOnly
        /// Line list over the depth buffer.
        case lines
        /// Point list over the depth buffer.
        case points
    }

    /// What a draw indexes.
    enum Source: Hashable {
        case triangles, lines, points
        case edges, creases
        case boxEdges, boxFaces
    }

    /// Bytes per vertex: the core's `Reader3DVertex`, 36 with no padding.
    static let vertexStride = 36
    /// Bytes of the frame block (`Frame3D` in Shaders.metal).
    static let frameSize = 368
    /// Bytes of one draw block.
    static let drawSize = 128
    /// The frame block's buffer: 512 bytes, so one block sits at a 256-byte aligned offset with
    /// room to spare (the simulator's constant-buffer rule, and the natural size on the device).
    private static let frameBufferSize = 512
    /// Three frames in flight, each with its own frame block: at 120 Hz nothing ever waits.
    private static let maxInFlight = 3
    /// The depth nudge outlines get, in clip-space z per `w`: about one 24-bit depth step at a
    /// 1:1000 near/far ratio, enough to keep a wire off the face it traces (the wgsl's value).
    private static let outlineBias: Float = 1.0e-4
    /// `ShadedIllustration` lifts the shaded colour by this much, the mode's whole point.
    private static let illustrationLift: Float = 0.35
    /// A face a bounding-box mode paints flat (`/FC`). The camera record carries no per-annotation
    /// style yet, so this is the wgsl renderer's default.
    private static let faceColor = SIMD4<Float>(0.75, 0.75, 0.75, 1)
    /// `/AC`: edges and points that follow the artwork (the wgsl renderer's default, black).
    private static let auxColor = SIMD4<Float>(0, 0, 0, 1)

    let device: MTLDevice
    private let queue: MTLCommandQueue
    private let pipelines: [Pipeline: MTLRenderPipelineState]
    private let depthWrite: MTLDepthStencilState
    private let depthRead: MTLDepthStencilState
    private let sampler: MTLSamplerState
    private let whiteTexture: MTLTexture
    private var frameBuffers: [MTLBuffer] = []
    private let inFlight = DispatchSemaphore(value: Model3DRenderer.maxInFlight)
    private var frameIndex = 0
    /// 4x MSAA on a device that has it, 1x in the simulator (an Apple family 2 device, and the
    /// gate never measures GPU timing there).
    private let samples: Int

    private var scene: Scene3D?
    private var gpu: GPU?
    private var textures: [TextureSlot] = []
    private var msaaTexture: MTLTexture?
    private var depthTexture: MTLTexture?
    private var attachmentSize = CGSize.zero
    private var viewport = CGSize.zero
    private static let log = Logger(subsystem: Perf.subsystem, category: "model3d")

    // MARK: - Setup

    init?(device: MTLDevice) {
        guard let queue = device.makeCommandQueue(),
              let library = device.makeDefaultLibrary(),
              let sampler = Self.makeSampler(device),
              let white = Self.makeWhiteTexture(device) else { return nil }
        let samples = Self.sampleCount(device)
        guard let pipelines = Self.makePipelines(device: device, library: library, samples: samples),
              let depthWrite = Self.makeDepthState(device, write: true),
              let depthRead = Self.makeDepthState(device, write: false) else { return nil }
        self.device = device
        self.queue = queue
        self.pipelines = pipelines
        self.depthWrite = depthWrite
        self.depthRead = depthRead
        self.sampler = sampler
        self.whiteTexture = white
        self.samples = samples
        for _ in 0..<Self.maxInFlight {
            guard let buffer = device.makeBuffer(length: Self.frameBufferSize, options: .storageModeShared) else { return nil }
            frameBuffers.append(buffer)
        }
        assert(MemoryLayout<Frame3DUniforms>.stride == Self.frameSize, "Frame3D drifted from Shaders.metal")
        assert(MemoryLayout<Draw3DUniforms>.stride == Self.drawSize, "Draw3D drifted from Shaders.metal")
    }

    /// Gives back the model's GPU copy: buffers, textures and the MSAA/depth attachments. The
    /// pipelines, sampler and uniform ring stay (they cost nothing per scene and rebuilding them
    /// on every page turn would make a turn slower for no memory worth having).
    func releaseGPU() {
        gpu = nil
        scene = nil
        textures = []
        msaaTexture = nil
        depthTexture = nil
        attachmentSize = .zero
    }

    /// Drops what a memory warning can rebuild: uploaded textures and the attachments. A live
    /// viewport keeps its geometry, so the next frame only re-decodes what it draws.
    func releaseTransientResources() {
        textures = []
        msaaTexture = nil
        depthTexture = nil
        attachmentSize = .zero
    }

    // MARK: - Rendering

    /// Draw one frame of `scene` into `layer`'s next drawable, on demand. Returns false when there
    /// was no drawable (the layer is out of them, or has no size). `ground`: the viewer's own
    /// colour (linear RGBA) under a view that names no `/BG`, where the core's white would be a
    /// slab of paper in the dark; nil keeps the white.
    @discardableResult
    func render(_ scene: Scene3D, into layer: CAMetalLayer, ground: SIMD4<Float>? = nil) -> Bool {
        let size = layer.drawableSize
        guard size.width >= 1, size.height >= 1 else { return false }
        if self.scene !== scene {
            self.scene = scene
            gpu = upload(scene)
            textures = []
            if gpu == nil { Self.log.error("the model's GPU buffers did not allocate") }
        }
        guard let gpu else { return false }
        let width = Int(size.width), height = Int(size.height)
        if viewport != size {
            scene.resize(width: width, height: height)
            viewport = size
        }
        let camera = Camera(scene.camera())
        let batches = batches(scene: scene, camera: camera)
        let commands = commands(scene: scene, camera: camera, batches: batches, gpu: gpu)
        let frame = frameUniforms(camera)
        let background = (camera.hasBackground ? nil : ground) ?? camera.background
        layer.isOpaque = background.w >= 0.999

        guard let drawable = layer.nextDrawable() else { return false }
        guard inFlight.wait(timeout: .now() + 0.5) == .success else { return false }
        var handedOff = false
        defer { if !handedOff { inFlight.signal() } }
        guard let commandBuffer = queue.makeCommandBuffer() else { return false }
        commandBuffer.label = "model3d"

        var uniforms = frame
        let slot = frameIndex
        frameIndex = (frameIndex + 1) % Self.maxInFlight
        memcpy(frameBuffers[slot].contents(), &uniforms, Self.frameSize)

        // Textures decode and upload before the pass; a mipmap blit is a separate encoder on the
        // same command buffer (and the simulator never gets mipmaps).
        var textureIndices = Set<Int>()
        for command in commands where command.count > 0 {
            if let texture = command.texture { textureIndices.insert(texture) }
        }
        uploadTextures(textureIndices, scene: scene, commandBuffer: commandBuffer)
        guard let attachments = attachments(color: drawable.texture) else { return false }

        let pass = MTLRenderPassDescriptor()
        let color = pass.colorAttachments[0]!
        color.texture = attachments.color
        color.resolveTexture = attachments.resolve ? drawable.texture : nil
        color.loadAction = .clear
        color.storeAction = attachments.resolve ? .multisampleResolve : .store
        color.clearColor = Self.clearColor(background)
        let depth = pass.depthAttachment!
        depth.texture = attachments.depth
        depth.loadAction = .clear
        depth.clearDepth = 1
        depth.storeAction = .dontCare
        guard let encoder = commandBuffer.makeRenderCommandEncoder(descriptor: pass) else { return false }
        encoder.label = "model3d"
        encoder.setViewport(MTLViewport(originX: 0, originY: 0, width: Double(width), height: Double(height),
                                        znear: 0, zfar: 1))
        encoder.setCullMode(.none)   // exported shells are open and their winding is not trustworthy
        encoder.setFrontFacing(.counterClockwise)
        encoder.setVertexBuffer(gpu.vertices, offset: 0, index: 0)
        encoder.setVertexBuffer(frameBuffers[slot], offset: 0, index: 1)
        encoder.setFragmentBuffer(frameBuffers[slot], offset: 0, index: 0)
        encoder.setFragmentSamplerState(sampler, index: 0)

        var current: Pipeline?
        for command in commands where command.count > 0 {
            if current != command.pipeline {
                encoder.setRenderPipelineState(pipelines[command.pipeline]!)
                encoder.setDepthStencilState(Self.readsDepth(command.pipeline) ? depthRead : depthWrite)
                current = command.pipeline
            }
            if Self.usesTexture(command.pipeline) {
                // Named apart from texture(for:): Xcode 26's compiler took the call for this constant.
                let bound = command.texture.flatMap { self.texture(for: $0) } ?? whiteTexture
                encoder.setFragmentTexture(bound, index: 0)
            }
            guard let indices = indexBuffer(command.source, gpu) else { continue }
            // The bounding-box modes index the unit cube's corners, not the model's vertices.
            encoder.setVertexBuffer(command.source == .boxFaces || command.source == .boxEdges
                                    ? gpu.boxVertices : gpu.vertices, offset: 0, index: 0)
            var draw = command.draw
            encoder.setVertexBytes(&draw, length: Self.drawSize, index: 2)
            encoder.setFragmentBytes(&draw, length: Self.drawSize, index: 1)
            encoder.drawIndexedPrimitives(type: Self.primitive(command.source),
                                          indexCount: command.count,
                                          indexType: .uint32,
                                          indexBuffer: indices,
                                          indexBufferOffset: command.first * MemoryLayout<UInt32>.stride)
        }
        encoder.endEncoding()
        commandBuffer.present(drawable)
        let semaphore = inFlight
        commandBuffer.addCompletedHandler { _ in semaphore.signal() }
        commandBuffer.commit()
        handedOff = true
        return true
    }

    // MARK: - GPU copy

    /// One scene's buffers and the per-node edge/crease slices and bounding boxes.
    private struct GPU {
        let vertices: MTLBuffer
        let triangles: MTLBuffer
        let lines: MTLBuffer
        let points: MTLBuffer
        let edges: MTLBuffer
        let creases: MTLBuffer
        let boxVertices: MTLBuffer
        let boxEdges: MTLBuffer
        let boxFaces: MTLBuffer
        let nodes: [NodeSlices]
    }

    private enum TextureSlot {
        case missing
        case failed
        case ready(MTLTexture)
    }

    private func upload(_ scene: Scene3D) -> GPU? {
        var vertexData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withVertexBytes { vertexData = ($0, $1) }
        var triangleData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withIndexBytes { triangleData = ($0, $1) }
        var lineData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withLineBytes { lineData = ($0, $1) }
        var pointData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withPointBytes { pointData = ($0, $1) }
        var edgeData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withEdgeBytes { edgeData = ($0, $1) }
        var creaseData: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withCreaseBytes { creaseData = ($0, $1) }

        let slices = nodeSlices(scene)
        // More than one node with geometry means the scene-wide edge list cannot be drawn per
        // node (its endpoints are in one node's object space), so nodeSlices made its own lists.
        guard let vertices = buffer(vertexData.0, vertexData.1, minimum: Self.vertexStride),
              let triangles = buffer(triangleData.0, triangleData.1, minimum: 4),
              let lines = buffer(lineData.0, lineData.1, minimum: 4),
              let points = buffer(pointData.0, pointData.1, minimum: 4),
              let edgeBuffer = slices.edges.map({ buffer($0) }) ?? buffer(edgeData.0, edgeData.1, minimum: 4),
              let creaseBuffer = slices.creases.map({ buffer($0) }) ?? buffer(creaseData.0, creaseData.1, minimum: 4),
              let box = boxGeometry() else { return nil }
        return GPU(vertices: vertices, triangles: triangles, lines: lines, points: points,
                   edges: edgeBuffer, creases: creaseBuffer, boxVertices: box.vertices,
                   boxEdges: box.edges, boxFaces: box.faces, nodes: slices.nodes)
    }

    private func buffer(_ pointer: UnsafeRawPointer?, _ bytes: Int, minimum: Int) -> MTLBuffer? {
        if let pointer, bytes > 0 {
            return device.makeBuffer(bytes: pointer, length: bytes, options: .storageModeShared)
        }
        return device.makeBuffer(length: minimum, options: .storageModeShared)
    }

    private func buffer(_ indices: [UInt32]) -> MTLBuffer? {
        guard !indices.isEmpty else { return device.makeBuffer(length: 4, options: .storageModeShared) }
        return indices.withUnsafeBytes { raw in
            device.makeBuffer(bytes: raw.baseAddress!, length: raw.count, options: .storageModeShared)
        }
    }

    private func indexBuffer(_ source: Source, _ gpu: GPU) -> MTLBuffer? {
        switch source {
        case .triangles: gpu.triangles
        case .lines: gpu.lines
        case .points: gpu.points
        case .edges: gpu.edges
        case .creases: gpu.creases
        case .boxEdges: gpu.boxEdges
        case .boxFaces: gpu.boxFaces
        }
    }

    /// One node's place in the shared buffers: its bounding box and its slices of the per-node
    /// edge and crease lists (crates/render-3d/src/scene.rs's `NodeInfo`).
    private struct NodeSlices {
        var box = matrix_identity_float4x4
        var edgeFirst = 0
        var edgeCount = 0
        var creaseFirst = 0
        var creaseCount = 0
    }

    /// The per-node edge and crease lists and every node's object-space AABB, the same split
    /// crates/render-3d/src/scene.rs makes: one node's scene uses the arena's welded lists as they
    /// are, several nodes get a copy each.
    private func nodeSlices(_ scene: Scene3D) -> (edges: [UInt32]?, creases: [UInt32]?, nodes: [NodeSlices]) {
        let nodes = scene.nodes
        let draws = scene.draws
        guard !nodes.isEmpty else { return (nil, nil, []) }
        let triangleNodes = Set(draws.filter { $0.topology == .triangles }.map(\.node))

        var triangles: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withIndexBytes { triangles = ($0, $1) }
        var lines: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withLineBytes { lines = ($0, $1) }
        var points: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withPointBytes { points = ($0, $1) }
        var vertices: (UnsafeRawPointer?, Int) = (nil, 0)
        scene.withVertexRecords { vertices = ($0, $1) }
        let reader = VertexReader(vertices.0, vertices.1)

        func indexReader(_ topology: Draw3D.Topology) -> IndexReader {
            switch topology {
            case .triangles: IndexReader(triangles.0, triangles.1 / 4)
            case .lines: IndexReader(lines.0, lines.1 / 4)
            case .points: IndexReader(points.0, points.1 / 4)
            }
        }

        var slices = nodes.indices.map { _ in NodeSlices() }
        for (i, _) in nodes.enumerated() {
            var low = SIMD3<Float>(repeating: .greatestFiniteMagnitude)
            var high = SIMD3<Float>(repeating: -.greatestFiniteMagnitude)
            var any = false
            for draw in draws where draw.node == i {
                let indices = indexReader(draw.topology)
                for k in 0..<draw.indexCount {
                    let p = reader.position(Int(indices.at(draw.firstIndex + k)))
                    low = simd_min(low, p)
                    high = simd_max(high, p)
                    any = true
                }
            }
            if any {
                let size = high - low
                slices[i].box = simd_float4x4(columns: (SIMD4(size.x, 0, 0, 0), SIMD4(0, size.y, 0, 0),
                                                        SIMD4(0, 0, size.z, 0), SIMD4(low.x, low.y, low.z, 1)))
            }
        }

        if triangleNodes.count <= 1 {
            if let owner = nodes.indices.first(where: { i in
                draws.contains { $0.node == i && $0.topology == .triangles }
            }) {
                slices[owner].edgeFirst = 0
                slices[owner].edgeCount = scene.edgeIndexCount
                slices[owner].creaseFirst = 0
                slices[owner].creaseCount = scene.creaseIndexCount
            }
            return (nil, nil, slices)
        }

        // Weld by position, as the core's own edge builder does: the vertex buffer repeats a
        // corner per face for flat normals, but a wireframe shares the edge.
        var creaseKeys: Set<EdgeKey> = []
        scene.withCreaseBytes { pointer, bytes in
            guard let pointer, bytes > 0 else { return }
            let count = bytes / 4
            for pair in stride(from: 0, to: count - 1, by: 2) {
                creaseKeys.insert(EdgeKey(reader.position(Int(Self.index(pointer, pair))),
                                          reader.position(Int(Self.index(pointer, pair + 1)))))
            }
        }
        var edges: [UInt32] = []
        var creases: [UInt32] = []
        for i in nodes.indices {
            let edgeFirst = edges.count, creaseFirst = creases.count
            var seen: Set<EdgeKey> = []
            let indices = indexReader(.triangles)
            for draw in draws where draw.node == i && draw.topology == .triangles {
                for t in stride(from: 0, to: draw.indexCount - 2, by: 3) {
                    let tri = [indices.at(draw.firstIndex + t), indices.at(draw.firstIndex + t + 1),
                               indices.at(draw.firstIndex + t + 2)]
                    for corner in 0..<3 {
                        let a = tri[corner], b = tri[(corner + 1) % 3]
                        let key = EdgeKey(reader.position(Int(a)), reader.position(Int(b)))
                        guard seen.insert(key).inserted else { continue }
                        edges.append(a)
                        edges.append(b)
                        if creaseKeys.contains(key) {
                            creases.append(a)
                            creases.append(b)
                        }
                    }
                }
            }
            slices[i].edgeFirst = edgeFirst
            slices[i].edgeCount = edges.count - edgeFirst
            slices[i].creaseFirst = creaseFirst
            slices[i].creaseCount = creases.count - creaseFirst
        }
        return (edges, creases, slices)
    }

    nonisolated private static func index(_ pointer: UnsafeRawPointer, _ i: Int) -> UInt32 {
        pointer.load(fromByteOffset: i * MemoryLayout<UInt32>.stride, as: UInt32.self)
    }

    private struct VertexReader {
        let pointer: UnsafeRawPointer?
        let count: Int

        init(_ pointer: UnsafeRawPointer?, _ count: Int) {
            self.pointer = pointer
            self.count = count
        }

        func position(_ i: Int) -> SIMD3<Float> {
            guard let pointer, i >= 0, i < count else { return .zero }
            let base = i * 36
            return SIMD3(pointer.load(fromByteOffset: base, as: Float.self),
                         pointer.load(fromByteOffset: base + 4, as: Float.self),
                         pointer.load(fromByteOffset: base + 8, as: Float.self))
        }
    }

    private struct IndexReader {
        let pointer: UnsafeRawPointer?
        let count: Int

        init(_ pointer: UnsafeRawPointer?, _ count: Int) {
            self.pointer = pointer
            self.count = count
        }

        func at(_ i: Int) -> UInt32 {
            guard let pointer, i >= 0, i < count else { return 0 }
            return Model3DRenderer.index(pointer, i)
        }
    }

    private struct EdgeKey: Hashable {
        let a0: UInt32, a1: UInt32, a2: UInt32
        let b0: UInt32, b1: UInt32, b2: UInt32

        init(_ a: SIMD3<Float>, _ b: SIMD3<Float>) {
            func bits(_ v: SIMD3<Float>) -> (UInt32, UInt32, UInt32) {
                (v.x.bitPattern, v.y.bitPattern, v.z.bitPattern)
            }
            let ka = bits(a), kb = bits(b)
            let aFirst = ka.0 != kb.0 ? ka.0 < kb.0 : (ka.1 != kb.1 ? ka.1 < kb.1 : ka.2 <= kb.2)
            (a0, a1, a2) = aFirst ? ka : kb
            (b0, b1, b2) = aFirst ? kb : ka
        }
    }

    /// The unit cube the bounding-box modes draw: eight corners, twelve edges and twelve
    /// triangles, exactly crates/render-3d/src/scene.rs's box (its normals are never read: box
    /// faces are flat `/FC` colour).
    private func boxGeometry() -> (vertices: MTLBuffer, edges: MTLBuffer, faces: MTLBuffer)? {
        var corners: [GPUVertex] = []
        corners.reserveCapacity(8)
        for z in 0..<2 {
            for y in 0..<2 {
                for x in 0..<2 {
                    corners.append(GPUVertex(px: Float(x), py: Float(y), pz: Float(z),
                                             nx: 0, ny: 0, nz: 1, u: 0, v: 0,
                                             r: 255, g: 255, b: 255, a: 255))
                }
            }
        }
        let edges: [UInt32] = [0, 1, 1, 3, 3, 2, 2, 0, 4, 5, 5, 7, 7, 6, 6, 4, 0, 4, 1, 5, 2, 6, 3, 7]
        let faces: [UInt32] = [0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1,
                               2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3]
        if MemoryLayout<GPUVertex>.stride != 36 { assertionFailure("GPUVertex must be 36 bytes") }
        guard let vertexBuffer = corners.withUnsafeBytes({ raw in
            device.makeBuffer(bytes: raw.baseAddress!, length: raw.count, options: .storageModeShared)
        }), let edgeBuffer = edges.withUnsafeBytes({ raw in
            device.makeBuffer(bytes: raw.baseAddress!, length: raw.count, options: .storageModeShared)
        }), let faceBuffer = faces.withUnsafeBytes({ raw in
            device.makeBuffer(bytes: raw.baseAddress!, length: raw.count, options: .storageModeShared)
        }) else { return nil }
        return (vertexBuffer, edgeBuffer, faceBuffer)
    }

    /// A 36-byte vertex, laid out as `Reader3DVertex` (float3 position, float3 normal, float2 uv,
    /// normalized uchar4 colour). Deliberately not SIMD3: Swift pads that to 16 bytes.
    private struct GPUVertex {
        var px: Float, py: Float, pz: Float
        var nx: Float, ny: Float, nz: Float
        var u: Float, v: Float
        var r: UInt8, g: UInt8, b: UInt8, a: UInt8
    }

    // MARK: - Textures

    private func uploadTextures(_ indices: Set<Int>, scene: Scene3D, commandBuffer: MTLCommandBuffer) {
        guard !indices.isEmpty else { return }
        if textures.count != scene.textures.count {
            textures = Array(repeating: .missing, count: scene.textures.count)
        }
        let cap = 4096   // the core's own texture cap; a bigger image is skipped, not resampled
        var mipmapped = false
        for index in indices.sorted() {
            guard index >= 0, index < textures.count else { continue }
            guard case .missing = textures[index] else { continue }
            guard !scene.textures[index].isUndecodable,
                  let decoded = scene.decodeTextureRGBA8(index: index),
                  decoded.width > 0, decoded.height > 0,
                  decoded.width <= cap, decoded.height <= cap,
                  decoded.data.count >= decoded.width * decoded.height * 4 else {
                textures[index] = .failed
                continue
            }
            let descriptor = MTLTextureDescriptor.texture2DDescriptor(
                pixelFormat: .rgba8Unorm, width: decoded.width, height: decoded.height,
                mipmapped: Self.allowsMipmaps)
            descriptor.usage = .shaderRead
            descriptor.storageMode = .shared
            guard let texture = device.makeTexture(descriptor: descriptor) else {
                textures[index] = .failed
                continue
            }
            decoded.data.withUnsafeBytes { bytes in
                texture.replace(region: MTLRegionMake2D(0, 0, decoded.width, decoded.height),
                                mipmapLevel: 0, withBytes: bytes.baseAddress!, bytesPerRow: decoded.width * 4)
            }
            textures[index] = .ready(texture)
            if texture.mipmapLevelCount > 1 { mipmapped = true }
        }
        // Mipmaps are a blit, skipped in the simulator: this viewport is built to Apple family 2's
        // attachment rules and a texture's filter difference there is not worth a decode stall.
        if mipmapped, let blit = commandBuffer.makeBlitCommandEncoder() {
            for case let .ready(texture) in textures where texture.mipmapLevelCount > 1 {
                blit.generateMipmaps(for: texture)
            }
            blit.endEncoding()
        }
    }

    private static var allowsMipmaps: Bool {
        #if targetEnvironment(simulator)
        false
        #else
        true
        #endif
    }

    private func texture(for index: Int) -> MTLTexture? {
        guard index >= 0, index < textures.count, case let .ready(texture) = textures[index] else { return nil }
        return texture
    }

    // MARK: - Frame state

    /// The camera, lights and background the core resolved, read out of the C record once a frame.
    private struct Camera {
        var view = matrix_identity_float4x4
        var projection = matrix_identity_float4x4
        var eye = SIMD3<Float>.zero
        var forward = SIMD3<Float>(0, 0, -1)
        var ambient = SIMD4<Float>(0, 0, 0, 1)
        var background = SIMD4<Float>(1, 1, 1, 1)
        /// The view names a `/BG` (without one, `background` is the core's white).
        var hasBackground = true
        var lightDirections: [SIMD4<Float>] = []
        var lightColors: [SIMD4<Float>] = []
        var planes: [SIMD4<Float>] = []
        var renderMode = RenderMode3D.solid
        var lighting = Lighting3D.artwork

        init(_ cam: Reader3DCamera) {
            let view = Model3DRenderer.matrix(Model3DRenderer.floats(cam.view))
            self.view = view
            projection = Model3DRenderer.matrix(Model3DRenderer.floats(cam.projection))
            eye = SIMD3(cam.eye.0, cam.eye.1, cam.eye.2)
            forward = SIMD3(view.columns.2.x, view.columns.2.y, view.columns.2.z)
            ambient = SIMD4(cam.ambient.0, cam.ambient.1, cam.ambient.2, 1)
            background = SIMD4(cam.background.0, cam.background.1, cam.background.2, cam.background.3)
            hasBackground = cam.flags & UInt32(READER_3D_CAMERA_NO_BACKGROUND) == 0
            let lights = Model3DRenderer.floats(cam.lights)
            let count = min(Int(cam.light_count), 4)
            lightDirections.reserveCapacity(count)
            lightColors.reserveCapacity(count)
            for i in 0..<count {
                lightDirections.append(SIMD4(lights[i * 8], lights[i * 8 + 1], lights[i * 8 + 2], lights[i * 8 + 3]))
                lightColors.append(SIMD4(lights[i * 8 + 4], lights[i * 8 + 5], lights[i * 8 + 6], lights[i * 8 + 7]))
            }
            let planeFloats = Model3DRenderer.floats(cam.clip_planes)
            let planeCount = min(Int(cam.clip_count), 2)
            for i in 0..<planeCount {
                planes.append(SIMD4(planeFloats[i * 4], planeFloats[i * 4 + 1],
                                    planeFloats[i * 4 + 2], planeFloats[i * 4 + 3]))
            }
            renderMode = RenderMode3D(cam.render_mode) ?? .solid
            lighting = Lighting3D(cam.lighting) ?? .artwork
        }
    }

    /// The frame block: 368 bytes at a 256-byte offset in a 512-byte buffer. Matches `Frame3D` in
    /// Shaders.metal field for field.
    private struct Frame3DUniforms {
        var view = matrix_identity_float4x4
        var projection = matrix_identity_float4x4
        var cameraPos = SIMD4<Float>(0, 0, 0, 1)
        var ambient = SIMD4<Float>(0, 0, 0, 1)
        var auxColor = SIMD4<Float>(0, 0, 0, 1)
        var faceColor = SIMD4<Float>(0.75, 0.75, 0.75, 1)
        var params = SIMD4<Float>(0, 0, 0, 0)
        var plane0 = SIMD4<Float>(0, 0, 0, 0)
        var plane1 = SIMD4<Float>(0, 0, 0, 0)
        var light0 = Model3DRenderer.Light3D()
        var light1 = Model3DRenderer.Light3D()
        var light2 = Model3DRenderer.Light3D()
        var light3 = Model3DRenderer.Light3D()
    }

    /// One distant light, 32 bytes, as `Light3D` in Shaders.metal.
    private struct Light3D {
        var direction = SIMD4<Float>(0, 0, 1, 0)
        var color = SIMD4<Float>(0, 0, 0, 0)
    }

    /// A draw block: 128 bytes, matching `Draw3D` in Shaders.metal.
    private struct Draw3DUniforms {
        var model = matrix_identity_float4x4
        var diffuse = SIMD4<Float>(1, 1, 1, 1)
        var specular = SIMD4<Float>(0, 0, 0, 1)
        var emissive = SIMD4<Float>(0, 0, 0, 0)
        var mode = SIMD4<Float>(1, 0, 0, 0)
    }

    private func frameUniforms(_ camera: Camera) -> Frame3DUniforms {
        var frame = Frame3DUniforms()
        frame.view = camera.view
        frame.projection = camera.projection
        frame.cameraPos = SIMD4(camera.eye, 1)
        frame.ambient = SIMD4(camera.ambient.x, camera.ambient.y, camera.ambient.z, 1)
        frame.auxColor = Self.auxColor
        frame.faceColor = Self.faceColor
        // x lights, y clip planes, z /O opacity override: the camera record carries no /O yet, so
        // the material's opacity stands (the annotation's /RM style is a later step).
        frame.params = SIMD4(Float(min(camera.lightDirections.count, 4)), Float(min(camera.planes.count, 2)), 0, 0)
        if camera.planes.count > 0 { frame.plane0 = camera.planes[0] }
        if camera.planes.count > 1 { frame.plane1 = camera.planes[1] }
        var lights = [Light3D(), Light3D(), Light3D(), Light3D()]
        for i in 0..<min(camera.lightDirections.count, 4) {
            lights[i] = Light3D(direction: camera.lightDirections[i], color: camera.lightColors[i])
        }
        frame.light0 = lights[0]
        frame.light1 = lights[1]
        frame.light2 = lights[2]
        frame.light3 = lights[3]
        return frame
    }

    // MARK: - Draw list

    private struct Batch {
        let node: Int
        let material: Int?
        let first: Int
        let count: Int
        let topology: Draw3D.Topology
        let model: simd_float4x4
        let opacity: Float
        let sortKey: UInt64
    }

    /// Sorted draw batches: crates/pdf3d/src/viewer.rs's `draw_batches` with the model matrices
    /// left absolute (the frame's view matrix carries the eye instead).
    private func batches(scene: Scene3D, camera: Camera) -> [Batch] {
        let nodes = scene.nodes
        let visible = scene.nodeVisibility()
        var opacity = [Float](repeating: 1, count: nodes.count)
        for (i, node) in nodes.enumerated() {
            let inherited = node.parent.flatMap { $0 >= 0 && $0 < i ? opacity[$0] : 1 } ?? 1
            opacity[i] = node.opacity * inherited
        }
        let transparent = camera.renderMode.isTransparent
        var out: [Batch] = []
        out.reserveCapacity(scene.draws.count)
        for draw in scene.draws {
            let node = draw.node
            guard node >= 0, node < nodes.count, visible[node] else { continue }
            let material = draw.material.flatMap { $0 >= 0 && $0 < scene.materials.count ? scene.materials[$0] : nil }
            let alpha = opacity[node] * (material?.opacity ?? 1)
            guard alpha > 0 else { continue }
            let world = nodes[node].world
            let translation = SIMD3(world.columns.3.x, world.columns.3.y, world.columns.3.z)
            let depth = simd_dot(translation - camera.eye, camera.forward)
            let clamped = min(max(depth, -1e9), 1e9)
            let depthKey = UInt32(truncatingIfNeeded: Int64(clamped))
            let key = transparent ? ~depthKey : depthKey
            let sortKey = (transparent ? (UInt64(1) << 63) : 0)
                | (UInt64(UInt32(truncatingIfNeeded: draw.material ?? Int(UInt32.max))) << 32)
                | UInt64(key)
            out.append(Batch(node: node, material: draw.material, first: draw.firstIndex, count: draw.indexCount,
                             topology: draw.topology, model: world, opacity: alpha, sortKey: sortKey))
        }
        // Opaque: smallest depth first (early Z). Transparent: largest depth first, so the far
        // surface blends before the near one. Material first, as the core's sort key does.
        out.sort { $0.sortKey < $1.sortKey }
        return out
    }

    private struct Command {
        let pipeline: Pipeline
        let source: Source
        let first: Int
        let count: Int
        let draw: Draw3DUniforms
        let texture: Int?
    }

    /// Every draw of one frame, in order: crates/render-3d/src/renderer.rs's `render`, mode for
    /// mode. A mode is data here, so all fifteen take the same shader.
    private func commands(scene: Scene3D, camera: Camera, batches: [Batch], gpu: GPU) -> [Command] {
        let mode = camera.renderMode
        let unlit = camera.lighting == .none || mode == .illustration
        var commands: [Command] = []
        let triangles = batches.filter { $0.topology == .triangles && $0.count > 0 }

        if mode == .hiddenWireframe {
            // Depth prepass: a colour-masked opaque pass leaves the hidden lines failing the test.
            for batch in triangles {
                commands.append(Command(pipeline: .depthOnly, source: .triangles, first: batch.first,
                                        count: batch.count, draw: Draw3DUniforms(model: batch.model), texture: nil))
            }
        }

        if mode.drawsFaces && !mode.drawsBoundingBoxes {
            let pipeline: Pipeline = mode.isTransparent ? .transparent : .opaque
            for batch in triangles {
                let material = batch.material.flatMap { $0 >= 0 && $0 < scene.materials.count ? scene.materials[$0] : nil }
                commands.append(Command(pipeline: pipeline, source: .triangles, first: batch.first,
                                        count: batch.count,
                                        draw: surface(batch, material: material, unlit: unlit, mode: mode),
                                        texture: material?.texture))
            }
        }

        if mode.drawsBoundingBoxes {
            if mode.drawsFaces {
                var drawn: Set<Int> = []
                for batch in triangles where drawn.insert(batch.node).inserted {
                    guard batch.node < gpu.nodes.count else { continue }
                    var draw = Draw3DUniforms()
                    draw.model = simd_mul(batch.model, gpu.nodes[batch.node].box)
                    draw.diffuse = Self.faceColor
                    draw.mode = SIMD4(0, 0, 0, 0)
                    commands.append(Command(pipeline: .transparent, source: .boxFaces, first: 0, count: 36,
                                            draw: draw, texture: nil))
                }
            }
            if mode.drawsEdges {
                var drawn: Set<Int> = []
                for batch in triangles where drawn.insert(batch.node).inserted {
                    guard batch.node < gpu.nodes.count else { continue }
                    var draw = Draw3DUniforms()
                    draw.model = simd_mul(batch.model, gpu.nodes[batch.node].box)
                    draw.mode = SIMD4(0, 0, 0, 0)
                    commands.append(Command(pipeline: .lines, source: .boxEdges, first: 0, count: 24,
                                            draw: draw, texture: nil))
                }
            }
        }

        if !mode.drawsBoundingBoxes {
            // The artwork's own line sets (U3D Line resources), whatever the /RM mode.
            for batch in batches where batch.topology == .lines && batch.count > 0 {
                commands.append(Command(pipeline: .lines, source: .lines, first: batch.first, count: batch.count,
                                        draw: Draw3DUniforms(model: batch.model, mode: SIMD4(0, 0, 0, 0)), texture: nil))
            }
        }

        if mode.drawsEdges && !mode.drawsBoundingBoxes {
            let crease = mode == .illustration || mode == .solidOutline || mode == .shadedIllustration
            let shaded = mode == .shadedWireframe
            let bias: Float = {
                switch mode {
                case .solidWireframe, .hiddenWireframe, .illustration, .solidOutline, .shadedIllustration:
                    Self.outlineBias
                default:
                    0
                }
            }()
            var drawn: Set<Int> = []
            for batch in triangles where drawn.insert(batch.node).inserted {
                guard batch.node < gpu.nodes.count else { continue }
                let slice = gpu.nodes[batch.node]
                let source: Source = crease ? .creases : .edges
                let first = crease ? slice.creaseFirst : slice.edgeFirst
                let count = crease ? slice.creaseCount : slice.edgeCount
                guard count > 0 else { continue }
                commands.append(Command(pipeline: .lines, source: source, first: first, count: count,
                                        draw: Draw3DUniforms(model: batch.model,
                                                             mode: SIMD4(shaded ? 1 : 0, shaded ? 1 : 0, bias, 0)),
                                        texture: nil))
            }
        }

        if mode.drawsPoints {
            let shaded = mode == .shadedVertices
            for batch in batches where batch.topology == .points && batch.count > 0 {
                let material = batch.material.flatMap { $0 >= 0 && $0 < scene.materials.count ? scene.materials[$0] : nil }
                let colour = material.map { SIMD3($0.diffuse.x, $0.diffuse.y, $0.diffuse.z) } ?? SIMD3(0.7, 0.7, 0.7)
                var draw = Draw3DUniforms()
                draw.model = batch.model
                draw.diffuse = SIMD4(colour, batch.opacity)
                draw.mode = SIMD4(shaded ? 1 : 0, 1, 0, 0)
                commands.append(Command(pipeline: .points, source: .points, first: batch.first, count: batch.count,
                                        draw: draw, texture: nil))
            }
        }
        return commands
    }

    private func surface(_ batch: Batch, material: Material3DInfo?, unlit: Bool, mode: RenderMode3D) -> Draw3DUniforms {
        let lit = !unlit && !(material?.isUnlit ?? false)
        var draw = Draw3DUniforms()
        draw.model = batch.model
        draw.diffuse = SIMD4(material?.diffuse.x ?? 0.7, material?.diffuse.y ?? 0.7,
                             material?.diffuse.z ?? 0.7, batch.opacity)
        draw.specular = SIMD4(material?.specular.x ?? 0, material?.specular.y ?? 0,
                              material?.specular.z ?? 0, max(material?.shininess ?? 0, 1))
        draw.emissive = SIMD4(material?.emissive.x ?? 0, material?.emissive.y ?? 0,
                              material?.emissive.z ?? 0, mode == .shadedIllustration ? Self.illustrationLift : 0)
        draw.mode = SIMD4(lit ? 1 : 0, 0, 0, 0)
        return draw
    }

    // MARK: - Attachments

    private func attachments(color: MTLTexture) -> (color: MTLTexture, depth: MTLTexture, resolve: Bool)? {
        let size = CGSize(width: color.width, height: color.height)
        if attachmentSize != size {
            msaaTexture = nil
            depthTexture = nil
            let depth = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .depth32Float,
                                                                 width: color.width, height: color.height,
                                                                 mipmapped: false)
            depth.usage = .renderTarget
            // MSAA and depth/stencil textures must be .private in the simulator, and it is the
            // right place for them everywhere: nothing reads them back.
            depth.storageMode = .private
            depth.sampleCount = samples
            guard let depthTexture = device.makeTexture(descriptor: depth) else { return nil }
            self.depthTexture = depthTexture
            if samples > 1 {
                let msaa = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: color.pixelFormat,
                                                                   width: color.width, height: color.height,
                                                                   mipmapped: false)
                msaa.usage = .renderTarget
                msaa.storageMode = .private
                msaa.sampleCount = samples
                guard let texture = device.makeTexture(descriptor: msaa) else { return nil }
                msaaTexture = texture
            }
            attachmentSize = size
        }
        guard let depth = depthTexture else { return nil }
        if samples > 1 {
            guard let msaa = msaaTexture else { return nil }
            return (msaa, depth, true)
        }
        return (color, depth, false)
    }

    // MARK: - Helpers

    private static func sampleCount(_ device: MTLDevice) -> Int {
        #if targetEnvironment(simulator)
        return 1
        #else
        return device.supportsTextureSampleCount(4) ? 4 : 1
        #endif
    }

    private static func readsDepth(_ pipeline: Pipeline) -> Bool {
        pipeline == .transparent || pipeline == .lines || pipeline == .points
    }

    private static func usesTexture(_ pipeline: Pipeline) -> Bool {
        pipeline == .opaque || pipeline == .transparent || pipeline == .depthOnly
    }

    private static func primitive(_ source: Source) -> MTLPrimitiveType {
        switch source {
        case .triangles, .boxFaces: .triangle
        case .lines, .edges, .creases, .boxEdges: .line
        case .points: .point
        }
    }

    /// A UIKit colour (resolved) as the linear RGBA `clearColor` encodes from.
    static func linear(_ colour: UIColor) -> SIMD4<Float> {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        colour.getRed(&r, green: &g, blue: &b, alpha: &a)
        func decode(_ v: CGFloat) -> Float {
            let v = Float(min(max(v, 0), 1))
            return v <= 0.040_45 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4)
        }
        return SIMD4(decode(r), decode(g), decode(b), Float(a))
    }

    private static func clearColor(_ background: SIMD4<Float>) -> MTLClearColor {
        // The drawable is bgra8Unorm and the shader writes sRGB-encoded bytes, so the clear is the
        // encoded background too (as the wgsl renderer's encode() does), premultiplied because a
        // CAMetalLayer composites its drawable as premultiplied.
        let a = Double(min(max(background.w, 0), 1))
        func encode(_ value: Float) -> Double {
            let v = Double(min(max(value, 0), 1))
            return v <= 0.003_130_8 ? v * 12.92 : 1.055 * pow(v, 1 / 2.4) - 0.055
        }
        return MTLClearColor(red: encode(background.x) * a, green: encode(background.y) * a,
                             blue: encode(background.z) * a, alpha: a)
    }

    nonisolated private static func floats<T>(_ value: T) -> [Float] {
        withUnsafeBytes(of: value) { Array($0.bindMemory(to: Float.self)) }
    }

    nonisolated private static func matrix(_ floats: [Float]) -> simd_float4x4 {
        guard floats.count >= 16 else { return matrix_identity_float4x4 }
        return simd_float4x4(columns: (SIMD4(floats[0], floats[1], floats[2], floats[3]),
                                       SIMD4(floats[4], floats[5], floats[6], floats[7]),
                                       SIMD4(floats[8], floats[9], floats[10], floats[11]),
                                       SIMD4(floats[12], floats[13], floats[14], floats[15])))
    }

    private static let vertexDescriptor: MTLVertexDescriptor = {
        let descriptor = MTLVertexDescriptor()
        descriptor.attributes[0].format = .float3
        descriptor.attributes[0].offset = 0
        descriptor.attributes[0].bufferIndex = 0
        descriptor.attributes[1].format = .float3
        descriptor.attributes[1].offset = 12
        descriptor.attributes[1].bufferIndex = 0
        descriptor.attributes[2].format = .float2
        descriptor.attributes[2].offset = 24
        descriptor.attributes[2].bufferIndex = 0
        descriptor.attributes[3].format = .uchar4Normalized
        descriptor.attributes[3].offset = 32
        descriptor.attributes[3].bufferIndex = 0
        descriptor.layouts[0].stride = 36
        descriptor.layouts[0].stepFunction = .perVertex
        return descriptor
    }()

    private static func makeDepthState(_ device: MTLDevice, write: Bool) -> MTLDepthStencilState? {
        let descriptor = MTLDepthStencilDescriptor()
        descriptor.depthCompareFunction = .lessEqual
        descriptor.isDepthWriteEnabled = write
        return device.makeDepthStencilState(descriptor: descriptor)
    }

    private static func makeSampler(_ device: MTLDevice) -> MTLSamplerState? {
        let descriptor = MTLSamplerDescriptor()
        descriptor.sAddressMode = .clampToEdge
        descriptor.tAddressMode = .clampToEdge
        descriptor.minFilter = .linear
        descriptor.magFilter = .linear
        descriptor.mipFilter = .linear
        return device.makeSamplerState(descriptor: descriptor)
    }

    private static func makeWhiteTexture(_ device: MTLDevice) -> MTLTexture? {
        let descriptor = MTLTextureDescriptor.texture2DDescriptor(pixelFormat: .rgba8Unorm, width: 1,
                                                                  height: 1, mipmapped: false)
        descriptor.usage = .shaderRead
        descriptor.storageMode = .shared
        guard let texture = device.makeTexture(descriptor: descriptor) else { return nil }
        let white: [UInt8] = [255, 255, 255, 255]
        white.withUnsafeBytes { bytes in
            texture.replace(region: MTLRegionMake2D(0, 0, 1, 1), mipmapLevel: 0,
                            withBytes: bytes.baseAddress!, bytesPerRow: 4)
        }
        return texture
    }

    private static func makePipelines(device: MTLDevice, library: MTLLibrary,
                                      samples: Int) -> [Pipeline: MTLRenderPipelineState]? {
        var pipelines: [Pipeline: MTLRenderPipelineState] = [:]
        for kind in [Pipeline.opaque, .transparent, .depthOnly, .lines, .points] {
            guard let vertex = library.makeFunction(name: "vs_main"),
                  let fragment = library.makeFunction(name: kind == .lines || kind == .points ? "fs_line" : "fs_surface")
            else { return nil }
            let descriptor = MTLRenderPipelineDescriptor()
            descriptor.label = "model3d \(kind)"
            descriptor.vertexFunction = vertex
            descriptor.fragmentFunction = fragment
            descriptor.vertexDescriptor = vertexDescriptor
            descriptor.rasterSampleCount = samples
            descriptor.depthAttachmentPixelFormat = .depth32Float
            let attachment = descriptor.colorAttachments[0]!
            attachment.pixelFormat = .bgra8Unorm
            switch kind {
            case .opaque, .depthOnly:
                attachment.isBlendingEnabled = false
            case .transparent, .lines, .points:
                attachment.isBlendingEnabled = true
                attachment.rgbBlendOperation = .add
                attachment.alphaBlendOperation = .add
                attachment.sourceRGBBlendFactor = .one
                attachment.destinationRGBBlendFactor = .oneMinusSourceAlpha
                attachment.sourceAlphaBlendFactor = .one
                attachment.destinationAlphaBlendFactor = .oneMinusSourceAlpha
            }
            if kind == .depthOnly { attachment.writeMask = [] }
            guard let pipeline = try? device.makeRenderPipelineState(descriptor: descriptor) else { return nil }
            pipelines[kind] = pipeline
        }
        return pipelines.count == 5 ? pipelines : nil
    }
}

// MARK: - The view

/// The 3D viewport's surface: a CAMetalLayer the renderer draws into when something changes, and
/// nothing at all while it does not. Idle is 0% GPU and 0% CPU: there is no display link, no
/// timer and nothing animating; the owner calls `setNeedsRender()` after a gesture, a resize or a
/// mode change, and one frame is encoded right there (~100-200 µs of main-thread work).
///
/// Lifecycle is explicit because iOS gives a view no hook worth trusting: a page turn calls
/// `releaseGPU()`, and the view also releases on leaving the window, on a memory warning and on
/// backgrounding, because a live drawable on either is memory the rest of the app needs (Research
/// #19's memory table). A device without Metal (none this app ships on) falls back to
/// `Scene3D.renderSoftwareBGRX` in an image view over the layer.
@MainActor
final class Model3DMetalView: UIView {
    override class var layerClass: AnyClass { CAMetalLayer.self }

    private var metalLayer: CAMetalLayer { layer as! CAMetalLayer }
    private let renderer: Model3DRenderer?
    private let softwareView = UIImageView()
    /// The scale a drawable is rendered at, capped so a full-screen model never outgrows the app's
    /// tile budget (2x at iPhone size is a 12 MB drawable; 3x would be 27 MB).
    var displayScaleCap: CGFloat = 2 {
        didSet { updateDrawableSize() }
    }

    /// The model on screen; setting it drops the previous scene's GPU copy.
    var scene: Scene3D? {
        didSet {
            renderer?.releaseGPU()
            setNeedsRender()
        }
    }

    /// The viewer's own colour under a model whose view names no `/BG` (it follows light and dark);
    /// nil keeps the core's white.
    var ground: UIColor? {
        didSet { setNeedsRender() }
    }

    /// True when the device has Metal and the pipelines built; false means the software fallback.
    var isHardwareAccelerated: Bool { renderer != nil }

    override init(frame: CGRect) {
        renderer = MTLCreateSystemDefaultDevice().flatMap { Model3DRenderer(device: $0) }
        super.init(frame: frame)
        setUp()
    }

    required init?(coder: NSCoder) {
        renderer = MTLCreateSystemDefaultDevice().flatMap { Model3DRenderer(device: $0) }
        super.init(coder: coder)
        setUp()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    private func setUp() {
        backgroundColor = .clear
        isOpaque = true
        metalLayer.device = renderer?.device ?? MTLCreateSystemDefaultDevice()
        metalLayer.pixelFormat = .bgra8Unorm
        metalLayer.framebufferOnly = true
        metalLayer.maximumDrawableCount = 2
        metalLayer.allowsNextDrawableTimeout = true
        metalLayer.presentsWithTransaction = false
        metalLayer.colorspace = CGColorSpace(name: CGColorSpace.sRGB)
        metalLayer.isOpaque = true
        if renderer == nil {
            softwareView.contentMode = .scaleToFill
            addSubview(softwareView)
        }
        NotificationCenter.default.addObserver(self, selector: #selector(memoryWarning),
                                               name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(backgrounded),
                                               name: UIApplication.didEnterBackgroundNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(foregrounded),
                                               name: UIApplication.willEnterForegroundNotification, object: nil)
        // The ground follows light and dark: drawn again when the appearance changes.
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _: UITraitCollection) in self.setNeedsRender() }
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        updateDrawableSize()
        softwareView.frame = bounds
        setNeedsRender()
    }

    override func didMoveToWindow() {
        super.didMoveToWindow()
        if window == nil {
            releaseGPU()
        } else {
            updateDrawableSize()
            setNeedsRender()
        }
    }

    /// Renders one frame now, if there is something to render it into. Cheap to call as often as
    /// touches arrive: one command buffer, dropped when the layer has no drawable.
    func setNeedsRender() {
        guard window != nil, let scene else { return }
        if let renderer {
            renderer.render(scene, into: metalLayer, ground: ground.map { Model3DRenderer.linear($0.resolvedColor(with: traitCollection)) })
        } else {
            renderSoftware(scene)
        }
    }

    /// Frees the model's GPU copy (buffers, textures, the MSAA and depth attachments). The next
    /// render re-uploads it; call it on a page turn, on backgrounding, on a memory warning, or
    /// before letting the scene go.
    func releaseGPU() {
        renderer?.releaseGPU()
        softwareView.image = nil
    }

    private func updateDrawableSize() {
        let scale = max(1, min(contentScaleFactor, displayScaleCap))
        let size = CGSize(width: (bounds.width * scale).rounded(), height: (bounds.height * scale).rounded())
        guard size.width >= 1, size.height >= 1, metalLayer.drawableSize != size else { return }
        metalLayer.drawableSize = size
    }

    private func renderSoftware(_ scene: Scene3D) {
        let size = metalLayer.drawableSize
        let width = min(Int(size.width), 2048), height = min(Int(size.height), 2048)
        guard width >= 1, height >= 1 else { return }
        if let image = scene.renderSoftwareBGRX(width: width, height: height, cancel: Cancel()) {
            softwareView.image = UIImage(cgImage: image)
        }
    }

    @objc private func memoryWarning() {
        // The frame on screen stays; the textures and attachments are made again by the next
        // render (a touch, a resize), not at once, which took back what the warning let go of.
        renderer?.releaseTransientResources()
    }

    @objc private func backgrounded() {
        releaseGPU()
    }

    @objc private func foregrounded() {
        setNeedsRender()
    }
}
