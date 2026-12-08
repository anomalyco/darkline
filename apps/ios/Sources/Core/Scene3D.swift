import CoreGraphics
import Foundation
import ReaderFFI
import os
import simd

/// One `/Subtype /3D` annotation on a page, as `reader_page_models_3d` lists it: its place in
/// `/Annots`, what it is, the hints the file carries, and its page area. Listing reads
/// dictionaries only: no model is decoded, so this is cheap enough for the scroll path.
struct Model3DInfo: Sendable, Equatable {
    /// The annotation's `/3DD /Subtype`.
    enum Format: Sendable, Equatable {
        /// Missing or unrecognised: the annotation is listed and never decoded.
        case unknown
        /// ECMA-363 U3D, which `openScene3D` decodes.
        case u3d
        /// ISO 32000-2 PRC: listed and tappable; the viewer has no decoder (yet).
        case prc

        init(_ raw: UInt32) {
            switch Int32(bitPattern: raw) {
            case READER_3D_U3D: self = .u3d
            case READER_3D_PRC: self = .prc
            default: self = .unknown
            }
        }
    }

    /// The `/3DA` activation hints. Hints, never policy: the reader decides when a model opens.
    struct Activation: OptionSet, Sendable, Equatable {
        let rawValue: UInt32
        /// `/AIS`: live as soon as it is activated.
        static let autoStart = Activation(rawValue: UInt32(READER_3D_ACTIVATE_AUTO_START))
        /// `/TB`: show the toolbar.
        static let toolbar = Activation(rawValue: UInt32(READER_3D_ACTIVATE_TOOLBAR))
        /// `/NP`: show the model-tree panel.
        static let navigationPanel = Activation(rawValue: UInt32(READER_3D_ACTIVATE_NAVIGATION_PANEL))
        /// `/A /PV`: activate when its page becomes visible.
        static let pageVisible = Activation(rawValue: UInt32(READER_3D_ACTIVATE_PAGE_VISIBLE))
    }

    /// Its place in the page's `/Annots`, which `openScene3D` takes.
    let annotIndex: Int
    let format: Format
    let activation: Activation
    /// `/3DI`: the author intended orbit/pan/zoom (not a security boundary).
    let interactive: Bool
    /// The annotation has a poster image (`/AP`) to show before or instead of a live view.
    let hasPoster: Bool
    /// `/VA` entries plus one for an inline `/3DV` view; 0 means the default view only.
    let viewCount: Int
    /// Page points from the top left, the page's rotation applied.
    let rect: CGRect

    init(_ r: ReaderPageModel3D) {
        annotIndex = Int(r.annot_index)
        format = Format(r.format)
        activation = Activation(rawValue: r.activation)
        interactive = r.flags & UInt32(READER_3D_FLAG_INTERACTIVE) != 0
        hasPoster = r.flags & UInt32(READER_3D_FLAG_HAS_POSTER) != 0
        viewCount = Int(r.view_count)
        rect = CGRect(x: CGFloat(r.rect.x0), y: CGFloat(r.rect.y0),
                      width: CGFloat(r.rect.x1 - r.rect.x0), height: CGFloat(r.rect.y1 - r.rect.y0))
    }
}

/// The fifteen ISO 32000 (Table 299) `/RM` render modes, named as the file names them. A mode is
/// resolved to per-draw flags by the renderer, never by a switch in the shader (crates/pdf3d's
/// `RenderMode::faces`/`edges`/`points`/`transparent`/`bounding_boxes`, mirrored below).
enum RenderMode3D: Sendable, CaseIterable, Equatable {
    case solid, solidWireframe, transparent, transparentWireframe
    case boundingBox, transparentBoundingBox, transparentBoundingBoxOutline
    case wireframe, shadedWireframe, hiddenWireframe
    case vertices, shadedVertices
    case illustration, solidOutline, shadedIllustration

