package reader.app

import android.app.Application
import android.net.Uri
import android.os.LocaleList
import android.os.SystemClock
import android.util.Log
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asAndroidBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.core.content.FileProvider
import androidx.core.content.edit
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.engine.Detector
import reader.engine.Document
import reader.engine.Scan
import reader.ffi.Native

/**
 * A scan in progress: the core's scan over its draft (every photo on the disk before its page
 * shows), the pages' looks and sizes, and what the camera sees now. Three workers: the draft's
 * calls in the order they're made, the pages being made (a few hundred ms each), and their words
 * recognised (seconds each), so a page is taken while others are made and read.
 */
class ScanModel(app: Application) : AndroidViewModel(app) {
    private val drafts = ScanDrafts(app.filesDir)
    private val disk = Dispatchers.IO.limitedParallelism(1)
    private val make = Dispatchers.Default.limitedParallelism(1)
    private val read = Dispatchers.Default.limitedParallelism(1)
    private var scan: Scan? = null

    // The draft's pages by photo, in the core's order: changed on [disk] with each call that adds, retakes, moves or
    // deletes one (under its own lock). A page's words are recognised for an index and kept by the core at that index
    // when they're done, seconds later: a page that went through the index meanwhile is read again (words, below).
    private val order = mutableListOf<Long>()
    private val recognizing = mutableListOf<Watch>()

    /** A recognition under way for [photo] at [index]: whether another page came to the index since, and which. */
    private class Watch(val photo: Long, val index: Int) {
        var moved = false
        val through = HashSet<Long>()
    }

    /** [f] (a call that adds, retakes, moves or deletes a page, keeping [order] with it), noted by every [Watch]. */
    private fun <T> reorder(f: () -> T): T = synchronized(order) {
        val r = f()
        for (w in recognizing) {
            val now = order.getOrNull(w.index)
            if (now != w.photo) w.moved = true
            now?.let(w.through::add)
        }
        r
    }

    /** The draft's id once its first page is taken (or it was resumed). */
    var draftId: String? = null
        private set

    private val _target = MutableStateFlow<ScanTarget?>(null)
    /** Where the pages go: after a page of an open document, or (null) a new document in Scans. */
    val target: StateFlow<ScanTarget?> = _target

    private val _pages = MutableStateFlow<List<ScanPage>>(emptyList())
    val pages: StateFlow<List<ScanPage>> = _pages

    private val _thumbs = MutableStateFlow<Map<ScanPage, ImageBitmap>>(emptyMap())
    /** Each page's small look (the strip, the stack): straightened from its photo at once, then as the core makes it. */
    val thumbs: StateFlow<Map<ScanPage, ImageBitmap>> = _thumbs

    private val _large = MutableStateFlow<Pair<ScanPage, ImageBitmap>?>(null)
    /** The review's page as it will be, large: one page's at a time (the rest keep their small look). */
    val large: StateFlow<Pair<ScanPage, ImageBitmap>?> = _large

    /** The page the review shows (its large look is made, and made again with it). */
    @Volatile
    private var wanted: ScanPage? = null

    /** The review shows [p]. */
    fun show(p: ScanPage) {
        wanted = p
        if (_large.value?.first == p) return
        viewModelScope.launch(make) { large(p) }
    }

    private val _sizes = MutableStateFlow<Map<ScanPage, LongArray>>(emptyMap())
    /** Each page's size in the file in each mode (Auto, Text, Colour), once the core has made it. */
    val sizes: StateFlow<Map<ScanPage, LongArray>> = _sizes

    private val _seen = MutableStateFlow(Seen(null, false, false, false))
    val seen: StateFlow<Seen> = _seen

    private val _armed = MutableStateFlow(true)
    /**
     * Whether Auto may take the page in view. After a capture (Auto's or the shutter's), not until
     * the detector has heard of it (its progress back at nothing) and then counts again (a page
     * turned, the camera moved: detectorTaken); after a resume, not until the page in view has left
     * the frame. A page is never taken twice by itself, and a resumed draft adds nothing on its own.
     */
    val armed: StateFlow<Boolean> = _armed

    /** Since the capture, a frame's progress was nothing (the detector heard of it); on the analysis thread. */
    @Volatile
    private var heard = false

    /** After a resume: Auto waits for the page in view to leave the frame (the detector didn't take it). */
    @Volatile
    private var leave = false

