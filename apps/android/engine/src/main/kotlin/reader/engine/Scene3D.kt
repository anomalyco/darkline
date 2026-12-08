package reader.engine

import android.graphics.Bitmap
import java.io.Closeable
import java.nio.ByteBuffer
import java.nio.ByteOrder
import reader.ffi.Native

/** One of a scene's draw batches: a range in the buffer its topology flag names. */
class Draw3DInfo internal constructor(
    val firstIndex: Int,
    val indexCount: Int,
    /** Index into [Scene3D.materials], or -1 for none. */
    val material: Int,
    /** Index into [Scene3D.nodes]. */
    val node: Int,
    val flags: Int,
) {
    val triangles: Boolean get() = flags and Native.MODEL_3D_DRAW_TRIANGLES != 0
    val lines: Boolean get() = flags and Native.MODEL_3D_DRAW_LINES != 0
    val points: Boolean get() = flags and Native.MODEL_3D_DRAW_POINTS != 0
}

/** A surface material. Colours are straight sRGB 0..1, as the core's renderers consume them. */
class Material3DInfo internal constructor(
    val name: String,
    val ambient: FloatArray,
    val diffuse: FloatArray,
    val specular: FloatArray,
    val emissive: FloatArray,
    val shininess: Float,
    val opacity: Float,
    /** Index into [Scene3D.textures], or -1 for none. */
    val texture: Int,
    val unlit: Boolean,
)

/** One node instance of the scene graph (depth first, a parent's index is below its children's). */
class Node3DInfo internal constructor(
    val name: String,
    /** Parent node index, or -1 for a root. */
    val parent: Int,
    /** Authored visibility before /NA overrides (the viewer's effective one comes from [Scene3D.nodeVisibility]). */
    val visible: Boolean,
    /** Authored opacity 0..1 before overrides. */
    val opacity: Float,
    /** Column-major node-to-scene transform (16 floats; read-only). */
    val world: FloatArray,
    /** Column-major inverse-transpose of [world]'s 3x3, for normals (9 floats; read-only). */
    val normalMatrix: FloatArray,
    val drawable: Boolean,
    val animated: Boolean,
)

/** One /VA view: its name and what the file says about its camera. */
class View3DInfo internal constructor(
    val name: String,
    val flags: Int,
) {
    /** The annotation's resolved default view (/3DV, else /DV, else the first). */
    val isDefault get() = flags and Native.MODEL_3D_VIEW_FLAG_DEFAULT != 0
    /** The view names a camera (/C2W); without one it shows the artwork's. */
    val hasCamera get() = flags and Native.MODEL_3D_VIEW_FLAG_HAS_CAMERA != 0
    /** /P is orthographic. */
    val orthographic get() = flags and Native.MODEL_3D_VIEW_FLAG_ORTHOGRAPHIC != 0
    /** /NA overrides nodes. */
    val overridesNodes get() = flags and Native.MODEL_3D_VIEW_FLAG_NODE_OVERRIDES != 0
}

/** One encoded texture the scene holds: decode it with [Scene3D.decodeTextureRGBA8]. */
class Texture3DInfo internal constructor(
    val name: String,
    /** Declared width (the decoded header is authoritative). */
    val width: Int,
    /** Declared height. */
    val height: Int,
    val flags: Int,
    /** Encoded bytes the scene holds for the decode. */
    val sourceLen: Int,
) {
    val srgb get() = flags and Native.MODEL_3D_TEXTURE_SRGB != 0
    val hasAlpha get() = flags and Native.MODEL_3D_TEXTURE_HAS_ALPHA != 0
    /** No codec this build has reads its bytes: the material draws its base colour. */
    val undecodable get() = flags and Native.MODEL_3D_TEXTURE_UNDECODABLE != 0
}

/** Decoded straight RGBA8 pixels: [rgba] is [width] * [height] * 4 bytes, rows top to bottom. */
class DecodedTexture3D(val width: Int, val height: Int, val rgba: ByteArray)

/**
 * Everything a GPU needs for one frame, in the same space and order the desktop and web
 * renderers use: column-major matrices, linear ambient, the resolved lights, the background and
 * the /SA cross-section planes. projection * view * node.world * position is the clip-space
 * vertex. Reused by [Scene3D.camera] so a 120 Hz viewport allocates nothing per frame.
 */
class Camera3DFrame {
    /** World-to-camera, column-major, translation included (16 floats). */
    val view = FloatArray(16)

    /** Camera-to-clip, column-major (16 floats). */
    val projection = FloatArray(16)

    /** Eye in scene space. */
    val eye = FloatArray(3)

