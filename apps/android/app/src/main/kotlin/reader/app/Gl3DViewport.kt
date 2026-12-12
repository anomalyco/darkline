package reader.app

import android.content.ComponentCallbacks2
import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Rect
import android.graphics.SurfaceTexture
import android.opengl.EGL14
import android.opengl.EGLConfig
import android.opengl.EGLContext
import android.opengl.EGLDisplay
import android.opengl.EGLExt
import android.opengl.EGLSurface
import android.opengl.GLES30
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.util.Log
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.widget.FrameLayout
import java.nio.Buffer
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.math.max
import kotlin.math.min
import reader.engine.Buffers3D
import reader.engine.Camera3DFrame
import reader.engine.Draw3DInfo
import reader.engine.Node3DInfo
import reader.engine.Scene3D
import reader.ffi.Native

private const val VERTEX_SHADER = """#version 300 es
precision highp float;
layout(location = 0) in vec3 aPos;
layout(location = 1) in vec3 aNormal;
layout(location = 2) in vec2 aUv;
layout(location = 3) in vec4 aColor;
uniform mat4 uView;
uniform mat4 uProjection;
uniform mat4 uModel;
uniform vec3 uEye;
uniform vec4 uMode;
out vec3 vWorld;
out vec3 vRel;
out vec3 vNormal;
out vec2 vUv;
out vec4 vColor;
void main() {
    vec4 world = uModel * vec4(aPos, 1.0);
    // Model matrices and /SA clip planes are in scene space; uView carries the camera translation.
    vWorld = world.xyz;
    vRel = world.xyz - uEye;
    vec4 clip = uProjection * (uView * world);
    // Outlines sit on the faces they trace; the w multiply applies the bias after the divide.
    clip.z -= uMode.z * clip.w;
    // The core's projection is 0..1 in depth (WebGPU's convention); GL wants -1..1.
    gl_Position = vec4(clip.x, clip.y, clip.z * 2.0 - clip.w, clip.w);
    vNormal = mat3(uModel) * aNormal;
    vUv = aUv;
    vColor = aColor;
    // One-pixel points are nearly invisible on a high-density panel; two is the smallest legible.
    gl_PointSize = 2.0;
}
"""

private const val SURFACE_SHADER = """#version 300 es
precision highp float;
uniform highp sampler2D uTexture;
uniform vec4 uDiffuse;
uniform vec4 uSpecular;
uniform vec4 uEmissive;
uniform vec4 uMode;
uniform vec4 uAmbient;
uniform vec4 uParams;
uniform vec4 uPlanes[2];
uniform vec4 uLightDir[4];
uniform vec4 uLightColor[4];
in vec3 vWorld;
in vec3 vRel;
in vec3 vNormal;
in vec2 vUv;
in vec4 vColor;
out vec4 outColor;

vec3 unit3(vec3 v) { return v / max(length(v), 1e-12); }

vec3 toLinear(vec3 c) {
    vec3 l = clamp(c, 0.0, 1.0);
    vec3 hi = pow((l + 0.055) / 1.055, vec3(2.4));
    return mix(l / 12.92, hi, step(vec3(0.04045), l));
}

vec3 toSrgb(vec3 c) {
    vec3 l = max(c, 0.0);
    vec3 hi = 1.055 * pow(l, vec3(1.0 / 2.4)) - 0.055;
    return mix(l * 12.92, hi, step(vec3(0.0031308), l));
}

// Inside the kept side of every /SA half-space? The planes arrive in scene space.
bool cut(vec3 p) {
    for (int i = 0; i < 2; i++) {
        if (float(i) >= uParams.y) break;
        vec4 plane = uPlanes[i];
        if (dot(p, plane.xyz) + plane.w > 0.0) return true;
    }
    return false;
}

// Blinn-Phong against the resolved /LS rig. The caller has turned the normal to face the eye,
// so an open shell lights like a closed one.
vec3 shade(vec3 n, vec3 view, vec3 albedo, vec3 specular, float shininess) {
    vec3 diffuse = uAmbient.rgb;
    vec3 gloss = vec3(0.0);
    int count = int(uParams.x);
    for (int i = 0; i < 4; i++) {
        if (i >= count) break;
        vec3 l = -uLightDir[i].xyz;
        float ndl = max(dot(n, l), 0.0);
        diffuse += uLightColor[i].rgb * ndl;
        vec3 h = unit3(l + view);
        gloss += uLightColor[i].rgb * ndl * pow(max(dot(n, h), 0.0), shininess);
    }
    return albedo * diffuse + specular * gloss;
}

void main() {
    // Sampled before any discard so the sample stays in uniform control flow.
    vec4 texel = texture(uTexture, vUv);
    if (cut(vWorld)) discard;
    vec3 albedo = toLinear(uDiffuse.rgb) * toLinear(vColor.rgb) * toLinear(texel.rgb);
    float alpha = uDiffuse.a * vColor.a * texel.a;
    if (uParams.z > 0.0) alpha = uParams.z;
    // Open shells are common in exported models: turn the normal, never cull.
    vec3 n = unit3(vNormal);
    if (!gl_FrontFacing) n = -n;
    vec3 view = unit3(-vRel);
    vec3 lit = toLinear(uEmissive.rgb);
    if (uMode.x > 0.5) {
        lit += shade(n, view, albedo, toLinear(uSpecular.rgb), max(uSpecular.w, 1.0));
    } else {
        lit += albedo;
    }
    lit += albedo * uMode.w;
    float a = clamp(alpha, 0.0, 1.0);
    outColor = vec4(toSrgb(lit) * a, a);
}
"""

private const val LINE_SHADER = """#version 300 es
precision highp float;
uniform vec4 uDiffuse;
uniform vec4 uAux;
uniform vec4 uMode;
uniform vec4 uAmbient;
uniform vec4 uParams;
uniform vec4 uPlanes[2];
uniform vec4 uLightDir[4];
uniform vec4 uLightColor[4];
in vec3 vWorld;
in vec3 vRel;
in vec3 vNormal;
in vec2 vUv;
in vec4 vColor;
out vec4 outColor;

vec3 unit3(vec3 v) { return v / max(length(v), 1e-12); }

vec3 toLinear(vec3 c) {
    vec3 l = clamp(c, 0.0, 1.0);
    vec3 hi = pow((l + 0.055) / 1.055, vec3(2.4));
    return mix(l / 12.92, hi, step(vec3(0.04045), l));
}

vec3 toSrgb(vec3 c) {
    vec3 l = max(c, 0.0);
    vec3 hi = 1.055 * pow(l, vec3(1.0 / 2.4)) - 0.055;
    return mix(l * 12.92, hi, step(vec3(0.0031308), l));
}

bool cut(vec3 p) {
    for (int i = 0; i < 2; i++) {
        if (float(i) >= uParams.y) break;
        vec4 plane = uPlanes[i];
        if (dot(p, plane.xyz) + plane.w > 0.0) return true;
    }
    return false;
}

vec3 shade(vec3 n, vec3 view, vec3 albedo, vec3 specular, float shininess) {
    vec3 diffuse = uAmbient.rgb;
    vec3 gloss = vec3(0.0);
    int count = int(uParams.x);
    for (int i = 0; i < 4; i++) {
        if (i >= count) break;
        vec3 l = -uLightDir[i].xyz;
        float ndl = max(dot(n, l), 0.0);
        diffuse += uLightColor[i].rgb * ndl;
        vec3 h = unit3(l + view);
        gloss += uLightColor[i].rgb * ndl * pow(max(dot(n, h), 0.0), shininess);
    }
    return albedo * diffuse + specular * gloss;
}

void main() {
    if (cut(vWorld)) discard;
    vec3 albedo = uAux.rgb;
    float alpha = uAux.a;
    if (uMode.y > 0.5) {
        // Shaded wireframe and vertices: the material's own colour, per vertex.
        albedo = uDiffuse.rgb * vColor.rgb;
        alpha = uDiffuse.a * vColor.a;
    }
    albedo = toLinear(albedo);
    vec3 lit = albedo;
    if (uMode.x > 0.5) {
        lit = shade(unit3(vNormal), unit3(-vRel), albedo, vec3(0.0), 1.0);
    }
    float a = clamp(alpha, 0.0, 1.0);
    outColor = vec4(toSrgb(lit) * a, a);
}
"""