    private val prefs = app.getSharedPreferences("scan", android.content.Context.MODE_PRIVATE)
    private val _auto = MutableStateFlow(prefs.getBoolean(AUTO, false))
    /** Auto-capture: off until it's chosen (the shutter, Manual, by default), the choice remembered on this device. */
    val auto: StateFlow<Boolean> = _auto

    fun setAuto(on: Boolean) {
        _auto.value = on
        prefs.edit { putBoolean(AUTO, on) }
    }

    private val _making = MutableStateFlow<Set<ScanPage>>(emptySet())
    /** The pages the core is making now (the review's Straightening… chip). */
    val making: StateFlow<Set<ScanPage>> = _making

    private val _thumbHints = MutableStateFlow<Set<ScanPage>>(emptySet())
    /** Pages with a non-destructive "Thumb may cover text" retake hint (never auto-erased). */
    val thumbHints: StateFlow<Set<ScanPage>> = _thumbHints

    private val _added = MutableStateFlow<ScanPage?>(null)
    /** The page just taken (the camera's "Page N added · Undo"), until the next. */
    val added: StateFlow<ScanPage?> = _added

    /** Undo on the camera: the page just taken goes. */
    fun undoAdded() {
        val p = _added.value ?: return
        _added.value = null
        _pages.value.indexOf(p).takeIf { it >= 0 }?.let(::delete)
    }

    fun dismissAdded() {
        _added.value = null
    }

    private val _busy = MutableStateFlow(false)
    /** A still is being taken: the shutter answers again when it's kept. */
    val busy: StateFlow<Boolean> = _busy

    private val _reading = MutableStateFlow(0)
    /** Pages still being made or their words recognised (saving waits for them), from when they're kept or changed. */
    val reading: StateFlow<Int> = _reading

    /** The page the next still replaces (Retake), or null: it's added. */
    var retaking: Int? = null

    private var begun = false

    /** Starts a scan for [target], or goes on with the draft [resume] (its pages, its target). */
    fun begin(target: ScanTarget?, resume: String?) {
        if (begun) return
        begun = true
        _target.value = target
        if (resume == null) return
        disarm(leave = true)
        viewModelScope.launch(disk) {
            val s = Scan.open(drafts.dir(resume).path) ?: return@launch
            scan = s
            draftId = resume
            val list = List(s.pageCount) { i -> s.page(i)?.let { ScanPage(ScanPage.newPhoto(), it.corners, it.found, it.mode, it.turn, it.exif) } }.filterNotNull()
            reorder {
                order.clear()
                list.mapTo(order) { it.photo }
            }
            withContext(Dispatchers.Main) {
                _target.value = ScanTarget.parse(s.target)
                _pages.value = list
            }
            // Their words are in the draft already: made again for their sizes and looks only.
            list.forEach { made(it, reread = false) }
        }
    }

    private val tips = Tips()
    private val _tip = MutableStateFlow(Detector.TIP_FOUND)
    /** The tip for the pill when there's no page (Detector.TIP_*; TIP_NO_PAGE: Line up the page), as [Tips] times it. */
    val tip: StateFlow<Int> = _tip

    /** The torch came on for the dark tip: Line up the page at once. */
    fun lightOn() {
        _tip.value = tips.lightOn(SystemClock.uptimeMillis())
    }

    /** From the camera's analysis thread: every frame looked at. */
    fun saw(s: Seen) {
        _seen.value = s
        _tip.value = tips.saw(s.quad != null, s.tip, SystemClock.uptimeMillis())
        if (_armed.value) return
        when {
            s.quad == null -> _armed.value = true
            leave -> {}
            s.progress == 0f -> heard = true
            heard && s.progress > 0f -> _armed.value = true
        }
    }

    /** Auto waits: for the detector to count again ([armed]), or with [leave] for the page in view to go. */
    private fun disarm(leave: Boolean = false) {
        heard = false
        this.leave = leave
        _armed.value = false
    }

    fun taking() {
        _busy.value = true
        disarm()
    }

    fun tookNothing() {
        _busy.value = false
    }

