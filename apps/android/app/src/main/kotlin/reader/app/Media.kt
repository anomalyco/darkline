package reader.app

import android.app.Application
import android.content.BroadcastReceiver
import android.content.ComponentCallbacks2
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.media.MediaCodecList
import android.media.MediaDataSource
import android.media.MediaExtractor
import android.media.MediaFormat
import android.media.MediaMetadataRetriever
import android.media.MediaPlayer
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.util.Log
import android.view.Surface
import android.webkit.MimeTypeMap
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.Stable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.core.content.FileProvider
import androidx.core.net.toUri
import java.io.File
import java.net.IDN
import java.util.UUID
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlin.math.max
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import reader.engine.Document
import reader.engine.MediaStream
import reader.engine.PageMedia
import reader.ffi.Native

// A page's videos and sounds, played by the platform's own MediaPlayer onto the overlay's
// TextureView: no player library (Media3 would add 1-3 MB and Guava for streaming and DRM a clip
// inside a PDF never needs; the decoders are the device's MediaCodec either way). The bytes come
// straight from the core's stream through a MediaDataSource, so a clip is never copied to a file to
// play; the only file is Save media…'s, in cacheDir/media. Before a player is made, MediaExtractor
// and MediaCodecList say whether the device can decode the clip, so a format it can't is a sentence
// in the error pill instead of MediaPlayer's (what, extra) pair.

/**
 * A clip's bytes for MediaExtractor, MediaMetadataRetriever and MediaPlayer, read at the offsets
 * they ask straight from the core's [MediaStream] (a window into the PDF for an unfiltered clip):
 * no temporary file. The platform reads from its own threads; the stream serialises them. Each
 * reader gets its own [share] and closes it; the last close closes the stream.
 */
internal class PdfMediaDataSource private constructor(private val stream: MediaStream, private val users: AtomicInteger) : MediaDataSource() {
    constructor(stream: MediaStream) : this(stream, AtomicInteger(1))

    private val closed = AtomicBoolean(false)

    /** Another reader of the same bytes, closed on its own. */
    fun share(): PdfMediaDataSource {
        users.incrementAndGet()
        return PdfMediaDataSource(stream, users)
    }

    override fun getSize(): Long = stream.size

    override fun readAt(position: Long, buffer: ByteArray, offset: Int, size: Int): Int {
        if (size == 0) return 0
        if (position >= stream.size) return -1
        // The stream's 0 at the end, or its -1 (an error, or closed): the end for the platform.
        val n = stream.readAt(position, buffer, offset, size)
        return if (n <= 0) -1 else n
    }

    override fun close() {
        if (closed.compareAndSet(false, true) && users.decrementAndGet() == 0) stream.close()
    }
}

/** What the probe found: a video (else audio alone), whether the device decodes it, its size as stored, the container's rotation, its length. */
internal class Probe(val video: Boolean, val playable: Boolean, val width: Int, val height: Int, val rotation: Int, val durationMs: Int)

/**
 * Reads [src]'s tracks (MediaExtractor) and asks the device for a decoder for each
 * (MediaCodecList.findDecoderForFormat): a video plays when its picture can be decoded (a sound
 * track it can't decode only goes unheard), a sound when its audio can. Rotation and length fall
 * back to MediaMetadataRetriever where the track doesn't say them. Off the main thread.
 */