/**
 * A 3D annotation's viewport: a FrameLayout holding a child TextureView whose own GL thread draws
 * the decoded scene with OpenGL ES 3.0, one frame per [requestRender] and none while nobody
 * touches it, plus a sibling View that takes over when the software fallback draws.
 *
 * TextureView, not SurfaceView: the page view and Compose draw over the pages in one window, and
 * a SurfaceView punches its own layer through them (it lags a pinch that transforms the page, is
 * missing from a Bitmap capture, and sits unreliably inside a Dialog). TextureView composites in
 * order and can be transformed with the page at the cost of one extra GPU copy of this region.
 *
 * The fallback is a sibling View, never the TextureView's background: TextureView forbids
 * setBackground* on Android API 24+ and throws UnsupportedOperationException (AND-01).
 *
 * Lifetimes, so nothing outlives its context:
 * - the GL thread and its EGL display/context start with [attach] (the first activation) and end
 *   with [detach] or [release], which also deletes every buffer and texture;
 * - the TextureView's surface comes and goes with its window: it is adopted when available and
 *   destroyed (EGL surface first, then the SurfaceTexture) when the window tears it down;
 * - the [Scene3D] is the caller's: attach it, keep it open while it shows, and close it after
 *   [detach] (the view never closes it).
 *
 * If EGL 3.0 can't be had (an old driver, a lost context) the viewport falls back to the core's
 * software rasteriser into a Bitmap drawn by the sibling View, and says so through [onReady] and
 * [software]; [onSoftwareFrame] hands the same frame to a host that wants to place it itself.
 *
 * Threading: [attach], [detach], [release] and the surface callbacks run on the main thread;
 * [requestRender] may be called from any thread, and everything GL happens on the GL thread.
 * A gesture mutates the scene (scene.orbit) and calls [requestRender]: the camera is read on the
 * GL thread, so no GL state is shared with the UI.
 */
class Gl3DViewportView(context: Context) : FrameLayout(context) {
    private val main = Handler(Looper.getMainLooper())
    private val paint = Paint(Paint.FILTER_BITMAP_FLAG)

    /**
     * The EGL target. Never set a background or foreground drawable on it: TextureView forbids
     * setBackground* on Android API 24+ and throws UnsupportedOperationException (AND-01).
     */
    private val texture = TextureView(context)

    /** The software fallback, a sibling View over [texture] (GONE while GLES draws). */
    private val fallback = SoftwareLayer(context)

    /** The GL thread accepts work and owns the surface (null between [detach] and the next [attach]). */
    @Volatile
    private var thread: GlThread? = null


    // Main thread only.
    private var attached: Scene3D? = null
    private var surface: SurfaceTexture? = null
    private var surfaceW = 0
    private var surfaceH = 0
    private var released = false
    @Volatile
    private var generation = 0
    private var readyDelivered = false

    /** True once the GPU was refused and frames come from the software rasteriser. */
    @Volatile
    var software = false
        private set

    /**
     * Called once per [attach] on the main thread after the first frame: true when the GPU drew
     * it, false when the viewport fell back to software. Set before [attach].
     */
    var onReady: ((Boolean) -> Unit)? = null

    /**
     * The viewer's own ground, linear RGBA, for a view that names no `/BG` (the core's white would be a
     * slab of paper in the dark viewer); null keeps the white. Set before [attach].
     */
    @Volatile
    var ground: FloatArray? = null

    /** Every software frame drawn (on the main thread), for a host that wants to place the image itself. */
    var onSoftwareFrame: ((Bitmap) -> Unit)? = null

    /**
     * A GL thread and what only it touches. [detach] waits for its teardown at most
     * [TEARDOWN_TIMEOUT_MS] (a stuck driver), so the next [attach]'s thread may start while this
     * one is still closing: each keeps its own [Gpu] and frame flag, and neither touches the other's.
     */
    private class GlThread {
        val handler = Handler(HandlerThread("gl-3d").apply { start() }.looper)
        val pending = AtomicBoolean(false)
        var gpu: Gpu? = null
    }

    init {
        // The Compose gesture overlay in Model3DViewer.kt owns every touch; no child consumes one.
        isClickable = false
        isFocusable = false
        texture.isClickable = false
        texture.isFocusable = false
        fallback.isClickable = false
        fallback.isFocusable = false
        addView(texture, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        addView(fallback, LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        fallback.visibility = GONE
        texture.surfaceTextureListener = object : TextureView.SurfaceTextureListener {
            override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
                surface = st
                surfaceW = width
                surfaceH = height
                st.setDefaultBufferSize(width, height)
                if (attached != null) ensureThread().let { t -> t.handler.post { setSurface(t, st, width, height) } }
            }

            override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {
                if (st !== surface) return
                surfaceW = width
                surfaceH = height
                thread?.let { t -> t.handler.post { setSurface(t, st, width, height) } }
            }

            override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
                if (st === surface) {
                    surface = null
                    surfaceW = 0
                    surfaceH = 0
                }
                // The EGLSurface goes first, on the GL thread; the SurfaceTexture is then released
                // from there (returning false keeps the window from freeing it first). A thread
                // that already quit has destroyed its EGLSurface in its teardown, so the window
                // may free it at once.
                val t = thread
                if (t != null && t.handler.post {
                        t.gpu?.dropSurface(st)
                        main.post { runCatching { st.release() } }
                    }
                ) {
                    return false
                }
                return true
            }

            override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
        }
    }

    // ---- What the host drives ----

    /**
     * Starts drawing [scene]. Main thread. Replaces a scene already attached (the old GPU buffers
     * are deleted; the caller still owns that scene). The scene must stay open until [detach].
     */
    fun attach(scene: Scene3D) {
        if (released) return
        attached = scene
        readyDelivered = false
        val g = ++generation
        val t = ensureThread()
        val st = surface
        val w = surfaceW
        val ht = surfaceH
        t.handler.post { startGpu(t, scene, st, w, ht, g) }
        // A scene that replaces one already showing draws at once; the first one waits for its
        // surface, which arrives through the listener.
        if (st != null) requestRender()
    }

    /**
     * Stops the GL thread and frees every GPU object. Main thread; the view may be attached again
     * (a page turn away and back). The scene is the caller's and is not closed here: [then] runs
     * once nothing draws it any more (on the GL thread after its teardown, or at once with none),
     * so it may close the scene there (a teardown past [TEARDOWN_TIMEOUT_MS] still draws from it).
     */
    fun detach(then: (() -> Unit)? = null) {
        attached = null
        generation++
        software = false
        fallback.frame = null
        fallback.visibility = GONE
        texture.visibility = VISIBLE
        fallback.invalidate()
        val t = thread ?: return then?.invoke() ?: Unit
        thread = null
        // Waited for, not posted: the EGLSurface must be gone before the window may release the
        // SurfaceTexture (a few milliseconds of GL deletion; 500 ms is a stuck driver's cap).
        val done = CountDownLatch(1)
        val posted = t.handler.post {
            // Its software frame goes with it (Gpu.close).
            t.gpu?.close()
            t.gpu = null
            then?.invoke()
            done.countDown()
            Looper.myLooper()?.quitSafely()
        }
        if (!posted) return then?.invoke() ?: Unit
        done.await(TEARDOWN_TIMEOUT_MS, TimeUnit.MILLISECONDS)
    }

    /** [detach] for good: a detached-from-window or disposed viewport. Idempotent; [then] as [detach]'s, always run. */
    fun release(then: (() -> Unit)? = null) {
        if (released) return then?.invoke() ?: Unit
        detach(then)
        released = true
        onReady = null
        onSoftwareFrame = null
    }

    /**
     * The window's onTrimMemory: out of sight or nearly out of memory, the GL context and every
     * GPU object go (a resume attaches again). Foreground lows keep the context: a page turn back
     * is instant.
     */
    fun trimMemory(level: Int) {
        when (level) {
            ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN,
            ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL,
            ComponentCallbacks2.TRIM_MEMORY_BACKGROUND,
            ComponentCallbacks2.TRIM_MEMORY_MODERATE,
            ComponentCallbacks2.TRIM_MEMORY_COMPLETE,
            -> detach()
        }
    }

    /** Draws one frame (coalesced): a gesture, a mode change, a node toggle. Any thread. */
    fun requestRender() {
        val t = thread ?: return
        if (!t.pending.compareAndSet(false, true)) return
        if (!t.handler.post { frame(t) }) t.pending.set(false)
    }

    override fun onDetachedFromWindow() {
        release()
        super.onDetachedFromWindow()
    }

    // ---- The GL thread ----

    private fun ensureThread(): GlThread {
        thread?.let { return it }
        val made = GlThread()
        thread = made
        return made
    }

    private fun frame(t: GlThread) {
        t.pending.set(false)
        t.gpu?.render()
    }

    private fun startGpu(t: GlThread, scene: Scene3D, st: SurfaceTexture?, width: Int, height: Int, generation: Int) {
        if (generation != this.generation) return
        t.gpu?.close()
        software = false
        main.post {
            if (!released && generation == this.generation) {
                fallback.frame = null
                fallback.visibility = GONE
                texture.visibility = VISIBLE
            }
        }
        val g = Gpu(scene, generation)
        t.gpu = g
        g.surfaceTexture = st
        g.width = width
        g.height = height
        // Geometry buffers are uploaded inside prepare() once an EGL context is current: calling
        // glGenBuffers/glBufferData before ensureContext() leaves buffer names 0 and SIGSEGVs in
        // glDrawElements.
    }