    /** A still taken: into the draft (synced), then shown ([kept]), then made and read. */
    fun keep(jpeg: ByteArray, rotation: Int, corners: FloatArray?, attachBurst: (Scan, Int) -> Unit = { _, _ -> }, kept: () -> Unit = {}, failed: () -> Unit) {
        val replace = retaking
        retaking = null
        // A retake keeps the page's mode (the core's add does), so the review says the mode the page is made in.
        val mode = replace?.let { _pages.value.getOrNull(it)?.mode } ?: Scan.AUTO
        val photo = ScanPage.newPhoto()
        viewModelScope.launch(disk) {
            val s = scan ?: drafts.create(_target.value)?.let { (id, s) ->
                draftId = id
                scan = s
                s
            }
            val i = reorder {
                (s?.add(jpeg, corners, rotation, replace ?: -1) ?: -1).also { i ->
                    when {
                        i < 0 -> {}
                        replace != null && i < order.size -> order[i] = photo
                        else -> order += photo
                    }
                }
            }
            if (i >= 0 && s != null) attachBurst(s, i)
            if (i < 0) {
                Log.w(TAG, "a page wasn't kept: " + Native.lastError())
                withContext(Dispatchers.Main) {
                    _busy.value = false
                    failed()
                }
                return@launch
            }
            // On the disk: the page counts from here (its look follows, from the photo, then the core's).
            val p = ScanPage(photo, corners, corners, mode, 0, rotation)
            withContext(Dispatchers.Main) {
                _busy.value = false
                val list = _pages.value.toMutableList()
                if (replace != null && replace in list.indices) list[replace] = p else list += p
                _pages.value = list
                if (replace == null) _added.value = p
                kept()
            }
            made(p, jpeg)
        }
    }

    /**
     * Page [i] as [p] (its corners, mode or turn changed): kept in the draft, made again. Its words
     * are read again only when its corners changed: the core keeps them through a mode or a turn.
     */
    fun change(i: Int, p: ScanPage) {
        val list = _pages.value.toMutableList()
        if (i !in list.indices) return
        val was = list[i]
        list[i] = p
        // Its look and sizes as they were, until the core has made it anew: nothing goes blank,
        // nothing shows half made (the change swaps in once it's ready).
        _thumbs.value[was]?.let { _thumbs.value = _thumbs.value + (p to it) }
        _sizes.value[was]?.let { _sizes.value = _sizes.value + (p to it) }
        _large.value?.takeIf { it.first == was }?.let { _large.value = p to it.second }
        if (wanted == was) wanted = p
        _pages.value = list
        val reread = !p.corners.contentEquals(was.corners)
        viewModelScope.launch(disk) {
            if (scan?.set(i, p.corners, p.mode, p.turn) != true) return@launch
            made(p, reread = reread)
        }
    }

    /** Page [from] put at [to] (the review's drag, Move left and Move right). */
    fun move(from: Int, to: Int) {
        val list = _pages.value.toMutableList()
        if (from !in list.indices || to !in list.indices || from == to) return
        list.add(to, list.removeAt(from))
        _pages.value = list
        viewModelScope.launch(disk) {
            reorder { if (scan?.move(from, to) == true) order.add(to, order.removeAt(from)) }
            if (from == 0 || to == 0) keepLook()
        }
    }

    fun delete(i: Int) {
        val list = _pages.value.toMutableList()
        if (i !in list.indices) return
        list.removeAt(i)
        _pages.value = list
        viewModelScope.launch(disk) {
            reorder { if (scan?.delete(i) == true) order.removeAt(i) }
            if (i == 0) keepLook()
        }
    }

    /** A page's photo upright, about as large as a screen, for its corners to be moved on. */
    suspend fun photo(p: ScanPage): ImageBitmap? = withContext(disk) {
        _pages.value.indexOf(p).takeIf { it >= 0 }?.let(::jpeg)?.let { scanPhoto(it, p.exif, PHOTO) }?.asImageBitmap()
    }

    /** Page [i]'s photo as the camera gave it, from the draft (on [disk]). */
    private fun jpeg(i: Int): ByteArray? = scan?.photoPath(i)?.let { runCatching { File(it).readBytes() }.getOrNull() }

    private val _unread = MutableStateFlow(emptySet<ScanPage>())
    /** Pages whose words weren't read because text recognition's models couldn't be fetched (offline): saved so, not searchable. */
    val unread: StateFlow<Set<ScanPage>> = _unread

    /** The pages in [unread] read again (Try again): the models fetched first, as the first time. */
    fun readAgain() {
        val again = _unread.value.filter { it in _pages.value }
        _unread.value = emptySet()
        for (p in again) {
            _reading.update { it + 1 }
            recognize(p)
        }
    }

    /** Waits for the words still being recognised (the last page's, as a rule). */
    suspend fun read() {
        _reading.first { it == 0 }
    }