    init?(_ raw: UInt32) {
        switch Int32(bitPattern: raw) {
        case READER_3D_MODE_SOLID: self = .solid
        case READER_3D_MODE_SOLID_WIREFRAME: self = .solidWireframe
        case READER_3D_MODE_TRANSPARENT: self = .transparent
        case READER_3D_MODE_TRANSPARENT_WIREFRAME: self = .transparentWireframe
        case READER_3D_MODE_BOUNDING_BOX: self = .boundingBox
        case READER_3D_MODE_TRANSPARENT_BOUNDING_BOX: self = .transparentBoundingBox
        case READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE: self = .transparentBoundingBoxOutline
        case READER_3D_MODE_WIREFRAME: self = .wireframe
        case READER_3D_MODE_SHADED_WIREFRAME: self = .shadedWireframe
        case READER_3D_MODE_HIDDEN_WIREFRAME: self = .hiddenWireframe
        case READER_3D_MODE_VERTICES: self = .vertices
        case READER_3D_MODE_SHADED_VERTICES: self = .shadedVertices
        case READER_3D_MODE_ILLUSTRATION: self = .illustration
        case READER_3D_MODE_SOLID_OUTLINE: self = .solidOutline
        case READER_3D_MODE_SHADED_ILLUSTRATION: self = .shadedIllustration
        default: return nil
        }
    }

    var raw: UInt32 {
        switch self {
        case .solid: UInt32(READER_3D_MODE_SOLID)
        case .solidWireframe: UInt32(READER_3D_MODE_SOLID_WIREFRAME)
        case .transparent: UInt32(READER_3D_MODE_TRANSPARENT)
        case .transparentWireframe: UInt32(READER_3D_MODE_TRANSPARENT_WIREFRAME)
        case .boundingBox: UInt32(READER_3D_MODE_BOUNDING_BOX)
        case .transparentBoundingBox: UInt32(READER_3D_MODE_TRANSPARENT_BOUNDING_BOX)
        case .transparentBoundingBoxOutline: UInt32(READER_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE)
        case .wireframe: UInt32(READER_3D_MODE_WIREFRAME)
        case .shadedWireframe: UInt32(READER_3D_MODE_SHADED_WIREFRAME)
        case .hiddenWireframe: UInt32(READER_3D_MODE_HIDDEN_WIREFRAME)
        case .vertices: UInt32(READER_3D_MODE_VERTICES)
        case .shadedVertices: UInt32(READER_3D_MODE_SHADED_VERTICES)
        case .illustration: UInt32(READER_3D_MODE_ILLUSTRATION)
        case .solidOutline: UInt32(READER_3D_MODE_SOLID_OUTLINE)
        case .shadedIllustration: UInt32(READER_3D_MODE_SHADED_ILLUSTRATION)
        }
    }

    /// Draw filled triangles.
    var drawsFaces: Bool {
        switch self {
        case .boundingBox, .wireframe, .shadedWireframe, .hiddenWireframe, .vertices, .shadedVertices: false
        default: true
        }
    }

    /// Draw the model's edge list (or crease list, for the outline modes).
    var drawsEdges: Bool {
        switch self {
        case .solidWireframe, .transparentWireframe, .boundingBox, .transparentBoundingBox,
             .transparentBoundingBoxOutline, .wireframe, .shadedWireframe, .hiddenWireframe,
             .illustration, .solidOutline, .shadedIllustration: true
        default: false
        }
    }

    /// Draw the vertex list.
    var drawsPoints: Bool { self == .vertices || self == .shadedVertices }

    /// Surfaces are blended, not opaque.
    var isTransparent: Bool {
        self == .transparent || self == .transparentWireframe
            || self == .transparentBoundingBox || self == .transparentBoundingBoxOutline
    }

    /// A node's axis-aligned bounding box instead of its triangles.
    var drawsBoundingBoxes: Bool {
        self == .boundingBox || self == .transparentBoundingBox || self == .transparentBoundingBoxOutline
    }
}