    private fun setSurface(t: GlThread, st: SurfaceTexture, width: Int, height: Int) {
        val g = t.gpu ?: return
        g.surfaceTexture = st
        g.width = width
        g.height = height
        g.render()
    }

    private fun deliverReady(gpuDrew: Boolean, generation: Int) {
        main.post {
            if (released || generation != this.generation || readyDelivered) return@post
            readyDelivered = true
            onReady?.invoke(gpuDrew)
        }
    }

    private fun showSoftware(bmp: Bitmap) {
        fallback.frame = bmp
        fallback.invalidate()
        if (fallback.visibility != VISIBLE) fallback.visibility = VISIBLE
        // INVISIBLE, not GONE: the TextureView keeps its SurfaceTexture, so a resize or rotation
        // still delivers onSurfaceTextureSizeChanged and teardown order is unchanged.
        texture.visibility = INVISIBLE
        onSoftwareFrame?.invoke(bmp)
    }

    /** Sibling layer shown in place of [texture] when the software fallback draws. */
    private inner class SoftwareLayer(context: Context) : View(context) {
        var frame: Bitmap? = null
        private val dst = Rect()

        override fun onDraw(canvas: Canvas) {
            val b = frame ?: return
            if (b.isRecycled) return
            dst.set(0, 0, width, height)
            canvas.drawBitmap(b, null, dst, paint)
        }
    }