    /**
     * The pages as a new document: written at [file] (in Scans), then put in Documents as [name], where the Files
     * app shows it (left in Scans when that can't be); the draft goes once it's written. Where it is, or null.
     */
    suspend fun writePdf(file: File, name: String, replace: Boolean = false): Uri? = withContext(disk) {
        val s = scan ?: return@withContext null
        val dir = file.parentFile ?: return@withContext null
        dir.mkdirs()
        // The core writes it beside its name and renames it whole (a kill part way leaves its
        // temporary, swept now); the draft goes only once it returns OK (reader.h).
        dir.listFiles { f -> f.name.endsWith(TEMPORARY) }?.forEach { it.delete() }
        val ok = s.writePdf(file.path) == 0 && runCatching { Document.open(file.path).use { it.pageCount } }.getOrNull() == s.pageCount
        if (!ok) {
            Log.w(TAG, "the scan wasn't written: " + Native.lastError())
            file.delete()
            return@withContext null
        }
        val app = getApplication<Application>()
        // Replace: the scan of that name (the app's own, in Documents) and its recent go only now, with the new
        // one written whole and read back (a write that failed lost the old one); the new one takes its name.
        if (replace) Scans.find(app, FileNames.pdf(name))?.let { old ->
            runCatching { app.contentResolver.delete(old, null, null) }
            Recents(app).remove(old)
        }
        val shared = Scans.publish(app, file, name)
        val uri = shared ?: FileProvider.getUriForFile(app, app.packageName + SCANS_AUTHORITY, file)
        // On Home before the draft goes (the reader lists it too once it opens): a kill in between leaves it findable.
        runCatching { Recents(app).put(Recent(uri, shared?.let { Scans.nameOf(app, it) } ?: if (shared != null) FileNames.pdf(name) else file.name, 0, s.pageCount, System.currentTimeMillis())) }
        s.discard()
        scan = null
        uri
    }

    /** The draft, closed, for the reader to add its pages: its id. */
    suspend fun handOver(): String? = withContext(disk) {
        scan?.close()
        scan = null
        draftId
    }

    /** The scan's gone (its pages thrown away). */
    fun finish() {
        viewModelScope.launch(disk) {
            scan?.discard()
            scan = null
        }
    }

    override fun onCleared() {
        // The draft stays, to resume: only the session closes, once the calls still running on it have returned
        // (viewModelScope is cancelled by now: a close launched in it never ran, and the scan stayed open).
        val s = scan ?: return
        scan = null
        val running = viewModelScope.coroutineContext[Job]
        CoroutineScope(Dispatchers.IO).launch {
            running?.join()
            s.close()
        }
    }

    /**
     * The core makes page [p] (if it's still in the scan): its sizes per mode and its look; then its
     * words are read. Counted in [reading] until they are (or it's gone), so saving waits for it.
     */
    private fun made(p: ScanPage, jpeg: ByteArray? = null, reread: Boolean = true) {
        _reading.update { it + 1 }
        _making.update { it + p }
        viewModelScope.launch(make) {
            var reads = false
            try {
                // A photo just taken: its look straightened from it at once, while the core makes the page.
                jpeg?.let { runCatching { scanPreview(it, p, THUMB) }.getOrNull() }?.let { look ->
                    withContext(Dispatchers.Main) { if (p in _pages.value) _thumbs.value = live(_thumbs.value) + (p to look.asImageBitmap()) }
                }
                val s = scan ?: return@launch
                val i = _pages.value.indexOf(p).takeIf { it >= 0 } ?: return@launch
                val info = s.process(i) ?: return@launch
                val thumb = s.thumbOverText(i)
                val look = s.preview(i, THUMB * 3 / 4, THUMB)
                withContext(Dispatchers.Main) {
                    if (p !in _pages.value) return@withContext
                    _sizes.value = _sizes.value.filterKeys { it in _pages.value } + (p to info.sizes)
                    _thumbHints.value = (_thumbHints.value.filter { it in _pages.value }.toSet() - p) + if (thumb) setOf(p) else emptySet()
                    look?.let { _thumbs.value = live(_thumbs.value) + (p to it.asImageBitmap()) }
                }
                if (p == wanted) large(p)
                if (i == 0) withContext(disk) { keepLook() }
                // A new photo, or new corners: its words read (again); otherwise the draft has them.
                if (reread || info.words == 0) {
                    reads = true
                    recognize(p)
                }
            } finally {
                _making.update { it - p }
                if (!reads) _reading.update { it - 1 }
            }
        }
    }