internal fun probe(src: PdfMediaDataSource): Probe {
    val codecs = MediaCodecList(MediaCodecList.REGULAR_CODECS)
    var video = false
    var videoOk = false
    var audio = false
    var audioOk = false
    var w = 0
    var h = 0
    var rotation = 0
    var duration = 0L
    val ex = MediaExtractor()
    val s = src.share()
    try {
        ex.setDataSource(s)
        for (i in 0 until ex.trackCount) {
            val f = ex.getTrackFormat(i)
            val mime = f.getString(MediaFormat.KEY_MIME) ?: continue
            val decodes = runCatching { codecs.findDecoderForFormat(f) != null }.getOrDefault(false)
            if (f.containsKey(MediaFormat.KEY_DURATION)) duration = max(duration, f.getLong(MediaFormat.KEY_DURATION) / 1000)
            if (mime.startsWith("video/") && !video) {
                video = true
                videoOk = decodes
                w = f.getInteger(MediaFormat.KEY_WIDTH, 0)
                h = f.getInteger(MediaFormat.KEY_HEIGHT, 0)
                rotation = f.getInteger(MediaFormat.KEY_ROTATION, 0)
            } else if (mime.startsWith("audio/") && !audio) {
                audio = true
                audioOk = decodes
            }
        }
    } catch (e: Exception) {
        // Not a container the platform reads.
        Log.i(TAG, "media probe: ${e.message}")
        return Probe(false, false, 0, 0, 0, 0)
    } finally {
        ex.release()
        s.close()
    }
    if (video && videoOk && (rotation == 0 || duration == 0L)) {
        val r = MediaMetadataRetriever()
        val m = src.share()
        try {
            r.setDataSource(m)
            if (rotation == 0) rotation = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_VIDEO_ROTATION)?.toIntOrNull() ?: 0
            if (duration == 0L) duration = r.extractMetadata(MediaMetadataRetriever.METADATA_KEY_DURATION)?.toLongOrNull() ?: 0L
        } catch (_: Exception) {
        } finally {
            runCatching { r.release() }
            m.close()
        }
    }
    return Probe(video, if (video) videoOk else audio && audioOk, w, h, ((rotation % 360) + 360) % 360, duration.coerceAtMost(Int.MAX_VALUE.toLong()).toInt())
}

/**
 * The page's clip playing, and what a tap on a clip that can't play says: one player at a time
 * (a phone has only a decoder or two), on the main thread (MediaPlayer isn't thread-safe), nothing
 * made until a tap: no decoder, focus request or thread at open. Its state is the controls' (the
 * docked transport bar for a video, the floating pill for a sound).
 *
 * The player leaves with the reader's window (onStop: the clip's place is kept, the stream and
 * player let go, made again on Play), pauses when it's covered (onPause) or loses audio focus, on a
 * headphone unplug (becoming noisy), and is let go when paused under memory pressure.
 */
@Stable
internal class Playback(private val app: Application, private val scope: CoroutineScope, private val doc: () -> Document?) {
    /** A clip open: its page and media, a video (else a sound), its size as seen (rotation applied) and as stored, its container's rotation. */
    @Immutable
    data class Clip(val page: Int, val media: PageMedia, val video: Boolean, val width: Int, val height: Int, val storedW: Int, val storedH: Int, val rotation: Int)

    /** Why a tap played nothing: the error pill's words ([detail] its second line), and the clip Save media… writes out (none: no fix). */
    @Immutable
    class Problem(val text: Int, val detail: Int?, val page: Int, val save: PageMedia?, val arg: String? = null)

    /** A clip the document links to on the web: asked about first, its host as punycode (no look-alike letters). */
    @Immutable
    class Remote(val uri: String, val host: String)

    var clip by mutableStateOf<Clip?>(null)
        private set
    var playing by mutableStateOf(false)
        private set
    var ended by mutableStateOf(false)
        private set
    var position by mutableIntStateOf(0)
        private set
    var duration by mutableIntStateOf(0)
        private set
    val muted: Boolean get() = globalMuted
    /** A player is made for the clip: its picture shows over the page (after onStop or memory pressure, the badge until Play). */
    var live by mutableStateOf(false)
        private set
    /** The video on the whole window (the screen's: the overlay retargeted, never moved). */
    var fullscreen by mutableStateOf(false)
    /** Degrees the overlay turns the picture: the container's rotation where the platform didn't apply it. */
    var turn by mutableIntStateOf(0)
        private set
    var problem by mutableStateOf<Problem?>(null)
    var remote by mutableStateOf<Remote?>(null)
    /** A clip written out for the share sheet (its URI and type): the screen hands it on, then clears it. */
    var saved by mutableStateOf<Pair<Uri, String>?>(null)

    private val main = Handler(Looper.getMainLooper())
    private var source: PdfMediaDataSource? = null
    private var player: MediaPlayer? = null
    private var playerSource: PdfMediaDataSource? = null
    private var ready = false
    private var wantPlay = false
    private var resumeAt = 0
    private var surface: Surface? = null
    // Bumped by every open and close: a stream that lands for a clip since closed is closed.
    private var opens = 0