    /**
     * One scene's device-bound state, confined to the GL thread: EGL objects, programs, buffers
     * and textures. [close] deletes all of it with the context current and destroys the context.
     */
    private inner class Gpu(val scene: Scene3D, private val generation: Int) {
        var surfaceTexture: SurfaceTexture? = null
        var width = 0
        var height = 0

        // The software fallback's frame, this generation's own (shown, then recycled once it's let go).
        private var softwareBitmap: Bitmap? = null

        private var display: EGLDisplay = EGL14.EGL_NO_DISPLAY
        private var config: EGLConfig? = null
        private var context: EGLContext = EGL14.EGL_NO_CONTEXT
        private var eglSurface: EGLSurface = EGL14.EGL_NO_SURFACE

        private var viewportW = -1
        private var viewportH = -1
        private var resizeW = -1
        private var resizeH = -1
        private var swapFailures = 0

        private var surfaceProgram = 0
        private var lineProgram = 0
        private val surfaceLocs = Locs()
        private val lineLocs = Locs()
        private var prepared = false

        private var vertices = 0
        private var triangles = 0
        private var edgeBuffer = 0
        private var creaseBuffer = 0
        private var lineBuffer = 0
        private var pointBuffer = 0
        private var boxVertices = 0
        private var boxEdges = 0
        private var boxFaces = 0
        private var sceneVao = 0
        private var boxVao = 0
        private var whiteTexture = 0
        private var maxTexture = 2048

        // The scene's draw batches, flattened once: [batchCount] entries.
        private var batchCount = 0
        private var batchNode = IntArray(0)
        private var batchMaterial = IntArray(0)
        private var batchFirst = IntArray(0)
        private var batchIndices = IntArray(0)
        private var batchSource = IntArray(0)
        private var models = FloatArray(0)
        private var batchDepth = FloatArray(0)
        private var batchOpacity = FloatArray(0)
        private var order = LongArray(0)

        private lateinit var edgeFirst: IntArray
        private lateinit var edgeIndices: IntArray
        private lateinit var creaseFirst: IntArray
        private lateinit var creaseIndices: IntArray
        private var nodeBox: Array<FloatArray?> = emptyArray()
        private var seen = IntArray(1)
        private var seenStamp = 0

        private var visibility = BooleanArray(0)
        private var visibilityRevision = -1L
        private var readySent = false

        private val camera = Camera3DFrame()
        private val draft = Draft()

        private var commandCount = 0
        private var commandCapacity = 0
        private var cmdPipeline = IntArray(0)
        private var cmdSource = IntArray(0)
        private var cmdFirst = IntArray(0)
        private var cmdCount = IntArray(0)
        private var cmdTexture = IntArray(0)
        private var drawData = FloatArray(0)

        private var textureIds = IntArray(0)
        private var currentTexture = -2

        // ---- setup ----

        fun upload() {
            val s = scene
            buildBatches(s)
            s.withBuffers { b ->
                // Contract: the arena buffers withBuffers lends are read only inside its block —
                // the block's synchronized scope is what keeps the arena alive.
                val split = splitEdges(s, b)
                vertices = uploadBuffer(GLES30.GL_ARRAY_BUFFER, b.vertices)
                triangles = uploadBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, b.indices)
                lineBuffer = uploadBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, b.lines)
                pointBuffer = uploadBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, b.points)
                edgeBuffer = if (split) uploadIndices(GLES30.GL_ELEMENT_ARRAY_BUFFER, edgeIndices) else uploadBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, b.edges)
                creaseBuffer = if (split) uploadIndices(GLES30.GL_ELEMENT_ARRAY_BUFFER, creaseIndices) else uploadBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, b.creases)
                boxModelFor(s, b)
            }
            uploadBox()
            textureIds = IntArray(s.textures.size)
        }

        private fun buildBatches(s: Scene3D) {
            val draws = s.draws
            batchCount = draws.size
            batchNode = IntArray(batchCount)
            batchMaterial = IntArray(batchCount)
            batchFirst = IntArray(batchCount)
            batchIndices = IntArray(batchCount)
            batchSource = IntArray(batchCount)
            for (i in 0 until batchCount) {
                val d = draws[i]
                batchNode[i] = d.node
                batchMaterial[i] = d.material
                batchFirst[i] = d.firstIndex
                batchIndices[i] = d.indexCount
                batchSource[i] = when {
                    d.triangles -> SRC_TRIANGLES
                    d.lines -> SRC_LINES
                    else -> SRC_POINTS
                }
            }
            models = FloatArray(batchCount * 16)
            batchDepth = FloatArray(batchCount)
            batchOpacity = FloatArray(batchCount)
            order = LongArray(batchCount)
            edgeFirst = IntArray(s.nodes.size)
            creaseFirst = IntArray(s.nodes.size)
            seen = IntArray(s.nodes.size)
        }

        /**
         * Splits the scene's welded edge and crease lists by node when more than one node has
         * geometry: an edge belongs to the node of its first vertex. One node (the common case)
         * keeps the core's lists as they are, so the upload is the arena itself, no copy.
         */
        private fun splitEdges(s: Scene3D, b: Buffers3D): Boolean {
            val nodes = s.nodes.size
            val vertexCount = b.vertices.capacity() / VERTEX_STRIDE
            var geometry = 0
            val counted = BooleanArray(nodes)
            for (i in 0 until batchCount) {
                if (batchSource[i] != SRC_TRIANGLES || batchIndices[i] == 0) continue
                val n = batchNode[i]
                if (n < 0 || n >= nodes || counted[n]) continue
                counted[n] = true
                geometry++
            }
            if (geometry <= 1) {
                val only = s.draws.firstOrNull { it.triangles && it.indexCount > 0 }?.node ?: -1
                val edgeCount = b.edges.capacity() / 4
                val creaseCount = b.creases.capacity() / 4
                // The one drawable node draws the core's whole welded list, uploaded as it is.
                for (i in 0 until nodes) {
                    edgeFirst[i] = 0
                    creaseFirst[i] = 0
                }
                edgeCounts = IntArray(nodes)
                creaseCounts = IntArray(nodes)
                if (only >= 0) {
                    edgeCounts[only] = edgeCount
                    creaseCounts[only] = creaseCount
                }
                return false
            }

            val vertexNode = IntArray(vertexCount) { -1 }
            for (i in 0 until batchCount) {
                if (batchSource[i] != SRC_TRIANGLES || batchIndices[i] == 0) continue
                val n = batchNode[i]
                if (n < 0 || n >= nodes) continue
                val start = batchFirst[i]
                val end = start + batchIndices[i]
                for (j in start until end) {
                    val v = b.indices.getInt(j * 4)
                    if (v in 0 until vertexCount && vertexNode[v] < 0) vertexNode[v] = n
                }
            }

            fun partition(source: ByteBuffer, first: IntArray, counts: IntArray): IntArray {
                val pairs = source.capacity() / 4
                counts.fill(0)
                for (e in 0 until pairs / 2) {
                    val a = source.getInt(e * 8)
                    val n = if (a in 0 until vertexCount) vertexNode[a] else -1
                    if (n >= 0) counts[n] += 2
                }
                var at = 0
                for (n in 0 until nodes) {
                    first[n] = at
                    at += counts[n]
                }
                val out = IntArray(at)
                val cursor = first.copyOf()
                for (e in 0 until pairs / 2) {
                    val a = source.getInt(e * 8)
                    val bb = source.getInt(e * 8 + 4)
                    val n = if (a in 0 until vertexCount) vertexNode[a] else -1
                    if (n >= 0) {
                        out[cursor[n]++] = a
                        out[cursor[n]++] = bb
                    }
                }
                return out
            }
            edgeCounts = IntArray(nodes)
            creaseCounts = IntArray(nodes)
            edgeIndices = partition(b.edges, edgeFirst, edgeCounts)
            creaseIndices = partition(b.creases, creaseFirst, creaseCounts)
            return true
        }

        private var edgeCounts = IntArray(0)
        private var creaseCounts = IntArray(0)

        /** Each node's object-space AABB as the unit cube's transform: translation(low) * scale(high - low). */
        private fun boxModelFor(s: Scene3D, b: Buffers3D) {
            nodeBox = arrayOfNulls(s.nodes.size)
            val vertexCount = b.vertices.capacity() / VERTEX_STRIDE
            val box = FloatArray(s.nodes.size * 6)
            val any = BooleanArray(s.nodes.size)
            for (i in 0 until batchCount) {
                if (batchSource[i] != SRC_TRIANGLES || batchIndices[i] == 0) continue
                val n = batchNode[i]
                if (n < 0 || n >= nodeBox.size) continue
                var loX = Float.MAX_VALUE
                var loY = Float.MAX_VALUE
                var loZ = Float.MAX_VALUE
                var hiX = -Float.MAX_VALUE
                var hiY = -Float.MAX_VALUE
                var hiZ = -Float.MAX_VALUE
                val start = batchFirst[i]
                val end = start + batchIndices[i]
                for (j in start until end) {
                    val v = b.indices.getInt(j * 4)
                    if (v < 0 || v >= vertexCount) continue
                    val at = v * VERTEX_STRIDE
                    val x = b.vertices.getFloat(at)
                    val y = b.vertices.getFloat(at + 4)
                    val z = b.vertices.getFloat(at + 8)
                    loX = min(loX, x); loY = min(loY, y); loZ = min(loZ, z)
                    hiX = max(hiX, x); hiY = max(hiY, y); hiZ = max(hiZ, z)
                }
                if (loX > hiX) continue
                val at = n * 6
                box[at] = if (any[n]) min(box[at], loX) else loX
                box[at + 1] = if (any[n]) min(box[at + 1], loY) else loY
                box[at + 2] = if (any[n]) min(box[at + 2], loZ) else loZ
                box[at + 3] = if (any[n]) max(box[at + 3], hiX) else hiX
                box[at + 4] = if (any[n]) max(box[at + 4], hiY) else hiY
                box[at + 5] = if (any[n]) max(box[at + 5], hiZ) else hiZ
                any[n] = true
            }
            for (n in 0 until s.nodes.size) {
                if (!any[n]) continue
                val loX = box[n * 6]
                val loY = box[n * 6 + 1]
                val loZ = box[n * 6 + 2]
                nodeBox[n] = floatArrayOf(
                    box[n * 6 + 3] - loX, 0f, 0f, 0f,
                    0f, box[n * 6 + 4] - loY, 0f, 0f,
                    0f, 0f, box[n * 6 + 5] - loZ, 0f,
                    loX, loY, loZ, 1f,
                )
            }
        }

        private fun uploadBox() {
            val data = ByteBuffer.allocateDirect(8 * VERTEX_STRIDE).order(ByteOrder.nativeOrder())
            for (z in 0..1) for (y in 0..1) for (x in 0..1) {
                data.putFloat(x.toFloat()).putFloat(y.toFloat()).putFloat(z.toFloat())
                data.putFloat(0f).putFloat(0f).putFloat(1f)
                data.putFloat(0f).putFloat(0f)
                data.put(255.toByte()).put(255.toByte()).put(255.toByte()).put(255.toByte())
            }
            data.position(0)
            boxVertices = uploadBuffer(GLES30.GL_ARRAY_BUFFER, data)
            boxEdges = uploadIndices(GLES30.GL_ELEMENT_ARRAY_BUFFER, BOX_EDGE_INDICES)
            boxFaces = uploadIndices(GLES30.GL_ELEMENT_ARRAY_BUFFER, BOX_FACE_INDICES)
        }

        private fun uploadBuffer(target: Int, data: Buffer): Int {
            val ids = IntArray(1)
            GLES30.glGenBuffers(1, ids, 0)
            check(ids[0] != 0) { "glGenBuffers returned 0 (no current GL context)" }
            GLES30.glBindBuffer(target, ids[0])
            data.position(0)
            GLES30.glBufferData(target, data.remaining(), data, GLES30.GL_STATIC_DRAW)
            return ids[0]
        }

        private fun uploadIndices(target: Int, data: IntArray): Int {
            val buf = ByteBuffer.allocateDirect(data.size * 4).order(ByteOrder.nativeOrder())
            buf.asIntBuffer().put(data)
            return uploadBuffer(target, buf)
        }

        // ---- EGL ----

        private fun ensureContext(): Boolean {
            if (context != EGL14.EGL_NO_CONTEXT) return true
            display = EGL14.eglGetDisplay(EGL14.EGL_DEFAULT_DISPLAY)
            if (display == EGL14.EGL_NO_DISPLAY) return false
            val version = IntArray(2)
            if (!EGL14.eglInitialize(display, version, 0, version, 1)) return false
            // Default framebuffer FBO 0 cannot take glFramebufferRenderbuffer attachments in GLES
            // 3.0, so request depth directly from the EGL config (24-bit, falling back to 16-bit).
            val configs = arrayOfNulls<EGLConfig>(1)
            val count = IntArray(1)
            var chosen: EGLConfig? = null
            for (depthBits in intArrayOf(24, 16)) {
                val attrs = intArrayOf(
                    EGL14.EGL_RENDERABLE_TYPE, EGLExt.EGL_OPENGL_ES3_BIT_KHR,
                    EGL14.EGL_SURFACE_TYPE, EGL14.EGL_WINDOW_BIT,
                    EGL14.EGL_RED_SIZE, 8,
                    EGL14.EGL_GREEN_SIZE, 8,
                    EGL14.EGL_BLUE_SIZE, 8,
                    EGL14.EGL_ALPHA_SIZE, 8,
                    EGL14.EGL_DEPTH_SIZE, depthBits,
                    EGL14.EGL_NONE,
                )
                if (EGL14.eglChooseConfig(display, attrs, 0, configs, 0, 1, count, 0) && count[0] > 0) {
                    chosen = configs[0]
                    break
                }
            }
            config = chosen ?: return false
            val contextAttrs = intArrayOf(EGL14.EGL_CONTEXT_CLIENT_VERSION, 3, EGL14.EGL_NONE)
            context = EGL14.eglCreateContext(display, config, EGL14.EGL_NO_CONTEXT, contextAttrs, 0)
            return context != EGL14.EGL_NO_CONTEXT
        }

        private fun ensureSurface(st: SurfaceTexture): Boolean {
            if (eglSurface != EGL14.EGL_NO_SURFACE && surfaceTexture === st) {
                return EGL14.eglMakeCurrent(display, eglSurface, eglSurface, context)
            }
            releaseSurface()
            config ?: return false
            eglSurface = EGL14.eglCreateWindowSurface(display, config, st, intArrayOf(EGL14.EGL_NONE), 0)
            if (eglSurface == EGL14.EGL_NO_SURFACE) return false
            surfaceTexture = st
            if (!EGL14.eglMakeCurrent(display, eglSurface, eglSurface, context)) return false
            EGL14.eglSwapInterval(display, 1)
            viewportW = -1
            viewportH = -1
            return true
        }

        private fun releaseSurface() {
            if (eglSurface != EGL14.EGL_NO_SURFACE) {
                EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
                EGL14.eglDestroySurface(display, eglSurface)
                eglSurface = EGL14.EGL_NO_SURFACE
            }
            if (surfaceTexture != null) surfaceTexture = null
        }

        private fun releaseEgl() {
            if (context == EGL14.EGL_NO_CONTEXT) {
                if (display != EGL14.EGL_NO_DISPLAY) {
                    EGL14.eglTerminate(display)
                    display = EGL14.EGL_NO_DISPLAY
                }
                return
            }
            // Deletion needs the context current, with or without a drawable.
            EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, context)
            deleteGl()
            EGL14.eglMakeCurrent(display, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_SURFACE, EGL14.EGL_NO_CONTEXT)
            EGL14.eglDestroyContext(display, context)
            context = EGL14.EGL_NO_CONTEXT
            if (eglSurface != EGL14.EGL_NO_SURFACE) {
                EGL14.eglDestroySurface(display, eglSurface)
                eglSurface = EGL14.EGL_NO_SURFACE
            }
            if (display != EGL14.EGL_NO_DISPLAY) {
                EGL14.eglTerminate(display)
                display = EGL14.EGL_NO_DISPLAY
            }
            viewportW = -1
            viewportH = -1
            prepared = false
        }

        private fun deleteGl() {
            val buffers = intArrayOf(vertices, triangles, edgeBuffer, creaseBuffer, lineBuffer, pointBuffer, boxVertices, boxEdges, boxFaces)
            GLES30.glDeleteBuffers(buffers.count { it != 0 }, buffers.filter { it != 0 }.toIntArray(), 0)
            if (whiteTexture != 0) GLES30.glDeleteTextures(1, intArrayOf(whiteTexture), 0)
            if (textureIds.any { it > 0 }) {
                val ids = textureIds.filter { it > 0 }.toIntArray()
                GLES30.glDeleteTextures(ids.size, ids, 0)
            }
            textureIds = IntArray(0)
            if (surfaceProgram != 0) GLES30.glDeleteProgram(surfaceProgram)
            if (lineProgram != 0) GLES30.glDeleteProgram(lineProgram)
            if (sceneVao != 0) GLES30.glDeleteVertexArrays(1, intArrayOf(sceneVao), 0)
            if (boxVao != 0) GLES30.glDeleteVertexArrays(1, intArrayOf(boxVao), 0)
            vertices = 0; triangles = 0; edgeBuffer = 0; creaseBuffer = 0; lineBuffer = 0; pointBuffer = 0
            boxVertices = 0; boxEdges = 0; boxFaces = 0; whiteTexture = 0
            surfaceProgram = 0; lineProgram = 0; sceneVao = 0; boxVao = 0
        }

        // ---- programs and buffers ----

        private fun prepare(): Boolean {
            try {
                upload()
            } catch (t: Throwable) {
                Log.i(TAG, "3D scene upload failed: " + t.message)
                return false
            }
            surfaceProgram = link(VERTEX_SHADER, SURFACE_SHADER)
            lineProgram = link(VERTEX_SHADER, LINE_SHADER)
            if (surfaceProgram == 0 || lineProgram == 0) return false
            locate(surfaceProgram, surfaceLocs)
            locate(lineProgram, lineLocs)

            sceneVao = makeVao(vertices)
            boxVao = makeVao(boxVertices)

            val id = IntArray(1)
            GLES30.glGenTextures(1, id, 0)
            whiteTexture = id[0]
            GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, whiteTexture)
            val white = ByteBuffer.allocateDirect(4).put(byteArrayOf(255.toByte(), 255.toByte(), 255.toByte(), 255.toByte()))
            white.position(0)
            GLES30.glTexImage2D(GLES30.GL_TEXTURE_2D, 0, GLES30.GL_SRGB8_ALPHA8, 1, 1, 0, GLES30.GL_RGBA, GLES30.GL_UNSIGNED_BYTE, white)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_MIN_FILTER, GLES30.GL_NEAREST)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_MAG_FILTER, GLES30.GL_NEAREST)

            val max = IntArray(1)
            GLES30.glGetIntegerv(GLES30.GL_MAX_TEXTURE_SIZE, max, 0)
            maxTexture = if (max[0] > 0) min(max[0], 4096) else 2048
            prepared = true
            return true
        }

        private fun makeVao(vertexBuffer: Int): Int {
            val vao = IntArray(1)
            GLES30.glGenVertexArrays(1, vao, 0)
            GLES30.glBindVertexArray(vao[0])
            GLES30.glBindBuffer(GLES30.GL_ARRAY_BUFFER, vertexBuffer)
            GLES30.glEnableVertexAttribArray(0)
            GLES30.glVertexAttribPointer(0, 3, GLES30.GL_FLOAT, false, VERTEX_STRIDE, 0)
            GLES30.glEnableVertexAttribArray(1)
            GLES30.glVertexAttribPointer(1, 3, GLES30.GL_FLOAT, false, VERTEX_STRIDE, 12)
            GLES30.glEnableVertexAttribArray(2)
            GLES30.glVertexAttribPointer(2, 2, GLES30.GL_FLOAT, false, VERTEX_STRIDE, 24)
            GLES30.glEnableVertexAttribArray(3)
            GLES30.glVertexAttribPointer(3, 4, GLES30.GL_UNSIGNED_BYTE, true, VERTEX_STRIDE, 32)
            GLES30.glBindVertexArray(0)
            return vao[0]
        }

        private fun compile(type: Int, source: String): Int {
            val shader = GLES30.glCreateShader(type)
            GLES30.glShaderSource(shader, source)
            GLES30.glCompileShader(shader)
            val status = IntArray(1)
            GLES30.glGetShaderiv(shader, GLES30.GL_COMPILE_STATUS, status, 0)
            if (status[0] == 0) {
                Log.i(TAG, "3D shader failed: " + GLES30.glGetShaderInfoLog(shader))
                GLES30.glDeleteShader(shader)
                return 0
            }
            return shader
        }

        private fun link(vertexSource: String, fragmentSource: String): Int {
            val vertex = compile(GLES30.GL_VERTEX_SHADER, vertexSource)
            if (vertex == 0) return 0
            val fragment = compile(GLES30.GL_FRAGMENT_SHADER, fragmentSource)
            if (fragment == 0) {
                GLES30.glDeleteShader(vertex)
                return 0
            }
            val program = GLES30.glCreateProgram()
            GLES30.glAttachShader(program, vertex)
            GLES30.glAttachShader(program, fragment)
            GLES30.glLinkProgram(program)
            GLES30.glDeleteShader(vertex)
            GLES30.glDeleteShader(fragment)
            val status = IntArray(1)
            GLES30.glGetProgramiv(program, GLES30.GL_LINK_STATUS, status, 0)
            if (status[0] == 0) {
                Log.i(TAG, "3D program failed: " + GLES30.glGetProgramInfoLog(program))
                GLES30.glDeleteProgram(program)
                return 0
            }
            return program
        }

        private fun locate(program: Int, locs: Locs) {
            locs.view = GLES30.glGetUniformLocation(program, "uView")
            locs.projection = GLES30.glGetUniformLocation(program, "uProjection")
            locs.model = GLES30.glGetUniformLocation(program, "uModel")
            locs.eye = GLES30.glGetUniformLocation(program, "uEye")
            locs.mode = GLES30.glGetUniformLocation(program, "uMode")
            locs.diffuse = GLES30.glGetUniformLocation(program, "uDiffuse")
            locs.specular = GLES30.glGetUniformLocation(program, "uSpecular")
            locs.emissive = GLES30.glGetUniformLocation(program, "uEmissive")
            locs.aux = GLES30.glGetUniformLocation(program, "uAux")
            locs.ambient = GLES30.glGetUniformLocation(program, "uAmbient")
            locs.params = GLES30.glGetUniformLocation(program, "uParams")
            locs.planes = GLES30.glGetUniformLocation(program, "uPlanes")
            locs.lightDir = GLES30.glGetUniformLocation(program, "uLightDir")
            locs.lightColor = GLES30.glGetUniformLocation(program, "uLightColor")
            locs.texture = GLES30.glGetUniformLocation(program, "uTexture")
        }

        // ---- the frame ----

        fun render() {
            if (software) {
                softwareFrame()
                return
            }
            val st = surfaceTexture ?: return
            if (width <= 0 || height <= 0) return
            if (!ensureContext()) {
                fail("no OpenGL ES 3.0 context")
                return
            }
            if (!ensureSurface(st)) {
                fail("no EGL surface")
                return
            }
            if (!prepared && !prepare()) {
                fail("shaders")
                return
            }
            ensureViewport()
            val s = scene
            if (resizeW != width || resizeH != height) {
                s.resize(width, height)
                resizeW = width
                resizeH = height
            }
            if (s.stateRevision != visibilityRevision) {
                visibility = s.nodeVisibility()
                visibilityRevision = s.stateRevision
            }
            if (!s.camera(camera)) return
            buildCommands()
            drawFrame()
            if (!EGL14.eglSwapBuffers(display, eglSurface)) {
                if (++swapFailures >= 2) fail("swap chain")
            } else {
                swapFailures = 0
                if (!readySent) {
                    readySent = true
                    deliverReady(true, generation)
                }
            }
        }

        /** Updates GL viewport on surface creation or resize. */
        private fun ensureViewport() {
            if (viewportW == width && viewportH == height) return
            GLES30.glBindFramebuffer(GLES30.GL_FRAMEBUFFER, 0)
            GLES30.glViewport(0, 0, width, height)
            viewportW = width
            viewportH = height
        }

        private fun buildCommands() {
            commandCount = 0
            if (batchCount == 0) return
            val mode = camera.renderMode
            val unlit = camera.lighting == reader.ffi.Native.MODEL_3D_LIGHT_NONE || mode == MODE_ILLUSTRATION
            val transparent = isTransparent(mode)
            val eye = camera.eye
            val fx = camera.view[8]
            val fy = camera.view[9]
            val fz = camera.view[10]

            var live = 0
            for (i in 0 until batchCount) {
                if (batchIndices[i] == 0) continue
                val n = batchNode[i]
                if (n < 0 || n >= visibility.size || !visibility[n]) continue
                val node = nodesAt(n)
                val material = if (batchMaterial[i] >= 0) materialAt(batchMaterial[i]) else null
                // Authored node opacity: the C interface carries no effective opacity for a /NA
                // override (visibility does come back resolved, through nodeVisibility).
                val opacity = node.opacity * (material?.opacity ?: 1f)
                if (opacity <= 0f) continue
                val w = node.world
                val at = i * 16
                for (j in 0 until 16) models[at + j] = w[j]
                val dx = w[12] - eye[0]
                val dy = w[13] - eye[1]
                val dz = w[14] - eye[2]
                batchDepth[i] = dx * fx + dy * fy + dz * fz
                batchOpacity[i] = opacity
                val d = batchDepth[i].coerceIn(-1e9f, 1e9f)
                order[live++] = ((((d + 1e9f) / 2e9f) * 4294967295.0f).toLong() shl 24) or i.toLong()
            }
            if (live == 0) return
            // Opaque front to back (early Z), transparent far to near, exactly the depth order the
            // desktop renderer blends in (it groups by material first, a state-saving that changes
            // nothing visible). One long per batch, depth in the high bits and its index low, so
            // sorting a frame allocates nothing.
            java.util.Arrays.sort(order, 0, live)

            if (mode == MODE_HIDDEN_WIREFRAME) {
                forEach(live, transparent) { i ->
                    if (batchSource[i] != SRC_TRIANGLES) return@forEach
                    draft.defaults()
                    models.copyInto(draft.model, 0, i * 16, i * 16 + 16)
                    addCommand(PIPELINE_DEPTH_ONLY, SRC_TRIANGLES, batchFirst[i], batchIndices[i], -1)
                }
            }

            if (faces(mode) && !boxes(mode)) {
                val pipeline = if (transparent) PIPELINE_TRANSPARENT else PIPELINE_OPAQUE
                forEach(live, transparent) { i ->
                    if (batchSource[i] != SRC_TRIANGLES) return@forEach
                    val material = if (batchMaterial[i] >= 0) materialAt(batchMaterial[i]) else null
                    draft.defaults()
                    models.copyInto(draft.model, 0, i * 16, i * 16 + 16)
                    draft.diffuse[0] = material?.diffuse?.get(0) ?: DEFAULT_DIFFUSE
                    draft.diffuse[1] = material?.diffuse?.get(1) ?: DEFAULT_DIFFUSE
                    draft.diffuse[2] = material?.diffuse?.get(2) ?: DEFAULT_DIFFUSE
                    draft.diffuse[3] = batchOpacity[i]
                    draft.specular[0] = material?.specular?.get(0) ?: 0f
                    draft.specular[1] = material?.specular?.get(1) ?: 0f
                    draft.specular[2] = material?.specular?.get(2) ?: 0f
                    draft.specular[3] = max(material?.shininess ?: 0f, 1f)
                    draft.emissive[0] = material?.emissive?.get(0) ?: 0f
                    draft.emissive[1] = material?.emissive?.get(1) ?: 0f
                    draft.emissive[2] = material?.emissive?.get(2) ?: 0f
                    draft.emissive[3] = if (mode == MODE_SHADED_ILLUSTRATION) ILLUSTRATION_LIFT else 0f
                    draft.mode[0] = if (!unlit && material?.unlit != true) 1f else 0f
                    addCommand(pipeline, SRC_TRIANGLES, batchFirst[i], batchIndices[i], material?.texture ?: -1)
                }
            }

            if (boxes(mode)) {
                if (faces(mode)) boxPass(live, transparent, faces = true)
                if (edges(mode)) boxPass(live, transparent, faces = false)
            }

            if (!boxes(mode)) {
                forEach(live, transparent) { i ->
                    if (batchSource[i] != SRC_LINES) return@forEach
                    draft.defaults()
                    models.copyInto(draft.model, 0, i * 16, i * 16 + 16)
                    draft.mode[0] = 0f
                    addCommand(PIPELINE_LINES, SRC_LINES, batchFirst[i], batchIndices[i], -1)
                }
            }

            if (edges(mode) && !boxes(mode)) {
                val crease = mode == MODE_ILLUSTRATION || mode == MODE_SOLID_OUTLINE || mode == MODE_SHADED_ILLUSTRATION
                val shaded = mode == MODE_SHADED_WIREFRAME
                val bias = if (mode == MODE_SOLID_WIREFRAME || mode == MODE_HIDDEN_WIREFRAME || mode == MODE_ILLUSTRATION || mode == MODE_SOLID_OUTLINE || mode == MODE_SHADED_ILLUSTRATION) OUTLINE_BIAS else 0f
                seenStamp++
                forEach(live, transparent) { i ->
                    if (batchSource[i] != SRC_TRIANGLES) return@forEach
                    val n = batchNode[i]
                    if (n < 0 || n >= seen.size || seen[n] == seenStamp) return@forEach
                    seen[n] = seenStamp
                    val first = if (crease) creaseFirst[n] else edgeFirst[n]
                    val count = if (crease) creaseCounts[n] else edgeCounts[n]
                    if (count == 0) return@forEach
                    draft.defaults()
                    models.copyInto(draft.model, 0, i * 16, i * 16 + 16)
                    draft.mode[0] = if (shaded) 1f else 0f
                    draft.mode[1] = draft.mode[0]
                    draft.mode[2] = bias
                    addCommand(PIPELINE_LINES, if (crease) SRC_CREASES else SRC_EDGES, first, count, -1)
                }
            }

            if (points(mode)) {
                val shaded = mode == MODE_SHADED_VERTICES
                forEach(live, transparent) { i ->
                    if (batchSource[i] != SRC_POINTS) return@forEach
                    val material = if (batchMaterial[i] >= 0) materialAt(batchMaterial[i]) else null
                    draft.defaults()
                    models.copyInto(draft.model, 0, i * 16, i * 16 + 16)
                    draft.diffuse[0] = material?.diffuse?.get(0) ?: 0.7f
                    draft.diffuse[1] = material?.diffuse?.get(1) ?: 0.7f
                    draft.diffuse[2] = material?.diffuse?.get(2) ?: 0.7f
                    draft.diffuse[3] = batchOpacity[i]
                    draft.mode[0] = if (shaded) 1f else 0f
                    draft.mode[1] = 1f
                    addCommand(PIPELINE_POINTS, SRC_POINTS, batchFirst[i], batchIndices[i], -1)
                }
            }
        }

        /** One bounding-box draw per node that has geometry, faces or edges. */
        private fun boxPass(live: Int, transparent: Boolean, faces: Boolean) {
            seenStamp++
            forEach(live, transparent) { i ->
                if (batchSource[i] != SRC_TRIANGLES) return@forEach
                val n = batchNode[i]
                if (n < 0 || n >= seen.size || n >= nodeBox.size || seen[n] == seenStamp) return@forEach
                seen[n] = seenStamp
                val box = nodeBox[n] ?: return@forEach
                draft.defaults()
                multiply(draft.model, models, i * 16, box)
                if (faces) {
                    draft.diffuse[0] = FACE_COLOR
                    draft.diffuse[1] = FACE_COLOR
                    draft.diffuse[2] = FACE_COLOR
                    draft.diffuse[3] = 1f
                    draft.mode[0] = 0f
                    addCommand(PIPELINE_TRANSPARENT, SRC_BOX_FACES, 0, BOX_FACE_INDICES.size, -1)
                } else {
                    draft.mode[0] = 0f
                    addCommand(PIPELINE_LINES, SRC_BOX_EDGES, 0, BOX_EDGE_INDICES.size, -1)
                }
            }
        }

        private inline fun forEach(live: Int, reverse: Boolean, block: (Int) -> Unit) {
            if (reverse) {
                for (k in live - 1 downTo 0) block((order[k] and 0xFFFFFF).toInt())
            } else {
                for (k in 0 until live) block((order[k] and 0xFFFFFF).toInt())
            }
        }

        private fun addCommand(pipeline: Int, source: Int, first: Int, count: Int, texture: Int) {
            if (count <= 0) return
            if (commandCount == commandCapacity) growCommands()
            val i = commandCount++
            cmdPipeline[i] = pipeline
            cmdSource[i] = source
            cmdFirst[i] = first
            cmdCount[i] = count
            cmdTexture[i] = texture
            val at = i * 32
            draft.model.copyInto(drawData, at)
            draft.diffuse.copyInto(drawData, at + 16)
            draft.specular.copyInto(drawData, at + 20)
            draft.emissive.copyInto(drawData, at + 24)
            draft.mode.copyInto(drawData, at + 28)
        }

        private fun growCommands() {
            val capacity = max(64, commandCapacity * 2)
            cmdPipeline = cmdPipeline.copyOf(capacity)
            cmdSource = cmdSource.copyOf(capacity)
            cmdFirst = cmdFirst.copyOf(capacity)
            cmdCount = cmdCount.copyOf(capacity)
            cmdTexture = cmdTexture.copyOf(capacity)
            drawData = drawData.copyOf(capacity * 32)
            commandCapacity = capacity
        }

        private fun drawFrame() {
            val bg = ground?.takeIf { camera.flags and Native.MODEL_3D_CAMERA_NO_BACKGROUND != 0 } ?: camera.background
            GLES30.glBindFramebuffer(GLES30.GL_FRAMEBUFFER, 0)
            GLES30.glClearColor(encode(bg[0]), encode(bg[1]), encode(bg[2]), bg[3].coerceIn(0f, 1f))
            GLES30.glClearDepthf(1f)
            GLES30.glClear(GLES30.GL_COLOR_BUFFER_BIT or GLES30.GL_DEPTH_BUFFER_BIT)
            GLES30.glEnable(GLES30.GL_DEPTH_TEST)
            GLES30.glDepthFunc(GLES30.GL_LEQUAL)
            GLES30.glDisable(GLES30.GL_CULL_FACE)
            GLES30.glDisable(GLES30.GL_SCISSOR_TEST)
            GLES30.glActiveTexture(GLES30.GL_TEXTURE0)

            var program = -1
            var pipeline = -1
            currentTexture = -2
            for (c in 0 until commandCount) {
                val p = cmdPipeline[c]
                if (p != pipeline) {
                    pipelineState(p)
                    pipeline = p
                }
                val wanted = if (p == PIPELINE_LINES || p == PIPELINE_POINTS) lineProgram else surfaceProgram
                val locs = if (wanted == surfaceProgram) surfaceLocs else lineLocs
                if (wanted != program) {
                    GLES30.glUseProgram(wanted)
                    program = wanted
                    frameUniforms(locs)
                    if (locs.texture >= 0) GLES30.glUniform1i(locs.texture, 0)
                }
                val texture = cmdTexture[c]
                if (texture != currentTexture) {
                    GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, textureId(texture))
                    currentTexture = texture
                }
                val at = c * 32
                GLES30.glUniformMatrix4fv(locs.model, 1, false, drawData, at)
                GLES30.glUniform4fv(locs.diffuse, 1, drawData, at + 16)
                if (locs.specular >= 0) GLES30.glUniform4fv(locs.specular, 1, drawData, at + 20)
                if (locs.emissive >= 0) GLES30.glUniform4fv(locs.emissive, 1, drawData, at + 24)
                GLES30.glUniform4fv(locs.mode, 1, drawData, at + 28)

                val source = cmdSource[c]
                val box = source == SRC_BOX_EDGES || source == SRC_BOX_FACES
                GLES30.glBindVertexArray(if (box) boxVao else sceneVao)
                GLES30.glBindBuffer(GLES30.GL_ELEMENT_ARRAY_BUFFER, indexBuffer(source))
                val primitive = when (source) {
                    SRC_TRIANGLES, SRC_BOX_FACES -> GLES30.GL_TRIANGLES
                    SRC_POINTS -> GLES30.GL_POINTS
                    else -> GLES30.GL_LINES
                }
                GLES30.glDrawElements(primitive, cmdCount[c], GLES30.GL_UNSIGNED_INT, cmdFirst[c] * 4)
            }
            GLES30.glBindVertexArray(0)
            GLES30.glColorMask(true, true, true, true)
            GLES30.glDepthMask(true)
            GLES30.glDisable(GLES30.GL_BLEND)
        }

        private fun frameUniforms(locs: Locs) {
            GLES30.glUniformMatrix4fv(locs.view, 1, false, camera.view, 0)
            GLES30.glUniformMatrix4fv(locs.projection, 1, false, camera.projection, 0)
            GLES30.glUniform3f(locs.eye, camera.eye[0], camera.eye[1], camera.eye[2])
            GLES30.glUniform4f(locs.ambient, camera.ambient[0], camera.ambient[1], camera.ambient[2], 1f)
            GLES30.glUniform4f(locs.params, camera.lightCount.toFloat(), camera.clipCount.toFloat(), 0f, 0f)
            GLES30.glUniform4fv(locs.planes, 2, camera.clipPlanes, 0)
            GLES30.glUniform4fv(locs.lightDir, 4, camera.lightDirections, 0)
            GLES30.glUniform4fv(locs.lightColor, 4, camera.lightColors, 0)
            if (locs.aux >= 0) GLES30.glUniform4f(locs.aux, 0f, 0f, 0f, 1f)
        }

        /**
         * The five states of the core's renderer: opaque (depth write), transparent (depth test,
         * no write, premultiplied), depth-only (no colour), and lines and points over the depth
         * buffer.
         */
        private fun pipelineState(pipeline: Int) {
            when (pipeline) {
                PIPELINE_OPAQUE -> {
                    GLES30.glEnable(GLES30.GL_DEPTH_TEST)
                    GLES30.glDepthMask(true)
                    GLES30.glDisable(GLES30.GL_BLEND)
                    GLES30.glColorMask(true, true, true, true)
                }
                PIPELINE_TRANSPARENT -> {
                    GLES30.glEnable(GLES30.GL_DEPTH_TEST)
                    GLES30.glDepthMask(false)
                    GLES30.glEnable(GLES30.GL_BLEND)
                    GLES30.glBlendFunc(GLES30.GL_ONE, GLES30.GL_ONE_MINUS_SRC_ALPHA)
                    GLES30.glColorMask(true, true, true, true)
                }
                PIPELINE_DEPTH_ONLY -> {
                    GLES30.glEnable(GLES30.GL_DEPTH_TEST)
                    GLES30.glDepthMask(true)
                    GLES30.glDisable(GLES30.GL_BLEND)
                    GLES30.glColorMask(false, false, false, false)
                }
                else -> {
                    GLES30.glEnable(GLES30.GL_DEPTH_TEST)
                    GLES30.glDepthMask(false)
                    GLES30.glEnable(GLES30.GL_BLEND)
                    GLES30.glBlendFunc(GLES30.GL_ONE, GLES30.GL_ONE_MINUS_SRC_ALPHA)
                    GLES30.glColorMask(true, true, true, true)
                }
            }
        }

        private fun indexBuffer(source: Int): Int = when (source) {
            SRC_TRIANGLES -> triangles
            SRC_LINES -> lineBuffer
            SRC_POINTS -> pointBuffer
            SRC_EDGES -> edgeBuffer
            SRC_CREASES -> creaseBuffer
            SRC_BOX_EDGES -> boxEdges
            else -> boxFaces
        }

        /** The material's diffuse texture's GL name, the white 1x1 for none, uploaded on first use. */
        private fun textureId(index: Int): Int {
            if (index < 0 || index >= textureIds.size) return whiteTexture
            var id = textureIds[index]
            if (id == 0) {
                id = uploadTexture(index)
                textureIds[index] = id
            }
            return if (id > 0) id else whiteTexture
        }

        private fun uploadTexture(index: Int): Int {
            if (index >= scene.textures.size || scene.textures[index].undecodable) return -1
            val declared = scene.textures[index]
            // A declared size past the driver's cap is never decoded: the material keeps its colour.
            if (declared.width > maxTexture || declared.height > maxTexture) return -1
            val decoded = scene.decodeTextureRGBA8(index) ?: return -1
            if (decoded.width <= 0 || decoded.height <= 0 || decoded.width > maxTexture || decoded.height > maxTexture) return -1
            val pixels = ByteBuffer.allocateDirect(decoded.rgba.size).put(decoded.rgba)
            pixels.position(0)
            val ids = IntArray(1)
            GLES30.glGenTextures(1, ids, 0)
            GLES30.glBindTexture(GLES30.GL_TEXTURE_2D, ids[0])
            // An sRGB texture: the core's renderer samples an SRGB view, and the shader decodes again
            // exactly as its WGSL and Metal twins do, so the three platforms shade the same.
            GLES30.glTexImage2D(GLES30.GL_TEXTURE_2D, 0, GLES30.GL_SRGB8_ALPHA8, decoded.width, decoded.height, 0, GLES30.GL_RGBA, GLES30.GL_UNSIGNED_BYTE, pixels)
            GLES30.glGenerateMipmap(GLES30.GL_TEXTURE_2D)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_MIN_FILTER, GLES30.GL_LINEAR_MIPMAP_LINEAR)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_MAG_FILTER, GLES30.GL_LINEAR)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_WRAP_S, GLES30.GL_CLAMP_TO_EDGE)
            GLES30.glTexParameteri(GLES30.GL_TEXTURE_2D, GLES30.GL_TEXTURE_WRAP_T, GLES30.GL_CLAMP_TO_EDGE)
            return ids[0]
        }

        // ---- the software fallback ----

        fun fail(reason: String) {
            if (software) return
            Log.i(TAG, "3D viewport falls back to software: " + reason)
            software = true
            releaseEgl()
            softwareFrame()
        }

        private fun softwareFrame() {
            val s = scene
            if (width <= 0 || height <= 0) return
            // A page-sized software frame costs 20-60 ms a gesture on a phone; a smaller one scaled
            // up stays responsive and is a fallback, not the product.
            val k = min(1f, SOFTWARE_SIDE / max(width, height).toFloat())
            val bw = max(1, (width * k).toInt())
            val bh = max(1, (height * k).toInt())
            var bmp = softwareBitmap
            if (bmp == null || bmp.width != bw || bmp.height != bh) {
                val old = bmp
                bmp = Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888)
                bmp.setHasAlpha(false)
                softwareBitmap = bmp
                if (old != null) main.post {
                    if (fallback.frame === old) fallback.frame = null
                    old.recycle()
                }
            }
            if (!s.renderSoftware(bmp, null)) return
            val frameBitmap = bmp
            main.post {
                if (!released && thread != null && this@Gl3DViewportView.generation == this@Gpu.generation) {
                    showSoftware(frameBitmap)
                }
            }
            if (!readySent) {
                readySent = true
                deliverReady(false, generation)
            }
        }

        fun dropSurface(st: SurfaceTexture) {
            if (surfaceTexture !== st) return
            releaseSurface()
        }

        fun close() {
            releaseEgl()
            val bmp = softwareBitmap
            softwareBitmap = null
            if (bmp != null) main.post {
                if (fallback.frame === bmp) fallback.frame = null
                bmp.recycle()
            }
        }

        private fun nodesAt(index: Int): Node3DInfo = scene.nodes[index]

        private fun materialAt(index: Int): reader.engine.Material3DInfo? = scene.materials.getOrNull(index)
    }

    private class Locs {
        var view = -1
        var projection = -1
        var model = -1
        var eye = -1
        var mode = -1
        var diffuse = -1
        var specular = -1
        var emissive = -1
        var aux = -1
        var ambient = -1
        var params = -1
        var planes = -1
        var lightDir = -1
        var lightColor = -1
        var texture = -1
    }

    /** One draw's uniforms while a frame is built, copied into the command storage. */
    private class Draft {
        val model = FloatArray(16)
        val diffuse = FloatArray(4)
        val specular = FloatArray(4)
        val emissive = FloatArray(4)
        val mode = FloatArray(4)

        fun defaults() {
            for (i in 0 until 16) model[i] = if (i % 5 == 0) 1f else 0f
            diffuse[0] = 1f; diffuse[1] = 1f; diffuse[2] = 1f; diffuse[3] = 1f
            specular[0] = 0f; specular[1] = 0f; specular[2] = 0f; specular[3] = 0f
            emissive[0] = 0f; emissive[1] = 0f; emissive[2] = 0f; emissive[3] = 0f
            mode[0] = 1f; mode[1] = 0f; mode[2] = 0f; mode[3] = 0f
        }
    }

    private companion object {
        const val TAG = "Gl3D"

        /** Bytes per vertex: position 3, normal 3, uv 2 floats and 4 colour bytes. */
        const val VERTEX_STRIDE = 36

        /** The software fallback renders at most this many pixels a side, then scales up. */
        const val SOFTWARE_SIDE = 1024f

        /** How long a teardown may keep the main thread before a stuck driver is given up on. */
        const val TEARDOWN_TIMEOUT_MS = 500L

        /** About one 24-bit depth step at a 1:1000 near/far ratio: keeps a wire off its face. */
        const val OUTLINE_BIAS = 1.0e-4f

        /** ShadedIllustration's whole point: the shaded colour lifted by this much. */
        const val ILLUSTRATION_LIFT = 0.35f

        const val DEFAULT_DIFFUSE = 0.7f
        const val FACE_COLOR = 0.75f

        // /RM modes, as the core's renderer names them.
        const val MODE_SOLID = reader.ffi.Native.MODEL_3D_MODE_SOLID
        const val MODE_SOLID_WIREFRAME = reader.ffi.Native.MODEL_3D_MODE_SOLID_WIREFRAME
        const val MODE_TRANSPARENT = reader.ffi.Native.MODEL_3D_MODE_TRANSPARENT
        const val MODE_TRANSPARENT_WIREFRAME = reader.ffi.Native.MODEL_3D_MODE_TRANSPARENT_WIREFRAME
        const val MODE_BOUNDING_BOX = reader.ffi.Native.MODEL_3D_MODE_BOUNDING_BOX
        const val MODE_TRANSPARENT_BOUNDING_BOX = reader.ffi.Native.MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX
        const val MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE = reader.ffi.Native.MODEL_3D_MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE
        const val MODE_WIREFRAME = reader.ffi.Native.MODEL_3D_MODE_WIREFRAME
        const val MODE_SHADED_WIREFRAME = reader.ffi.Native.MODEL_3D_MODE_SHADED_WIREFRAME
        const val MODE_HIDDEN_WIREFRAME = reader.ffi.Native.MODEL_3D_MODE_HIDDEN_WIREFRAME
        const val MODE_VERTICES = reader.ffi.Native.MODEL_3D_MODE_VERTICES
        const val MODE_SHADED_VERTICES = reader.ffi.Native.MODEL_3D_MODE_SHADED_VERTICES
        const val MODE_ILLUSTRATION = reader.ffi.Native.MODEL_3D_MODE_ILLUSTRATION
        const val MODE_SOLID_OUTLINE = reader.ffi.Native.MODEL_3D_MODE_SOLID_OUTLINE
        const val MODE_SHADED_ILLUSTRATION = reader.ffi.Native.MODEL_3D_MODE_SHADED_ILLUSTRATION

        const val PIPELINE_OPAQUE = 0
        const val PIPELINE_TRANSPARENT = 1
        const val PIPELINE_DEPTH_ONLY = 2
        const val PIPELINE_LINES = 3
        const val PIPELINE_POINTS = 4

        const val SRC_TRIANGLES = 0
        const val SRC_LINES = 1
        const val SRC_POINTS = 2
        const val SRC_EDGES = 3
        const val SRC_CREASES = 4
        const val SRC_BOX_EDGES = 5
        const val SRC_BOX_FACES = 6

        val BOX_EDGE_INDICES = intArrayOf(0, 1, 1, 3, 3, 2, 2, 0, 4, 5, 5, 7, 7, 6, 6, 4, 0, 4, 1, 5, 2, 6, 3, 7)
        val BOX_FACE_INDICES = intArrayOf(
            0, 1, 3, 0, 3, 2, 4, 6, 7, 4, 7, 5, 0, 4, 5, 0, 5, 1, 2, 3, 7, 2, 7, 6, 0, 2, 6, 0, 6, 4, 1, 5, 7, 1, 7, 3,
        )

        fun faces(mode: Int) = !(mode == MODE_BOUNDING_BOX || mode == MODE_WIREFRAME || mode == MODE_SHADED_WIREFRAME || mode == MODE_HIDDEN_WIREFRAME || mode == MODE_VERTICES || mode == MODE_SHADED_VERTICES)

        fun edges(mode: Int) = mode == MODE_SOLID_WIREFRAME || mode == MODE_TRANSPARENT_WIREFRAME || mode == MODE_BOUNDING_BOX || mode == MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE || mode == MODE_WIREFRAME || mode == MODE_SHADED_WIREFRAME || mode == MODE_HIDDEN_WIREFRAME || mode == MODE_ILLUSTRATION || mode == MODE_SOLID_OUTLINE || mode == MODE_SHADED_ILLUSTRATION

        fun points(mode: Int) = mode == MODE_VERTICES || mode == MODE_SHADED_VERTICES

        fun boxes(mode: Int) = mode == MODE_BOUNDING_BOX || mode == MODE_TRANSPARENT_BOUNDING_BOX || mode == MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE

        fun isTransparent(mode: Int) = mode == MODE_TRANSPARENT || mode == MODE_TRANSPARENT_WIREFRAME || mode == MODE_TRANSPARENT_BOUNDING_BOX || mode == MODE_TRANSPARENT_BOUNDING_BOX_OUTLINE

        fun multiply(out: FloatArray, a: FloatArray, at: Int, b: FloatArray) {
            for (c in 0 until 4) {
                val b0 = b[c * 4]
                val b1 = b[c * 4 + 1]
                val b2 = b[c * 4 + 2]
                val b3 = b[c * 4 + 3]
                for (r in 0 until 4) {
                    out[c * 4 + r] = a[at + r] * b0 + a[at + 4 + r] * b1 + a[at + 8 + r] * b2 + a[at + 12 + r] * b3
                }
            }
        }

        /** A linear 0..1 value as the sRGB value a display framebuffer stores. */
        fun encode(value: Float): Float {
            val v = value.coerceIn(0f, 1f)
            return if (v <= 0.0031308f) v * 12.92f else 1.055f * Math.pow(v.toDouble(), 1.0 / 2.4).toFloat() - 0.055f
        }
    }
}