    /** Page [p]'s words, once the models are here (fetched the first time, never holding the camera up); its count in [reading] ends here. */
    private fun recognize(p: ScanPage) {
        viewModelScope.launch(read) {
            try {
                if (!OcrFetch.ready(getApplication<Application>().filesDir)) {
                    _unread.update { it + p }
                    return@launch
                }
                _unread.update { it - p }
                val s = scan ?: return@launch
                val w = synchronized(order) { order.indexOf(p.photo).takeIf { it >= 0 }?.let { Watch(p.photo, it).also(recognizing::add) } } ?: return@launch
                try {
                    if (s.recognize(w.index, LocaleList.getDefault().toLanguageTags()) != 0) Log.w(TAG, "page words: " + Native.lastError())
                } finally {
                    synchronized(order) { recognizing.remove(w) }
                }
                // Another page came to its index while they were read (a page moved, deleted or retaken): the core
                // kept them there, on whichever page it was, so this page's and those pages' words are read again.
                if (w.moved) {
                    val again = _pages.value.filter { it.photo == p.photo || it.photo in w.through }
                    _reading.update { it + again.size }
                    again.forEach(::recognize)
                }
            } finally {
                _reading.update { it - 1 }
            }
        }
    }

    /** Apply manual text-safe margin brush mask on page [index]; calls [done] with guarded share (0..1). */
    fun fillMargin(index: Int, mask: ByteArray, width: Int, height: Int, done: (Float) -> Unit) {
        val p = _pages.value.getOrNull(index) ?: return
        _making.update { it + p }
        viewModelScope.launch(make) {
            var guarded = -1f
            try {
                val s = scan ?: return@launch
                guarded = s.fillMargin(index, mask, width, height)
                if (guarded >= 0f) {
                    val look = s.preview(index, THUMB * 3 / 4, THUMB)
                    withContext(Dispatchers.Main) {
                        look?.let { _thumbs.value = live(_thumbs.value) + (p to it.asImageBitmap()) }
                    }
                    large(p)
                }
            } finally {
                _making.update { it - p }
                withContext(Dispatchers.Main) { done(guarded) }
            }
        }
    }

    /** Clear manual margin brush strokes on page [index], restoring the untouched original page. */
    fun clearMargin(index: Int, done: () -> Unit = {}) {
        val p = _pages.value.getOrNull(index) ?: return
        viewModelScope.launch(make) {
            val s = scan ?: return@launch
            if (s.clearMargin(index)) {
                s.process(index)
                val look = s.preview(index, THUMB * 3 / 4, THUMB)
                withContext(Dispatchers.Main) {
                    look?.let { _thumbs.value = live(_thumbs.value) + (p to it.asImageBitmap()) }
                }
                large(p)
            }
            withContext(Dispatchers.Main) { done() }
        }
    }

    /** Page [p]'s large look, if the review still shows it (on [make]). */
    private suspend fun large(p: ScanPage) {
        if (wanted != p) return
        val s = scan ?: return
        val i = _pages.value.indexOf(p).takeIf { it >= 0 } ?: return
        val img = s.preview(i, LARGE * 3 / 4, LARGE)?.asImageBitmap() ?: return
        withContext(Dispatchers.Main) { if (wanted == p) _large.value = p to img }
    }

    /** The first page's small look kept in the draft for Home (on [disk]), so Home doesn't make the page. */
    private fun keepLook() {
        val id = draftId ?: return
        val first = _pages.value.firstOrNull() ?: return
        _thumbs.value[first]?.let { runCatching { drafts.keepLook(id, it.asAndroidBitmap()) } }
    }

    /** Only the pages still in the scan keep a look. */
    private fun live(m: Map<ScanPage, ImageBitmap>) = m.filterKeys { it in _pages.value }

    private companion object {
        const val TAG = "scan"

        /** The auto-capture setting's key. */
        const val AUTO = "auto"

        /** What the core writes a new document as, beside its name, until it's whole. */
        const val TEMPORARY = ".reader-tmp"

        /** A page's small look: the strip's and the stack's (83 dp high at most). */
        const val THUMB = 280

        /** The review's page, large: enough for a tablet's preview. */
        const val LARGE = 1200

        /** The corner editor's photo, on its long side. */
        const val PHOTO = 1600
    }
}