/// The twelve ISO 32000 (Table 300) `/LS` lighting schemes. The core resolves a scheme to at most
/// four distant lights plus ambient before the draw; `artwork` uses the payload's own lights.
enum Lighting3D: Sendable, CaseIterable, Equatable {
    case artwork, none, white, day, night, hard, primary, blue, red, cube, cad, headlamp

    init?(_ raw: UInt32) {
        switch Int32(bitPattern: raw) {
        case READER_3D_LIGHT_ARTWORK: self = .artwork
        case READER_3D_LIGHT_NONE: self = .none
        case READER_3D_LIGHT_WHITE: self = .white
        case READER_3D_LIGHT_DAY: self = .day
        case READER_3D_LIGHT_NIGHT: self = .night
        case READER_3D_LIGHT_HARD: self = .hard
        case READER_3D_LIGHT_PRIMARY: self = .primary
        case READER_3D_LIGHT_BLUE: self = .blue
        case READER_3D_LIGHT_RED: self = .red
        case READER_3D_LIGHT_CUBE: self = .cube
        case READER_3D_LIGHT_CAD: self = .cad
        case READER_3D_LIGHT_HEADLAMP: self = .headlamp
        default: return nil
        }
    }

    var raw: UInt32 {
        switch self {
        case .artwork: UInt32(READER_3D_LIGHT_ARTWORK)
        case .none: UInt32(READER_3D_LIGHT_NONE)
        case .white: UInt32(READER_3D_LIGHT_WHITE)
        case .day: UInt32(READER_3D_LIGHT_DAY)
        case .night: UInt32(READER_3D_LIGHT_NIGHT)
        case .hard: UInt32(READER_3D_LIGHT_HARD)
        case .primary: UInt32(READER_3D_LIGHT_PRIMARY)
        case .blue: UInt32(READER_3D_LIGHT_BLUE)
        case .red: UInt32(READER_3D_LIGHT_RED)
        case .cube: UInt32(READER_3D_LIGHT_CUBE)
        case .cad: UInt32(READER_3D_LIGHT_CAD)
        case .headlamp: UInt32(READER_3D_LIGHT_HEADLAMP)
        }
    }
}

/// The axis a `/SA` cross-section plane is perpendicular to, or `off`.
enum CrossSectionAxis: Sendable, Equatable {
    case x, y, z, off

    var raw: Int32 {
        switch self {
        case .x: READER_3D_AXIS_X
        case .y: READER_3D_AXIS_Y
        case .z: READER_3D_AXIS_Z
        case .off: -1
        }
    }
}

/// A view to apply: the annotation's default, one from its `/VA` list, or the next or previous
/// entry (what a `GoTo3DView` action names).
enum Model3DViewTarget: Sendable, Equatable {
    case `default`, first, last, next, previous
    case index(Int)
    case name(String)

    var link: Model3DLink {
        switch self {
        case .`default`: Model3DLink(kind: UInt32(READER_3D_VIEW_DEFAULT), index: 0, name: nil)
        case .first: Model3DLink(kind: UInt32(READER_3D_VIEW_FIRST), index: 0, name: nil)
        case .last: Model3DLink(kind: UInt32(READER_3D_VIEW_LAST), index: 0, name: nil)
        case .next: Model3DLink(kind: UInt32(READER_3D_VIEW_NEXT), index: 0, name: nil)
        case .previous: Model3DLink(kind: UInt32(READER_3D_VIEW_PREV), index: 0, name: nil)
        case .index(let index): Model3DLink(kind: UInt32(READER_3D_VIEW_INDEX), index: index, name: nil)
        case .name(let name): Model3DLink(kind: UInt32(READER_3D_VIEW_NAME), index: 0, name: name)
        }
    }
}

/// One `/VA` view (or the annotation's inline default) the file offers.
struct View3DInfo: Sendable, Equatable, Identifiable {
    let index: Int
    /// `/XN`; empty when the view has no name.
    let name: String
    /// The annotation's resolved default (`/3DV`, else `/DV`, else the first).
    let isDefault: Bool
    /// The view carries `/C2W`; otherwise the artwork's own camera.
    let hasCamera: Bool
    let isOrthographic: Bool
    /// The view has `/NA` node overrides.
    let hasNodeOverrides: Bool