    /** Orbit pivot in scene space. */
    val target = FloatArray(3)

    /** Linear ambient RGB. */
    val ambient = FloatArray(3)

    /** Background RGBA; alpha 0 only for a transparent poster. */
    val background = FloatArray(4)

    /** Four lights: direction xyz in each light's four floats (travel direction). */
    val lightDirections = FloatArray(16)

    /** Four lights: colour rgb in each light's four floats. */
    val lightColors = FloatArray(16)

    /** Two clip planes as [nx, ny, nz, d] (camera-relative: dot(p - eye, xyz) + d <= 0 is kept). */
    val clipPlanes = FloatArray(8)

    var near = 0f
    var far = 0f

    /** [Native.MODEL_3D_MODE_*]. */
    var renderMode = Native.MODEL_3D_MODE_SOLID

    /** [Native.MODEL_3D_LIGHT_*]. */
    var lighting = Native.MODEL_3D_LIGHT_ARTWORK

    /** Valid entries in [lightDirections] and [lightColors] (at most 4). */
    var lightCount = 0

    /** Valid entries in [clipPlanes] (at most 2). */
    var clipCount = 0

    /** [Native.MODEL_3D_CAMERA_*] flags. */
    var flags = 0

    /** The applied /VA index, or -1 when the camera was changed since. */
    var activeView = -1

    val orthographic get() = flags and Native.MODEL_3D_CAMERA_ORTHOGRAPHIC != 0
    val mirroredX get() = flags and Native.MODEL_3D_CAMERA_MIRROR_X != 0
}

/**
 * A decoded 3D annotation: the core's immutable scene, camera, render-mode and node state, plus
 * the geometry buffers a GPU uploads once.
 *
 * Opened with [Document.openScene3D] off the main thread. It is independent of the document it
 * came from (the core copied the model), so a page turn may close the document while a viewport
 * still shows this scene; close it once the viewport is detached. Every call is serialised, so a
 * UI gesture, a node toggle and the GL thread's per-frame camera read may interleave safely.
 *
 * The buffers handed to [withBuffers] point straight at the core's arena: valid only until
 * [close], and by contract only for the block's duration. Upload them, never keep them, or a
 * frame drawn after close reads freed memory.
 */
class Scene3D internal constructor(private var handle: Long) : Closeable {
    private val lock = Any()
    private val cameraRecord = ByteBuffer.allocateDirect(Native.MODEL_3D_CAMERA).order(ByteOrder.nativeOrder())
    private var softwarePixels: ByteBuffer? = null

    /**
     * Bumped by every state call a renderer may need to see (a view, a node toggle, reset).
     * A viewport re-reads node visibility only when it changes, so orbit and zoom cost one
     * comparison, not a copy of every node's state.
     */
    @Volatile
    var stateRevision = 0L
        private set

    /** The /VA views, in file order (read-only). */
    val views: List<View3DInfo>

    /** Every node, depth first (read-only). */
    val nodes: List<Node3DInfo>

    /** The materials (read-only). */
    val materials: List<Material3DInfo>

    /** The encoded textures, decoded lazily (read-only). */
    val textures: List<Texture3DInfo>

    /** The scene's draw batches (read-only; a GPU renderer keeps its own static copy). */
    val draws: List<Draw3DInfo>