    init {
        globalMuted = Prefs.prefs(app, Prefs.APP).getBoolean(Prefs.MEDIA_MUTED, false)
    }

    // ---- Taps ----

    var enabled by mutableStateOf(true)
        private set

    fun updateEnabled(on: Boolean) {
        enabled = on
        if (!on) {
            close()
            problem = null
            remote = null
        }
    }

    /** A clip's badge tapped: the clip open plays or pauses; another plays, or the pill or the question says why it can't here. */
    fun tap(page: Int, m: PageMedia) {
        if (!enabled) return
        val c = clip
        if (c != null && c.page == page && c.media.index == m.index) return toggle()
        // Another clip tapped: the one playing stops, whatever this one turns out to be.
        close()
        problem = null
        val web = m.uri.takeIf { m.external && (it.startsWith("https://", ignoreCase = true) || it.startsWith("http://", ignoreCase = true)) && linkAllowed(it) }
        val host = web?.toUri()?.host?.takeIf { it.isNotEmpty() }
        when {
            // Never fetched here: the browser opens it, once asked.
            web != null && host != null -> remote = Remote(web, runCatching { IDN.toASCII(host) }.getOrDefault(host))
            m.external || (!m.embedded && m.uri.isNotEmpty()) -> problem = Problem(R.string.media_external_file, null, page, null)
            flash(m) -> problem = Problem(R.string.media_flash, null, page, m.takeIf { it.embedded })
            !m.embedded || !m.playable -> problem = unsupported(page, m)
            else -> start(page, m)
        }
    }

    private fun flash(m: PageMedia): Boolean {
        val t = (m.mime + " " + m.ext).lowercase()
        return "flash" in t || "shockwave" in t || "flv" in t || m.ext.equals("swf", ignoreCase = true) || m.ext.equals("spl", ignoreCase = true)
    }

    private fun unsupported(page: Int, m: PageMedia) = Problem(R.string.media_unsupported, R.string.media_unsupported_detail, page, m.takeIf { it.embedded })

    /** Opens [m]'s stream and probes it off the main thread; plays it if the device decodes it. */
    private fun start(page: Int, m: PageMedia) {
        close()
        val d = doc() ?: return
        val token = ++opens
        scope.launch(Dispatchers.IO) {
            val stream = d.openMediaStream(page, m.index)
            val src = stream?.let(::PdfMediaDataSource)
            val probe = src?.let { runCatching { probe(it) }.getOrNull() }
            // Handed over by a post, not a cancellable switch: the stream is closed whatever happens.
            main.post {
                if (token != opens) {
                    src?.close()
                    return@post
                }
                if (src == null || probe == null || !probe.playable) {
                    src?.close()
                    problem = unsupported(page, m)
                    return@post
                }
                source = src
                val side = probe.rotation % 180 != 0
                clip = Clip(page, m, probe.video, if (side) probe.height else probe.width, if (side) probe.width else probe.height, probe.width, probe.height, probe.rotation)
                duration = probe.durationMs
                position = 0
                resumeAt = 0
                turn = 0
                wantPlay = true
                prepare()
            }
        }
    }

    // ---- The player ----

    private fun attributes(c: Clip): AudioAttributes = AudioAttributes.Builder()
        .setUsage(AudioAttributes.USAGE_MEDIA)
        .setContentType(if (c.video) AudioAttributes.CONTENT_TYPE_MOVIE else AudioAttributes.CONTENT_TYPE_MUSIC)
        .build()

    private fun prepare() {
        val c = clip ?: return
        val src = source ?: return reopen(c)
        val share = src.share()
        val p = MediaPlayer()
        player = p
        playerSource = share
        ready = false
        live = true
        p.setAudioAttributes(attributes(c))
        p.setOnPreparedListener { if (player === it) prepared(it) }
        p.setOnCompletionListener { if (player === it) completed() }
        p.setOnErrorListener { mp, what, extra ->
            if (player === mp) failed("error $what/$extra")
            true
        }
        p.setOnVideoSizeChangedListener { mp, w, h -> if (player === mp) sized(w, h) }
        try {
            p.setDataSource(share)
            if (c.video) surface?.let(p::setSurface)
            volume(p)
            p.prepareAsync()
        } catch (e: Exception) {
            failed(e.message.orEmpty())
        }
    }