    var id: Int { index }
}

/// One node of the model tree (depth first, `parent < index`).
struct Node3DInfo: Sendable, Equatable {
    let index: Int
    let name: String
    /// Parent node, or nil for a root.
    let parent: Int?
    /// Authored visibility, before overrides.
    let isVisible: Bool
    /// Authored opacity, 0...1.
    let opacity: Float
    /// Column-major node-to-scene transform.
    let world: simd_float4x4
    /// The node owns geometry.
    let isDrawable: Bool

    static func == (a: Node3DInfo, b: Node3DInfo) -> Bool {
        a.index == b.index && a.name == b.name && a.parent == b.parent
            && a.isVisible == b.isVisible && a.opacity == b.opacity && a.world == b.world
            && a.isDrawable == b.isDrawable
    }
}

/// A surface material, colours linear 0...1 as the core resolves them.
struct Material3DInfo: Sendable, Equatable {
    let index: Int
    let name: String
    let ambient: SIMD3<Float>
    let diffuse: SIMD4<Float>
    let specular: SIMD3<Float>
    let emissive: SIMD3<Float>
    let shininess: Float
    let opacity: Float
    /// Index into `Scene3D.textures`; nil when the material has no image.
    let texture: Int?
    /// The material ignores lights (`unlit`).
    let isUnlit: Bool
}

/// One encoded diffuse texture. Decode it with `Scene3D.decodeTextureRGBA8(index:)`.
struct Texture3DInfo: Sendable, Equatable {
    let index: Int
    let name: String
    /// Declared size; the encoded header is authoritative once decoded.
    let width: Int
    let height: Int
    let isSRGB: Bool
    let hasAlpha: Bool
    /// The core cannot decode it (not PNG or JPEG): the material draws its diffuse colour.
    let isUndecodable: Bool
    let sourceBytes: Int
}

/// One drawable range in one of the scene's index buffers.
struct Draw3D: Sendable, Equatable {
    /// What a batch indexes.
    enum Topology: Sendable, Equatable {
        case triangles, lines, points
    }

    /// First index in the buffer `topology` names.
    let firstIndex: Int
    let indexCount: Int
    /// Index into `Scene3D.materials`; nil for none.
    let material: Int?
    /// Index into `Scene3D.nodes`.
    let node: Int
    let topology: Topology
}

/// One decoded 3D model: the core's `Reader3DScene` behind the `reader_3d_*` calls.
///
/// The geometry is an immutable arena the core owns. The `with…Bytes` accessors hand out its
/// pointers so the Metal renderer uploads with no intermediate copy, and they stay valid until
/// this object is deallocated (which calls `reader_3d_free` and drops the arena with it, so there
/// is no leak and no buffer left aliasing freed memory). Camera and display state (orbit, pan,
/// zoom, render mode, lighting, cross-section, node visibility) is mutable and lives in the core;
/// every mutation is serialised by `lock`, so a gesture on the main thread and an upload or a
/// poster render on a worker never enter the core at once.
final class Scene3D: @unchecked Sendable {
    private let handle: OpaquePointer
    private let lock = NSLock()
    private static let log = Logger(subsystem: Perf.subsystem, category: "model3d")

    /// The decoded records, read once at open while the arena is being built.
    let views: [View3DInfo]
    let nodes: [Node3DInfo]
    let materials: [Material3DInfo]
    let textures: [Texture3DInfo]
    let draws: [Draw3D]

    /// The arena's buffers, as pointers and element counts (bytes: 36, 4 and 24 per record).
    private let vertexBuffer: UnsafeRawPointer?
    private let vertexCount: Int
    private let triangleBuffer: UnsafeRawPointer?
    private let triangleCount: Int
    private let lineBuffer: UnsafeRawPointer?
    private let lineCount: Int
    private let pointBuffer: UnsafeRawPointer?
    private let pointCount: Int
    private let edgeBuffer: UnsafeRawPointer?
    private let edgeCount: Int
    private let creaseBuffer: UnsafeRawPointer?
    private let creaseCount: Int