    init {
        check(handle != 0L) { "a 3D scene needs a handle" }
        val h = handle
        val pool = bytes(Native.model3DStrings(h))
        fun name(offset: Int, length: Int): String =
            if (length <= 0 || offset < 0 || offset + length > pool.size) "" else String(pool, offset, length, Charsets.UTF_8)

        val viewRecords = Native.model3DViews(h).order(ByteOrder.nativeOrder())
        views = List(viewRecords.capacity() / Native.MODEL_3D_VIEW) { i ->
            val o = i * Native.MODEL_3D_VIEW
            View3DInfo(name(viewRecords.getInt(o), viewRecords.getInt(o + 4)), viewRecords.getInt(o + 8))
        }

        val nodeRecords = Native.model3DNodes(h).order(ByteOrder.nativeOrder())
        nodes = List(nodeRecords.capacity() / Native.MODEL_3D_NODE) { i ->
            val o = i * Native.MODEL_3D_NODE
            val world = FloatArray(16) { nodeRecords.getFloat(o + 20 + it * 4) }
            val normal = FloatArray(9) { nodeRecords.getFloat(o + 84 + it * 4) }
            val flags = nodeRecords.getInt(o + 120)
            Node3DInfo(
                name = name(nodeRecords.getInt(o), nodeRecords.getInt(o + 4)),
                parent = nodeRecords.getInt(o + 8),
                visible = nodeRecords.getInt(o + 12) != 0,
                opacity = nodeRecords.getFloat(o + 16).coerceIn(0f, 1f),
                world = world,
                normalMatrix = normal,
                drawable = flags and Native.MODEL_3D_NODE_DRAWABLE != 0,
                animated = flags and Native.MODEL_3D_NODE_ANIMATED != 0,
            )
        }

        val materialRecords = Native.model3DMaterials(h).order(ByteOrder.nativeOrder())
        materials = List(materialRecords.capacity() / Native.MODEL_3D_MATERIAL) { i ->
            val o = i * Native.MODEL_3D_MATERIAL
            val texture = materialRecords.getInt(o + 60)
            Material3DInfo(
                name = name(materialRecords.getInt(o + 68), materialRecords.getInt(o + 72)),
                ambient = FloatArray(3) { materialRecords.getFloat(o + it * 4) },
                diffuse = FloatArray(4) { materialRecords.getFloat(o + 12 + it * 4) },
                specular = FloatArray(3) { materialRecords.getFloat(o + 28 + it * 4) },
                emissive = FloatArray(3) { materialRecords.getFloat(o + 40 + it * 4) },
                shininess = materialRecords.getFloat(o + 52),
                opacity = materialRecords.getFloat(o + 56).coerceIn(0f, 1f),
                texture = if (texture == -1) -1 else texture,
                unlit = materialRecords.getInt(o + 64) and Native.MODEL_3D_MATERIAL_UNLIT != 0,
            )
        }

        val textureRecords = Native.model3DTextures(h).order(ByteOrder.nativeOrder())
        textures = List(textureRecords.capacity() / Native.MODEL_3D_TEXTURE) { i ->
            val o = i * Native.MODEL_3D_TEXTURE
            Texture3DInfo(
                name = name(textureRecords.getInt(o), textureRecords.getInt(o + 4)),
                width = textureRecords.getInt(o + 8),
                height = textureRecords.getInt(o + 12),
                flags = textureRecords.getInt(o + 16),
                sourceLen = textureRecords.getInt(o + 20),
            )
        }

        val drawRecords = Native.model3DDraws(h).order(ByteOrder.nativeOrder())
        draws = List(drawRecords.capacity() / Native.MODEL_3D_DRAW) { i ->
            val o = i * Native.MODEL_3D_DRAW
            val material = drawRecords.getInt(o + 8)
            Draw3DInfo(
                firstIndex = drawRecords.getInt(o),
                indexCount = drawRecords.getInt(o + 4),
                material = if (material == -1) -1 else material,
                node = drawRecords.getInt(o + 12),
                flags = drawRecords.getInt(o + 16),
            )
        }
    }

    /**
     * Lends the scene's geometry: direct read-only views over the core's arena, valid only
     * inside [block] and only until [close]. A GPU uploads them (glBufferData) and drops them.
     * Throws if the scene was closed, rather than lend freed memory.
     */
    fun <T> withBuffers(block: (Buffers3D) -> T): T = synchronized(lock) {
        val h = handle
        check(h != 0L) { "the 3D scene is closed" }
        block(
            Buffers3D(
                vertices = Native.model3DVertices(h).order(ByteOrder.nativeOrder()),
                indices = Native.model3DIndices(h).order(ByteOrder.nativeOrder()),
                edges = Native.model3DEdges(h).order(ByteOrder.nativeOrder()),
                creases = Native.model3DCreases(h).order(ByteOrder.nativeOrder()),
                lines = Native.model3DLines(h).order(ByteOrder.nativeOrder()),
                points = Native.model3DPoints(h).order(ByteOrder.nativeOrder()),
                draws = Native.model3DDraws(h).order(ByteOrder.nativeOrder()),
                materials = Native.model3DMaterials(h).order(ByteOrder.nativeOrder()),
                nodes = Native.model3DNodes(h).order(ByteOrder.nativeOrder()),
                views = Native.model3DViews(h).order(ByteOrder.nativeOrder()),
                textures = Native.model3DTextures(h).order(ByteOrder.nativeOrder()),
                strings = Native.model3DStrings(h).order(ByteOrder.nativeOrder()),
            ),
        )
    }

    /** The viewport's size in pixels: the camera's aspect and pan scale. Call on every resize. */
    fun resize(width: Int, height: Int): Boolean = use(false) { Native.model3DResize(it, width, height) == OK }