    /** After onStop or memory pressure: the clip's stream again, off the main thread, then the player. */
    private fun reopen(c: Clip) {
        val d = doc() ?: return close()
        val token = ++opens
        scope.launch(Dispatchers.IO) {
            val stream = d.openMediaStream(c.page, c.media.index)
            main.post {
                if (token != opens || clip !== c) {
                    stream?.close()
                    return@post
                }
                if (stream == null) return@post failed("can't open the stream again")
                source = PdfMediaDataSource(stream)
                prepare()
            }
        }
    }

    private fun prepared(p: MediaPlayer) {
        ready = true
        if (p.duration > 0) duration = p.duration
        if (resumeAt > 0) p.seekTo(resumeAt.toLong(), MediaPlayer.SEEK_CLOSEST)
        if (wantPlay) play()
    }

    private fun completed() {
        playing = false
        ended = true
        wantPlay = false
        position = duration
        resumeAt = 0
        noisy(false)
        abandonFocus()
    }

    private fun failed(why: String) {
        Log.w(TAG, "media: $why")
        val c = clip ?: return
        close()
        problem = unsupported(c.page, c.media)
    }

    /**
     * The player's picture size: where it's the stored one though the container says to turn it,
     * the platform left the rotation to the view, which turns it ([turn]).
     */
    private fun sized(w: Int, h: Int) {
        val c = clip ?: return
        if (w <= 0 || h <= 0) return
        val unturned = c.rotation % 180 != 0 && c.storedW != c.storedH && w == c.storedW && h == c.storedH
        turn = if (unturned) c.rotation else 0
        val (sw, sh) = if (c.rotation % 180 != 0 && unturned) h to w else w to h
        if (sw != c.width || sh != c.height) clip = c.copy(width = sw, height = sh)
    }

    /** The overlay's surface as it comes and goes: the player draws into it (it lets go before it's released). */
    fun setSurface(s: Surface?) {
        surface = s
        val p = player ?: return
        if (clip?.video == true) runCatching { p.setSurface(s) }
    }

    fun play() {
        val c = clip ?: return
        wantPlay = true
        val p = player ?: return prepare()
        if (!ready) return
        if (!requestFocus(c)) {
            wantPlay = false
            return
        }
        p.start()
        ended = false
        playing = true
        focusPaused = false
        noisy(true)
    }

    /** Paused by the person (or Back, a headphone unplugged): it stays paused, focus given back. */
    fun pause() {
        wantPlay = false
        pauseNow()
        abandonFocus()
    }

    private fun pauseNow() {
        player?.takeIf { ready }?.let { p -> runCatching { if (p.isPlaying) p.pause() } }
        refresh()
        playing = false
        noisy(false)
    }

    fun toggle() = if (playing) pause() else play()

    /** Where it is, for the controls' time (asked a few times a second while it plays). */
    fun refresh() {
        val p = player ?: return
        if (ready) runCatching { position = p.currentPosition }
    }

    /** To [ms]: the sync frame before it while the scrub bar is dragged (cheap), the exact frame on release. */
    fun seek(ms: Int, dragging: Boolean) {
        if (ended && ms < duration) ended = false
        position = ms
        resumeAt = ms
        player?.takeIf { ready }?.seekTo(ms.toLong(), if (dragging) MediaPlayer.SEEK_PREVIOUS_SYNC else MediaPlayer.SEEK_CLOSEST)
    }

    fun toggleMute() {
        globalMuted = !globalMuted
        Prefs.prefs(app, Prefs.APP).edit { putBoolean(Prefs.MEDIA_MUTED, globalMuted) }
        player?.let(::volume)
    }

    private fun volume(p: MediaPlayer) {
        val v = if (muted) 0f else if (ducked) DUCKED else 1f
        runCatching { p.setVolume(v, v) }
    }