    /// Takes ownership of a scene `reader_3d_open` gave: the caller must not free it again.
    init(handle: OpaquePointer) {
        self.handle = handle
        var n = 0
        // The pointers are the arena itself. Edges and creases are welded on their first getter
        // (one pass over every triangle), so they are built here, off the main thread at open,
        // and the renderer only ever sees stable addresses.
        let vertices = reader_3d_vertices(handle, &n)
        vertexBuffer = n > 0 ? UnsafeRawPointer(vertices) : nil
        vertexCount = n
        let triangles = reader_3d_indices(handle, &n)
        triangleBuffer = n > 0 ? UnsafeRawPointer(triangles) : nil
        triangleCount = n
        let lines = reader_3d_lines(handle, &n)
        lineBuffer = n > 0 ? UnsafeRawPointer(lines) : nil
        lineCount = n
        let points = reader_3d_points(handle, &n)
        pointBuffer = n > 0 ? UnsafeRawPointer(points) : nil
        pointCount = n
        let edges = reader_3d_edges(handle, &n)
        edgeBuffer = n > 0 ? UnsafeRawPointer(edges) : nil
        edgeCount = n
        let creases = reader_3d_creases(handle, &n)
        creaseBuffer = n > 0 ? UnsafeRawPointer(creases) : nil
        creaseCount = n

        var stringLength = 0
        let pool = reader_3d_strings(handle, &stringLength)
        let strings = pool.map { Data(bytes: $0, count: stringLength) } ?? Data()

        var count = 0
        if let records = reader_3d_views(handle, &count) {
            views = (0..<count).map { i in
                let v = records[i]
                let flags = v.flags
                return View3DInfo(index: i, name: Self.name(strings, v.name_offset, v.name_len),
                                  isDefault: flags & UInt32(READER_3D_VIEW_FLAG_DEFAULT) != 0,
                                  hasCamera: flags & UInt32(READER_3D_VIEW_FLAG_HAS_CAMERA) != 0,
                                  isOrthographic: flags & UInt32(READER_3D_VIEW_FLAG_ORTHOGRAPHIC) != 0,
                                  hasNodeOverrides: flags & UInt32(READER_3D_VIEW_FLAG_NODE_OVERRIDES) != 0)
            }
        } else {
            views = []
        }
        if let records = reader_3d_nodes(handle, &count) {
            nodes = (0..<count).map { i in
                let r = records[i]
                return Node3DInfo(index: i, name: Self.name(strings, r.name_offset, r.name_len),
                                  parent: r.parent >= 0 ? Int(r.parent) : nil,
                                  isVisible: r.visible != 0, opacity: r.opacity,
                                  world: Self.matrix(r.world),
                                  isDrawable: r.flags & UInt32(READER_3D_NODE_DRAWABLE) != 0)
            }
        } else {
            nodes = []
        }
        if let records = reader_3d_materials(handle, &count) {
            materials = (0..<count).map { i in
                let r = records[i]
                return Material3DInfo(
                    index: i, name: Self.name(strings, r.name_offset, r.name_len),
                    ambient: SIMD3(r.ambient.0, r.ambient.1, r.ambient.2),
                    diffuse: SIMD4(r.diffuse.0, r.diffuse.1, r.diffuse.2, r.diffuse.3),
                    specular: SIMD3(r.specular.0, r.specular.1, r.specular.2),
                    emissive: SIMD3(r.emissive.0, r.emissive.1, r.emissive.2),
                    shininess: r.shininess, opacity: r.opacity,
                    texture: r.texture == UInt32.max ? nil : Int(r.texture),
                    isUnlit: r.flags & UInt32(READER_3D_MATERIAL_UNLIT) != 0)
            }
        } else {
            materials = []
        }
        if let records = reader_3d_textures(handle, &count) {
            textures = (0..<count).map { i in
                let r = records[i]
                let flags = r.flags
                return Texture3DInfo(
                    index: i, name: Self.name(strings, r.name_offset, r.name_len),
                    width: Int(r.width), height: Int(r.height),
                    isSRGB: flags & UInt32(READER_3D_TEXTURE_SRGB) != 0,
                    hasAlpha: flags & UInt32(READER_3D_TEXTURE_HAS_ALPHA) != 0,
                    isUndecodable: flags & UInt32(READER_3D_TEXTURE_UNDECODABLE) != 0,
                    sourceBytes: Int(r.source_len))
            }
        } else {
            textures = []
        }
        if let records = reader_3d_draws(handle, &count) {
            draws = (0..<count).compactMap { i in
                let r = records[i]
                let topology: Draw3D.Topology
                switch Int32(bitPattern: r.flags) {
                case READER_3D_DRAW_TRIANGLES: topology = .triangles
                case READER_3D_DRAW_LINES: topology = .lines
                case READER_3D_DRAW_POINTS: topology = .points
                default: return nil
                }
                return Draw3D(firstIndex: Int(r.first_index), indexCount: Int(r.index_count),
                              material: r.material == UInt32.max ? nil : Int(r.material),
                              node: Int(r.node), topology: topology)
            }
        } else {
            draws = []
        }
    }