    /** Orbit by yaw and pitch in degrees (a drag's full height is about 180). */
    fun orbit(dyawDeg: Float, dpitchDeg: Float): Boolean = use(false) { Native.model3DOrbit(it, dyawDeg, dpitchDeg) == OK }

    /** Pan by pixels at the pivot's depth. */
    fun pan(dxPx: Float, dyPx: Float): Boolean = use(false) { Native.model3DPan(it, dxPx, dyPx) == OK }

    /** Dolly by a multiplicative factor (greater than 1 moves closer). */
    fun zoom(factor: Float): Boolean = use(false) { Native.model3DZoom(it, factor) == OK }

    /** Restore the default view, authored node state, solid rendering and no cross-section. */
    fun reset(): Boolean = use(false) { h ->
        val ok = Native.model3DReset(h) == OK
        if (ok) stateRevision++
        ok
    }

    /** Apply a view: [kind] [Native.MODEL_3D_VIEW_*]; [index] for INDEX, [name] for NAME. */
    fun setView(kind: Int, index: Int = 0, name: String? = null): Boolean = use(false) { h ->
        val ok = Native.model3DSetView(h, kind, index, name) == OK
        if (ok) stateRevision++
        ok
    }

    /** Replace the render mode ([Native.MODEL_3D_MODE_*]). */
    fun setRenderMode(mode: Int): Boolean = use(false) { h ->
        val ok = Native.model3DRenderMode(h, mode) == OK
        if (ok) stateRevision++
        ok
    }

    /** Replace the lighting scheme ([Native.MODEL_3D_LIGHT_*]). */
    fun setLighting(scheme: Int): Boolean = use(false) { h ->
        val ok = Native.model3DLighting(h, scheme) == OK
        if (ok) stateRevision++
        ok
    }

    /** Show or hide a node; its children inherit it. */
    fun setNodeVisible(nodeIndex: Int, visible: Boolean): Boolean = use(false) { h ->
        val ok = Native.model3DNodeVisible(h, nodeIndex, visible) == OK
        if (ok) stateRevision++
        ok
    }

    /** Cut along [axis] ([Native.MODEL_3D_AXIS_X] ... , any negative value turns it off) at [pos] 0..1. */
    fun setCrossSection(axis: Int, pos: Float): Boolean = use(false) { h ->
        val ok = Native.model3DCrossSection(h, axis, pos) == OK
        if (ok) stateRevision++
        ok
    }

    /** The frame's camera, lights, background and clip planes (a new one each call). */
    fun camera(): Camera3DFrame = Camera3DFrame().also { camera(it) }

    /** Fills [out] with the frame's camera; false when the scene is closed or the core refused. */
    fun camera(out: Camera3DFrame): Boolean = use(false) { h ->
        cameraRecord.clear()
        if (Native.model3DCamera(h, cameraRecord) != OK) return@use false
        readCamera(cameraRecord, out)
        true
    }

    /** The effective visibility of every node (bit i is node i), as [nodes]' count. */
    fun nodeVisibility(): BooleanArray = use(BooleanArray(nodes.size)) { h ->
        val raw = Native.model3DNodeVisibility(h) ?: return@use BooleanArray(nodes.size)
        val words = raw.size / 4
        if (words == 0) return@use BooleanArray(nodes.size)
        val buf = ByteBuffer.wrap(raw).order(ByteOrder.nativeOrder())
        BooleanArray(nodes.size) { i ->
            i / 32 < words && (buf.getInt((i / 32) * 4) ushr (i % 32)) and 1 != 0
        }
    }

    /**
     * Draws the current frame in software straight into [bitmap] (ARGB_8888): the GPU-off path
     * and the poster fallback. Uses READER_RENDER_RGBX, so every pixel is opaque. Off the main
     * thread; [cancel] may be null. False when the scene is closed, the bitmap is the wrong
     * format or the core couldn't draw it.
     */
    fun renderSoftware(bitmap: Bitmap, cancel: Cancel?): Boolean = use(false) { h ->
        if (bitmap.config != Bitmap.Config.ARGB_8888) return@use false
        val width = bitmap.width
        val height = bitmap.height
        if (width <= 0 || height <= 0) return@use false
        val needed = width * height * 4
        var pixels = softwarePixels
        if (pixels == null || pixels.capacity() < needed) {
            pixels = ByteBuffer.allocateDirect(needed)
            softwarePixels = pixels
        }
        pixels.clear()
        val stats = LongArray(6)
        if (Native.model3DRenderSoftware(h, width, height, RENDER_RGBX, pixels, width * 4, cancel?.handle ?: 0L, stats) != OK) {
            return@use false
        }
        pixels.rewind()
        bitmap.copyPixelsFromBuffer(pixels)
        true
    }