    /** The player goes, its place kept for the next Play (the stream is the caller's). */
    private fun releasePlayer() {
        val p = player ?: return
        if (ready) runCatching { position = p.currentPosition }
        resumeAt = position
        player = null
        ready = false
        playing = false
        live = false
        // In this order: off the surface, released, then its bytes.
        runCatching { p.setSurface(null) }
        p.release()
        playerSource?.close()
        playerSource = null
        noisy(false)
    }

    private fun matchingClip(old: PageMedia, items: List<PageMedia>): PageMedia? {
        val playable = items.filter { it.playable && it.kind == old.kind && it.size == old.size && it.ext == old.ext && it.title == old.title }
        return playable.firstOrNull { it.index == old.index } ?: playable.firstOrNull()
    }

    /** Same-page edit (form fill, annotation, script, timer): keep playing unless the active clip was removed/replaced. */
    fun onDocumentChanged(dirtyPages: Collection<Int>) {
        val c = clip ?: return
        if (c.page !in dirtyPages) return
        val matched = doc()?.media(c.page)?.let { matchingClip(c.media, it) }
        if (matched != null) {
            clip = c.copy(media = matched)
        } else {
            close()
        }
    }

    /** Pages added, removed, reordered, or resized: remap the active clip and stop only if removed. */
    fun onPagesMoved(map: IntArray) {
        val c = clip ?: return
        val newPage = map.indexOf(c.page)
        val matched = if (newPage >= 0) doc()?.media(newPage)?.let { matchingClip(c.media, it) } else null
        if (newPage >= 0 && matched != null) {
            clip = c.copy(page = newPage, media = matched)
        } else {
            close()
        }
    }

    /** The clip closes: the player, the stream and the controls go. */
    fun close() {
        opens++
        ended = false
        releasePlayer()
        source?.close()
        source = null
        clip = null
        playing = false
        wantPlay = false
        position = 0
        duration = 0
        resumeAt = 0
        turn = 0
        fullscreen = false
        abandonFocus()
    }

    // ---- Lifecycle ----

    /** The reader covered (a call, another app in front): paused, focus given back. */
    fun onPause() {
        if (clip != null) pause()
    }

    /** The reader out of sight: the player and stream let go, the clip and its place kept for Play. */
    fun onStop() {
        if (clip == null) return
        opens++
        releasePlayer()
        source?.close()
        source = null
        abandonFocus()
    }

    /** Memory short: a paused clip's player and stream go (a playing one stays). */
    fun trim(level: Int) {
        if (level < ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL || playing || clip == null) return
        opens++
        releasePlayer()
        source?.close()
        source = null
    }

    // ---- Audio focus and becoming noisy ----

    private val audio = app.getSystemService(AudioManager::class.java)
    private var focus: AudioFocusRequest? = null
    private var focusPaused = false
    private var ducked = false