    deinit { reader_3d_free(handle) }

    // MARK: - Geometry (zero copy)

    /// The 36-byte vertices (`Reader3DVertex`: position, normal, uv, RGBA8).
    func withVertexBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(vertexBuffer, vertexCount * 36)
    }

    /// Triangle indices.
    func withIndexBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(triangleBuffer, triangleCount * 4)
    }

    /// Wireframe edges: two indices each, deduplicated across the whole scene.
    func withEdgeBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(edgeBuffer, edgeCount * 4)
    }

    /// Boundary and crease (dihedral at least 30 degrees) edges, two indices each.
    func withCreaseBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(creaseBuffer, creaseCount * 4)
    }

    /// Line indices, art the payload carries as lines.
    func withLineBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(lineBuffer, lineCount * 4)
    }

    /// Point indices.
    func withPointBytes<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(pointBuffer, pointCount * 4)
    }

    /// The vertex records themselves: the renderer's per-node edge split reads positions through
    /// them when a scene has more than one node with geometry.
    func withVertexRecords<R>(_ body: (UnsafeRawPointer?, Int) throws -> R) rethrows -> R {
        try body(vertexBuffer, vertexCount)
    }

    /// Indices in the arena's edge list (two per edge).
    var edgeIndexCount: Int { edgeCount }
    /// Indices in the arena's crease list (two per edge).
    var creaseIndexCount: Int { creaseCount }

    // MARK: - Textures

    /// Decode texture `index` to straight RGBA8, once in the core (kept for the scene's life):
    /// nil when it cannot be decoded. Off the main thread: a 2048-square takes a few milliseconds.
    func decodeTextureRGBA8(index: Int) -> (width: Int, height: Int, data: Data)? {
        var width: UInt32 = 0, height: UInt32 = 0, needed = 0
        let sized = lock.withLock {
            reader_3d_texture_decode(handle, UInt32(index), &width, &height, nil, 0, &needed)
        }
        guard sized == READER_STATUS_OK, needed > 0, needed <= 4096 * 4096 * 4 else { return nil }
        var data = Data(count: needed)
        let status = lock.withLock {
            data.withUnsafeMutableBytes { raw in
                reader_3d_texture_decode(handle, UInt32(index), &width, &height,
                                         raw.bindMemory(to: UInt8.self).baseAddress, needed, &needed)
            }
        }
        guard status == READER_STATUS_OK else { return nil }
        return (Int(width), Int(height), data)
    }

    // MARK: - Camera and display state

    /// The frame's camera, lights, background and clip planes (a `Reader3DCamera`).
    func camera() -> Reader3DCamera {
        var cam = Reader3DCamera()
        lock.withLock { _ = reader_3d_camera(handle, &cam) }
        return cam
    }

    /// The effective visibility of every node (an ancestor's hidden state inherited).
    func nodeVisibility() -> [Bool] {
        guard !nodes.isEmpty else { return [] }
        var flags: [UInt32] = []
        let words = lock.withLock { () -> Int in
            let required = reader_3d_node_visibility(handle, nil, 0)
            guard required > 0 else { return 0 }
            flags = [UInt32](repeating: 0, count: required)
            return reader_3d_node_visibility(handle, &flags, flags.count)
        }
        return (0..<nodes.count).map { i in
            i / 32 < words && flags[i / 32] & (UInt32(1) << UInt32(i % 32)) != 0
        }
    }

    /// Set the viewport in pixels (the camera's aspect and the pan scale).
    func resize(width: Int, height: Int) {
        guard width > 0, height > 0 else { return }
        apply { reader_3d_resize($0, UInt32(width), UInt32(height)) }
    }

    /// Orbit by yaw and pitch in degrees (a drag's full height is about 180).
    func orbit(dx: Float, dy: Float) {
        apply { reader_3d_orbit($0, dx, dy) }
    }

    /// Pan by pixels at the pivot's depth.
    func pan(dx: Float, dy: Float) {
        apply { reader_3d_pan($0, dx, dy) }
    }

    /// Dolly by a multiplicative factor (greater than 1 moves closer).
    func zoom(factor: Float) {
        apply { reader_3d_zoom($0, factor) }
    }

    /// Restore the default view, authored node state, solid rendering and no cross-section.
    func reset() {
        apply { reader_3d_reset($0) }
    }

    /// Apply a view from a `GoTo3DView` link, or a `/VA` index or name the UI picks.
    func setView(_ link: Model3DLink) {
        let name = Array((link.name ?? "").utf8)
        apply { handle in
            name.withUnsafeBufferPointer { bytes in
                reader_3d_set_view(handle, link.kind, UInt32(clamping: max(link.index, 0)),
                                   bytes.baseAddress, bytes.count)
            }
        }
    }

    /// Apply one of the annotation's views.
    func setView(_ target: Model3DViewTarget) {
        setView(target.link)
    }

    /// Apply a `/VA` view by index.
    func setView(index: Int) {
        setView(.index(index))
    }

    /// Apply a `/VA` view by its name (a `GoTo3DView /N` name).
    func setView(name: String) {
        setView(.name(name))
    }

    /// Replace the render mode (`/RM`).
    func setRenderMode(_ mode: RenderMode3D) {
        apply { reader_3d_set_render_mode($0, mode.raw) }
    }

    /// Replace the lighting scheme (`/LS`).
    func setLighting(_ scheme: Lighting3D) {
        apply { reader_3d_set_lighting($0, scheme.raw) }
    }

    /// Show or hide a node; its children inherit it.
    func setNodeVisible(_ node: Int, visible: Bool) {
        guard node >= 0, node < nodes.count else { return }
        apply { reader_3d_set_node_visible($0, UInt32(node), visible ? 1 : 0) }
    }

    /// Cut the model with one plane perpendicular to `axis` at `position` (0...1 along the scene's
    /// bounds), or remove the cut with `.off`. The cut is hollow: this viewer has no section caps.
    func setCrossSection(axis: CrossSectionAxis, position: Float) {
        let p = position.isFinite ? min(max(position, 0), 1) : 0.5
        apply { reader_3d_set_cross_section($0, axis.raw, p) }
    }

    /// Rasterise the current frame in software as opaque BGRX (Core Animation's own format): the
    /// poster and the GPU-off fallback, the same contract as `FfiDocument.render`. Off the main
    /// thread for anything but a small view.
    func renderSoftwareBGRX(width: Int, height: Int, cancel: Cancel) -> CGImage? {
        guard width > 0, height > 0, width <= 2048, height <= 2048, !cancel.isCancelled else { return nil }
        let stride = (width * 4 + 63) & ~63
        let size = stride * height
        let pixels = UnsafeMutableRawPointer.allocate(byteCount: size, alignment: 64)
        let status = lock.withLock {
            reader_3d_render_software(handle, UInt32(width), UInt32(height), UInt32(READER_RENDER_BGRX),
                                      pixels.assumingMemoryBound(to: UInt8.self), stride, size,
                                      cancel.handle, nil)
        }
        guard status == READER_STATUS_OK else {
            pixels.deallocate()
            if status != READER_STATUS_CANCELLED {
                Self.log.error("3D poster: \(String(cString: reader_last_error()), privacy: .public)")
            }
            return nil
        }
        // The provider takes the pixels and frees them with itself; from here the image owns them.
        guard let provider = CGDataProvider(dataInfo: nil, data: pixels, size: size, releaseData: { _, data, _ in
            UnsafeMutableRawPointer(mutating: data).deallocate()
        }) else {
            pixels.deallocate()
            return nil
        }
        guard let space = CGColorSpace(name: CGColorSpace.sRGB),
              let image = CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32,
                                  bytesPerRow: stride, space: space,
                                  bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue
                                      | CGBitmapInfo.byteOrder32Little.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        else { return nil }
        return image
    }

    // MARK: - Internals

    @discardableResult
    private func apply(_ body: (OpaquePointer) -> ReaderStatus) -> Bool {
        let status = lock.withLock { body(handle) }
        guard status == READER_STATUS_OK else {
            Self.log.error("3D: \(String(cString: reader_last_error()), privacy: .public)")
            return false
        }
        return true
    }

    private static func name(_ strings: Data, _ offset: UInt32, _ length: UInt32) -> String {
        guard length > 0 else { return "" }
        let start = Int(offset), end = start + Int(length)
        guard start >= 0, end <= strings.count else { return "" }
        return String(decoding: strings[start..<end], as: UTF8.self)
    }

    private static func matrix(_ flat: (Float, Float, Float, Float, Float, Float, Float, Float,
                                        Float, Float, Float, Float, Float, Float, Float, Float)) -> simd_float4x4 {
        let value = flat
        return withUnsafeBytes(of: value) { raw in
            let f = raw.bindMemory(to: Float.self)
            return simd_float4x4(columns: (SIMD4(f[0], f[1], f[2], f[3]),
                                           SIMD4(f[4], f[5], f[6], f[7]),
                                           SIMD4(f[8], f[9], f[10], f[11]),
                                           SIMD4(f[12], f[13], f[14], f[15])))
        }
    }
}