    /** Decodes texture [index] to straight RGBA8, or null when it can't be decoded. */
    fun decodeTextureRGBA8(index: Int): DecodedTexture3D? = synchronized(lock) {
        val h = handle
        if (h == 0L) return@synchronized null
        val out = IntArray(3)
        if (Native.model3DTextureDecode(h, index, out, null) != OK) return@synchronized null
        val (width, height, needed) = out
        if (width <= 0 || height <= 0 || needed <= 0) return@synchronized null
        val pixels = ByteBuffer.allocateDirect(needed)
        if (Native.model3DTextureDecode(h, index, out, pixels) != OK) return@synchronized null
        val rgba = ByteArray(needed)
        pixels.rewind()
        pixels.get(rgba)
        DecodedTexture3D(width, height, rgba)
    }

    /** Frees the core's scene. Idempotent; the buffers [withBuffers] lent are invalid after it. */
    override fun close() = synchronized(lock) {
        if (handle != 0L) Native.model3DFree(handle)
        handle = 0L
        softwarePixels = null
    }

    private fun <T> use(fallback: T, block: (Long) -> T): T = synchronized(lock) {
        val h = handle
        if (h == 0L) fallback else block(h)
    }

    private fun readCamera(buf: ByteBuffer, out: Camera3DFrame) {
        for (i in 0 until 16) out.view[i] = buf.getFloat(i * 4)
        for (i in 0 until 16) out.projection[i] = buf.getFloat(64 + i * 4)
        for (i in 0 until 3) out.eye[i] = buf.getFloat(128 + i * 4)
        for (i in 0 until 3) out.target[i] = buf.getFloat(144 + i * 4)
        for (i in 0 until 3) out.ambient[i] = buf.getFloat(160 + i * 4)
        for (i in 0 until 4) out.background[i] = buf.getFloat(176 + i * 4)
        for (i in 0 until 4) {
            val at = 192 + i * 32
            for (j in 0 until 4) out.lightDirections[i * 4 + j] = buf.getFloat(at + j * 4)
            for (j in 0 until 4) out.lightColors[i * 4 + j] = buf.getFloat(at + 16 + j * 4)
        }
        for (i in 0 until 8) out.clipPlanes[i] = buf.getFloat(320 + i * 4)
        out.near = buf.getFloat(352)
        out.far = buf.getFloat(356)
        out.renderMode = buf.getInt(360)
        out.lighting = buf.getInt(364)
        out.lightCount = buf.getInt(368).coerceIn(0, 4)
        out.clipCount = buf.getInt(372).coerceIn(0, 2)
        out.flags = buf.getInt(376)
        val view = buf.getInt(380)
        out.activeView = if (view < 0) -1 else view
    }

    companion object {
        private const val OK = 0
        private const val RENDER_RGBX = 2 // READER_RENDER_RGBX

        /** Wraps a handle [Document.openScene3D] got; null for 0. Frees the scene if reading its records fails. */
        internal fun open(handle: Long): Scene3D? {
            if (handle == 0L) return null
            return try {
                Scene3D(handle)
            } catch (t: Throwable) {
                Native.model3DFree(handle)
                throw t
            }
        }

        // The string pool read once, as Document's records are: the absolute bulk get is API 35.
        private fun bytes(b: ByteBuffer) = ByteArray(b.capacity()).also { b.duplicate().apply { position(0) }.get(it) }
    }
}

/** The geometry buffers [Scene3D.withBuffers] lends: direct views over the core's arena. */
class Buffers3D internal constructor(
    /** 36-byte vertex records (position, normal, uv, sRGB RGBA as normalized bytes). */
    val vertices: ByteBuffer,
    /** Triangle indices (u32). */
    val indices: ByteBuffer,
    /** Deduplicated wireframe edges, two indices each (built on the first call). */
    val edges: ByteBuffer,
    /** Boundary and crease edges, two indices each (built with the edges). */
    val creases: ByteBuffer,
    /** Line indices (u32). */
    val lines: ByteBuffer,
    /** Point indices (u32). */
    val points: ByteBuffer,
    /** 24-byte draw records. */
    val draws: ByteBuffer,
    /** 76-byte material records. */
    val materials: ByteBuffer,
    /** 124-byte node records. */
    val nodes: ByteBuffer,
    /** 16-byte view records. */
    val views: ByteBuffer,
    /** 24-byte texture records. */
    val textures: ByteBuffer,
    /** The UTF-8 bytes the records' name offsets are into. */
    val strings: ByteBuffer,
)