    private val onFocus = AudioManager.OnAudioFocusChangeListener { change ->
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> {
                ducked = false
                player?.let(::volume)
                if (focusPaused) {
                    focusPaused = false
                    play()
                }
            }
            AudioManager.AUDIOFOCUS_LOSS -> pause()
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> if (playing) {
                pauseNow()
                focusPaused = true
            }
            // A sound ducks under a notification; a video pauses (its words would be lost under it).
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> if (clip?.video == true) {
                if (playing) {
                    pauseNow()
                    focusPaused = true
                }
            } else {
                ducked = true
                player?.let(::volume)
            }
        }
    }

    /** A video's or a long sound's focus is the whole of it; a short sound's (a legacy Sound, under 30 s) is lent, others ducking. */
    private fun requestFocus(c: Clip): Boolean {
        val short = !c.video && (c.media.kind == Native.MEDIA_SOUND || duration in 1..SHORT_MS)
        val req = focus ?: AudioFocusRequest.Builder(if (short) AudioManager.AUDIOFOCUS_GAIN_TRANSIENT_MAY_DUCK else AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(attributes(c))
            .setWillPauseWhenDucked(c.video)
            .setOnAudioFocusChangeListener(onFocus, main)
            .build()
            .also { focus = it }
        return audio.requestAudioFocus(req) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED
    }

    private fun abandonFocus() {
        focus?.let(audio::abandonAudioFocusRequest)
        focus = null
        focusPaused = false
        ducked = false
    }

    private val noisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) {
            if (intent.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) pause()
        }
    }
    private var noisyOn = false

    /** Headphones unplugged while it plays: paused, as every player does (registered only while playing). */
    private fun noisy(on: Boolean) {
        if (on == noisyOn) return
        noisyOn = on
        if (on) {
            ContextCompat.registerReceiver(app, noisyReceiver, IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY), ContextCompat.RECEIVER_NOT_EXPORTED)
        } else {
            runCatching { app.unregisterReceiver(noisyReceiver) }
        }
    }

    // ---- Save media… ----

    /** [m] written out whole (the core decodes it once, straight into the file) for the share sheet ([saved]). */
    fun save(page: Int, m: PageMedia) {
        val d = doc() ?: return
        val name = mediaFileName(m)
        scope.launch(Dispatchers.IO) {
            val file = runCatching { writeMedia(app, d, page, m, name) }.getOrNull()
            val uri = file?.let { runCatching { FileProvider.getUriForFile(app, app.packageName + SCANS_AUTHORITY, it) }.getOrNull() }
            main.post {
                if (uri == null) {
                    problem = Problem(R.string.save_failed, null, page, m, arg = name)
                    return@post
                }
                if (problem?.save === m) problem = null
                saved = uri to m.mime.ifEmpty { MimeTypeMap.getSingleton().getMimeTypeFromExtension(m.ext.lowercase()) ?: "application/octet-stream" }
            }
        }
    }

    private companion object {
        /** Global mute shared across every clip and document (not per sound). */
        var globalMuted by mutableStateOf(false)
        /** A sound ducked under a notification plays at this volume. */
        const val DUCKED = 0.2f

        /** A sound up to this long borrows focus (others duck) rather than taking it. */
        const val SHORT_MS = 30_000
    }
}

/** The cache's folder for clips written out for the share sheet (shared by the scans provider), emptied at each process start. */
internal const val MEDIA_DIR = "media"

/** A clip's file name: its title (or "media"), its extension, nothing a file system or a share target trips on. */
internal fun mediaFileName(m: PageMedia): String {
    val ext = m.ext.lowercase().filter { it.isLetterOrDigit() }.take(8)
    val base = m.title.ifEmpty { "media" }.map { if (it.isLetterOrDigit() || it == '.' || it == '-' || it == '_' || it == ' ') it else '_' }.joinToString("").trim().trim('.').take(80).ifEmpty { "media" }
    return if (ext.isEmpty() || base.endsWith(".$ext", ignoreCase = true)) base else "$base.$ext"
}

/**
 * Writes [m] into cacheDir/media/<uuid>-<name>.part through the core's descriptor write, then
 * renames it into place as <uuid>/<name> (a share target never sees half a file, and sees the
 * clip's own name). Off the main thread.
 */
internal fun writeMedia(app: Context, d: Document, page: Int, m: PageMedia, name: String): File? {
    val dir = File(app.cacheDir, MEDIA_DIR).apply { mkdirs() }
    val id = UUID.randomUUID().toString()
    val part = File(dir, "$id-$name.part")
    val done = File(File(dir, id).apply { mkdirs() }, name)
    val written = ParcelFileDescriptor.open(part, ParcelFileDescriptor.MODE_WRITE_ONLY or ParcelFileDescriptor.MODE_CREATE or ParcelFileDescriptor.MODE_TRUNCATE).use { d.writeMediaToFd(page, m.index, it.fd) }
    if (written < 0 || !part.renameTo(done)) {
        part.delete()
        return null
    }
    return done
}

/** The last process's written-out clips go (cacheDir/media only, never the cache's root), off the main thread. */
internal fun sweepMedia(app: Context) {
    Thread({ File(app.cacheDir, MEDIA_DIR).listFiles()?.forEach { it.deleteRecursively() } }, "media sweep").apply { priority = Thread.MIN_PRIORITY }.start()
}

private const val TAG = "reader"