// MARK: - The document

extension FfiDocument {
    /// Page `page`'s `/Subtype /3D` annotations, in `/Annots` order. Dictionaries only: no stream
    /// is decoded, and a page without 3D allocates nothing.
    func models3D(page: Int) -> [Model3DInfo] {
        guard page >= 0, page < pageCount else { return [] }
        let count = reader_page_models_3d(handle, UInt32(page), nil, 0)
        guard count > 0 else { return [] }
        var list = [ReaderPageModel3D](repeating: ReaderPageModel3D(), count: count)
        let filled = reader_page_models_3d(handle, UInt32(page), &list, count)
        return list.prefix(min(filled, count)).map(Model3DInfo.init)
    }

    /// Decode the 3D annotation at place `annotIndex` of `page` into a scene, opening on the
    /// annotation's resolved default view. Off the main thread: a large model is tens of
    /// milliseconds. The scene owns its arena and outlives this document, so close the tab's
    /// document before the scene only if the scene is released first (the reader's order).
    func openScene3D(page: Int, annotIndex: Int, cancel: Cancel) throws -> Scene3D {
        guard page >= 0, page < pageCount, annotIndex >= 0 else { throw FfiError(READER_STATUS_INVALID_ARGUMENT) }
        var scene: OpaquePointer?
        let status = reader_3d_open(handle, UInt32(page), UInt32(annotIndex), cancel.handle, &scene)
        guard status == READER_STATUS_OK, let scene else { throw FfiError(status) }
        return Scene3D(handle: scene)
    }
}
