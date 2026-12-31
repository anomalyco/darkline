package reader.app

import android.app.ActivityManager
import android.app.Application
import android.app.DownloadManager
import android.content.ComponentCallbacks2
import android.content.ContentUris
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.net.Uri
import android.os.Environment
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import androidx.compose.runtime.Immutable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.FileProvider
import androidx.core.content.edit
import androidx.core.graphics.createBitmap
import androidx.core.graphics.scale
import androidx.core.os.trace
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.File
import java.nio.ByteBuffer
import kotlin.concurrent.thread
import kotlin.coroutines.cancellation.CancellationException
import kotlin.math.abs
import kotlin.math.ceil
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.async
import kotlinx.coroutines.delay
import kotlinx.coroutines.ensureActive
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.json.JSONArray
import reader.engine.Annot
import reader.engine.Cancel
import reader.engine.Change
import reader.engine.Dirty
import reader.engine.Document
import reader.engine.Edit
import reader.engine.Formats
import reader.engine.PageNote
import reader.engine.EditState
import reader.engine.EngineException
import reader.engine.Field
import reader.engine.GoToRTarget
import reader.engine.PagePlace
import reader.engine.LayerSnapshot
import reader.engine.LayerToggleResult
import reader.engine.Link
import reader.engine.NeedsPassword
import reader.engine.OutlineItem
import reader.engine.PageImage
import reader.engine.PagePreset
import reader.engine.PageTheme
import reader.engine.Paragraph
import reader.engine.Scan
import reader.engine.SearchHit
import reader.engine.Snippet
import reader.engine.StampInfo
import reader.engine.StampLibrary
import reader.engine.Style
import reader.engine.Tabs
import reader.engine.TextBoxSet
import reader.engine.TextBlock
import reader.engine.TextRun
import reader.ffi.Native
import reader.pages.Pages

/**
 * One open document and what the reader shows of it, kept across a rotation. The file comes from
 * its content:// URI as a descriptor the core takes its own copy of (and maps), so any provider's
 * file opens without copying it.
 */
class ReaderModel(app: Application) : AndroidViewModel(app) {
    /** Why a document didn't open, which decides what its screen offers. */
    enum class Failure { Gone, Damaged, Truncated, Unreadable, Drm, FormatDisabled, DamagedDocument, Other }

    sealed interface State {
        data object Opening : State
        data class Ready(val name: String, val pages: Pages) : State
        data class Failed(val name: String, val failure: Failure, val detail: String, val formatCode: String? = null, val formatName: String? = null) : State
        /**
         * Encrypted: asking for the password; [wrong] once one didn't open it ([tries] counts them, so each is news).
         * [changes]: the file's gone, and it's its unsaved edits, sealed with its password, that it opens.
         */
        data class Password(val name: String, val wrong: Boolean, val tries: Int, val changes: Boolean = false) : State
    }

    @Immutable
    data class Search(val query: String = "", val hits: List<SearchHit> = emptyList(), val current: Int = -1, val done: Boolean = true)

    /** What a replace did, over the bars until it goes: how many were replaced, and why the rest weren't, by kind. */
    @Immutable
    data class ReplaceNotice(val id: Long, val replaced: Int, val refused: Int, val kinds: List<Skipped>)

    /** Matches a replace refused for one reason (Native.REFUSED_*): how many, and their pages (0-based). */
    @Immutable
    data class Skipped(val kind: Int, val count: Int, val pages: List<Int>)

    private val _replaceNotice = MutableStateFlow<ReplaceNotice?>(null)
    val replaceNotice: StateFlow<ReplaceNotice?> = _replaceNotice
    /** A replace running: of every match (true) or the current one (false). */
    private val _replacing = MutableStateFlow<Boolean?>(null)
    val replacing: StateFlow<Boolean?> = _replacing

    private val _state = MutableStateFlow<State>(State.Opening)
    val state: StateFlow<State> = _state
    private val _search = MutableStateFlow(Search())
    val search: StateFlow<Search> = _search
    /** Where the open file is: a folder's name or the app it came from, and what shows it there (null: nothing can). */
    @Immutable
    data class Source(val place: String, val open: Intent?)

    private val _source = MutableStateFlow<Source?>(null)
    val source: StateFlow<Source?> = _source

    private val _fitPage = MutableStateFlow(false)
    /** Whole pages fit the screen (true), or the pages fill its width (remembered for every document). */
    val fitPage: StateFlow<Boolean> = _fitPage

    // A reflowable book's text options (persisted under book.* prefs), and a counter bumped whenever
    // the document is laid out again (reflow or settled pagination), so the screen re-reads its page count.
    private val _bookStyle = MutableStateFlow(BookStyle())
    val bookStyle: StateFlow<BookStyle> = _bookStyle
    private val _docRevision = MutableStateFlow(0L)
    val docRevision: StateFlow<Long> = _docRevision
    private val _bookJump = MutableStateFlow<PagePlace?>(null)
    /** A place a reflow or settled layout moved the pages to show at once, once the new layout is in. */
    val bookJump: StateFlow<PagePlace?> = _bookJump
    // Reflow and settling run one at a time, off the main thread.
    private val bookOps = Dispatchers.IO.limitedParallelism(1)
    private var reflowJob: Job? = null
    private var reflowCancel: Cancel? = null
    private var settleJob: Job? = null
    private var settleCancel: Cancel? = null

    /** This document's page preset override (null: use the global default); set from the reader's More menu. */
    private val _pageThemeOverride = MutableStateFlow<PagePreset?>(null)
    /** A tab's pinned page preset, or null when it follows the global default. */
    val pageThemeOverride: StateFlow<PagePreset?> = _pageThemeOverride
    private val _pageTheme = MutableStateFlow(PageTheme.ORIGINAL)
    /** The theme the pages are drawn in now. */
    val pageTheme: StateFlow<PageTheme> = _pageTheme
    /** Effective app dark (System/Light/Dark applied to the OS mode), kept current by the screen and resume. */
    @Volatile private var appDark = false
    private val _dim = MutableStateFlow(false)
    /** Whether the pages are dimmed (remembered for every document). */
    val dim: StateFlow<Boolean> = _dim
    private val _showNotes = MutableStateFlow(true)
    /** ⋯ ▸ Show notes: notes' markers on the pages (remembered for every document; highlights stay). */
    val showNotes: StateFlow<Boolean> = _showNotes
    private val _outline = MutableStateFlow<List<OutlineItem>?>(null)
    val outline: StateFlow<List<OutlineItem>?> = _outline
    private val _hasLayers = MutableStateFlow<Boolean?>(null)
    /** Whether the document has layers to show (Contents' Layers tab): null until that's known. */
    val hasLayers: StateFlow<Boolean?> = _hasLayers
    private val _hasMedia = MutableStateFlow(false)
    /** Whether the open document contains any playable audio or video (computed once at open). */
    val hasMedia: StateFlow<Boolean> = _hasMedia
    private val _layerSnapshot = MutableStateFlow<LayerSnapshot?>(null)
    /** The document's layers as last read (null: none, or not read yet), read again after every change to them. */
    val layerSnapshot: StateFlow<LayerSnapshot?> = _layerSnapshot
    private val _layerGeneration = MutableStateFlow(0L)
    /** Bumped by every change to the layers shown ([onLayersChanged]): the panel, a link, an outline entry, a script. */
    val layerGeneration: StateFlow<Long> = _layerGeneration
    // Layer changes in the order they're made, off the main thread (the core's calls may not run on it).
    private val layerOps = Dispatchers.IO.limitedParallelism(1)

    var uri: Uri? = null
        private set
    /** Where reading starts: the page it stopped at last time. */
    var startPage = 0
        private set
    var page = 0
    /** How far down [page] reading is, in points. */
    var offset = 0f
    /** The page view's position (page, points down it), while one shows. */
    var where: (() -> Pair<Int, Float>)? = null
    /** A tab's zoom over the fit, how far across (pixels) and the pages it shows, kept while it's hidden; the page view's while one shows. */
    var zoom = 1f
    var across = 0f
    var shown = IntRange.EMPTY
    var lens: (() -> Lens)? = null

    class Lens(val zoom: Float, val across: Float, val pages: IntRange)
    // A tab's camera to open at, instead of where the recent list says reading stopped.
    private var at: Tabs.Camera? = null

    // Lazy: shared preferences read the disk, and the model is made on the main thread.
    private val recents by lazy { Recents(app) }
    // The reader's own settings, read off the main thread with the document.
    private val settings by lazy { app.getSharedPreferences("reader", Context.MODE_PRIVATE) }
    // The document drawn: the opened one, then the document as edited (Pages.swap).
    private val doc: Document? get() = pages?.doc
    /** Whether the open document is a PDF (the only editable format). */
    val isPdf: Boolean get() = doc?.isPdf == true
    /** Whether the open document accepts edits, markup and forms. */
    val isEditable: Boolean get() = doc?.isEditable == true
    /** Whether the open document can be written as a PDF copy. */
    val canConvertToPdf: Boolean get() = doc?.canConvertToPdf == true
    /** The open document's format name for messages. */
    val formatName: String get() = doc?.formatName ?: ""
    /** Whether the open document reflows (an EPUB book), with text options instead of PDF reading mode. */
    val isReflowable: Boolean get() = doc?.isReflowable == true
    private var pages: Pages? = null
    private var searchJob: Job? = null

    /** A page's video or sound playing (one at a time), from the document as drawn now. */
    internal val playback = Playback(app, viewModelScope) { doc }

    private val _model3D = MutableStateFlow<Model3DOpen?>(null)
    /** The 3D model open over the reader (its badge or a GoTo3DView link tapped), one at a time. */
    val model3D: StateFlow<Model3DOpen?> = _model3D

    /** The open 3D viewer's share of onTrimMemory while it shows: out of sight or nearly out of memory, its GL context goes. */
    internal var trim3D: ((Int) -> Unit)? = null

    var models3DEnabled by mutableStateOf(true)
        private set

    fun updateModels3DEnabled(on: Boolean) {
        models3DEnabled = on
        if (!on) close3D()
    }

    /** Opens [page]'s 3D annotation at place [annot] in its /Annots, at the view a link names ([viewKind] MODEL_3D_VIEW_*). */
    fun open3D(page: Int, annot: Int, viewKind: Int = Native.MODEL_3D_VIEW_DEFAULT, viewIndex: Int = 0, view: String? = null) {
        if (!models3DEnabled) return
        _model3D.value = Model3DOpen(page, annot, viewKind, viewIndex, view)
    }

    fun close3D() {
        _model3D.value = null
    }

    // Where link jumps came from, for a document's Back and Forward commands (/Named GoBack and
    // GoForward): a page and the points down it, the newest last. A jump pushed clears Forward.
    private val back = ArrayDeque<PagePlace>()
    private val forward = ArrayDeque<PagePlace>()

    /** A link is about to turn the reading away from [page], [offset] points down it. */
    fun pushHistory(page: Int, offset: Float) {
        back.addLast(PagePlace(page, offset))
        if (back.size > HISTORY) back.removeFirst()
        forward.clear()
    }

    /** Where Back goes from [page], [offset] (kept for Forward), or null when there's nowhere. */
    fun historyBack(page: Int, offset: Float): PagePlace? {
        val to = back.removeLastOrNull() ?: return null
        forward.addLast(PagePlace(page, offset))
        return to
    }

    /** Where Forward goes from [page], [offset] (kept for Back), or null when there's nowhere. */
    fun historyForward(page: Int, offset: Float): PagePlace? {
        val to = forward.removeLastOrNull() ?: return null
        back.addLast(PagePlace(page, offset))
        return to
    }

    /** A link to another file tapped: refused on its name alone, or the file asked for ([picking] while the picker shows). */
    sealed interface Remote {
        data class Blocked(val name: String) : Remote
        data class Pick(val target: GoToRTarget, val picking: Boolean = false) : Remote
    }

    private val _remote = MutableStateFlow<Remote?>(null)
    val remote: StateFlow<Remote?> = _remote
    // The place in the file picked for a /GoToR link, resolved once that file opens.
    private var pendingRemote: GoToRTarget? = null
    private val _jump = MutableStateFlow<PagePlace?>(null)
    /** A place to show at once in the document showing (a /GoToR link's file picked was this one). */
    val jump: StateFlow<PagePlace?> = _jump

    fun followRemote(target: GoToRTarget) {
        _remote.value = if (target.blocked) Remote.Blocked(target.file) else Remote.Pick(target)
    }

    /** The picker shows: the question goes, the place it's for stays. */
    fun pickingRemote() {
        (_remote.value as? Remote.Pick)?.let { _remote.value = it.copy(picking = true) }
    }

    fun dismissRemote() {
        _remote.value = null
    }

    /** The file picked for a /GoToR link: opened, then shown at the place the link names. */
    fun openRemote(picked: Uri) {
        val target = (_remote.value as? Remote.Pick)?.target ?: return
        _remote.value = null
        if (picked == uri) {
            // The document showing: nothing reopens, the place is resolved against it.
            val d = doc ?: return
            viewModelScope.launch(Dispatchers.IO) {
                val place = d.resolveRemoteDest(target.destPage, target.destTop, target.destName) ?: return@launch
                withContext(Dispatchers.Main) { _jump.value = place }
            }
            return
        }
        pendingRemote = target
        restart(picked)
    }

    fun jumped() {
        _jump.value = null
    }

    /** The place a /GoToR link names, handed to the tab its file opens in (a tablet opens it beside this one). */
    fun takeRemote(): GoToRTarget? = (_remote.value as? Remote.Pick)?.target.also { _remote.value = null }

    private val _offerPresent = MutableStateFlow(false)
    /** The document asks to open full screen (/PageMode /FullScreen): its notice offers Present until it's closed. */
    val offerPresent: StateFlow<Boolean> = _offerPresent

    /** The notice closed: not offered again for this document. */
    fun dismissPresentOffer() {
        _offerPresent.value = false
        val u = uri ?: return
        viewModelScope.launch(Dispatchers.IO) { settings.edit { putBoolean(presentKey(u), true) } }
    }

    private fun presentKey(u: Uri) = PRESENT_CLOSED + u.toString().hashCode()
    private var name: String? = null
    private var tries = 0

    fun open(uri: Uri) {
        if (this.uri != null) return
        this.uri = uri
        load(uri, null)
    }

    /** A tab's document, at [camera] (a restored or reopened tab's), else where reading stopped; [remote]: a /GoToR link's place in it. */
    fun open(uri: Uri, camera: Tabs.Camera?, remote: GoToRTarget? = null) {
        at = camera
        pendingRemote = remote
        open(uri)
    }

    /** Where the tab stands, kept for showing it again: its page, how far down it (0..1) and its zoom. Null before it shows. */
    fun camera(): Tabs.Camera? {
        val d = doc ?: return null
        where?.invoke()?.let { (p, o) ->
            page = p
            offset = o
        }
        lens?.invoke()?.let {
            zoom = it.zoom
            across = it.across
            shown = it.pages
        }
        val h = d.pageSizes.getOrNull(page)?.height?.takeIf { it > 0f } ?: return null
        return Tabs.Camera(page, (offset / h).coerceIn(0f, 1f), zoom)
    }

    /** Tries [password] on the encrypted document; the prompt stays up, saying so, while it's wrong. */
    fun unlock(password: String) {
        val u = uri ?: return
        if (_state.value is State.Password) load(u, password)
    }

    // Bumped by every load and by every switch to another document, under [loadLock]: a load that finds it moved on
    // shows nothing and lets go of what it opened (two switches in a row ran two loads at once, and the slower one's
    // document replaced the newer one's).
    private val loadLock = Any()
    private var loads = 0L

    /** Runs [f] under the load lock if load [gen] is still the latest: whether it was. */
    private inline fun ifCurrent(gen: Long, f: () -> Unit): Boolean = synchronized(loadLock) { (gen == loads).also { if (it) f() } }

    private fun load(uri: Uri, password: String?) {
        val presetOverride = _pageThemeOverride.value
        val gen = synchronized(loadLock) { ++loads }
        // Read where they're set (the main thread): a later load reads its own.
        val camera = at
        val remoteTarget = pendingRemote
        viewModelScope.launch(Dispatchers.IO) {
            val app = getApplication<Application>()
            val bookStyle = BookStyle.load(app)
            // The provider's name for the file (a call to another process) comes while it opens.
            val named = name?.let { CompletableDeferred(it) } ?: async { displayName(uri) }
            val file = async { fileOf(uri) }
            var journal = false
            // What this load opened, until it shows (the model's from then on): closed here if it never does.
            var opened: Pages? = null
            var kept: Edit? = null
            var start = 0
            var down = 0f
            var linked = false
            var copy = false
            try {
                // Where reading stopped: this URI's recent, else (a URI not seen before) the same file's through another.
                val last = recents.find(uri) ?: recents.find(Recent(uri, named.await(), 0, 0, 0, file = file.await()?.first, size = file.await()?.second ?: -1))
                // The synchronous part, traced: nothing in it suspends.
                val p = trace("open document") {
                    // Read before the document shows, so dimmed pages never show undimmed first.
                    _dim.value = settings.getBoolean(DIM, false)
                    _showNotes.value = settings.getBoolean(SHOW_NOTES, true)
                    _fitPage.value = settings.getBoolean(FIT_PAGE, false)
                    Document.setMemoryBudget(coreBudget(app))
                    // A save into the document's descriptor never changes bytes a page being drawn reads.
                    Document.setTempDir(app.cacheDir.path)
                    // The file out of reach with unsaved edits on it: their session, from the copy their journal
                    // keeps, shown with them from its first frame (recovered before any page is drawn).
                    var d = openDocument(uri, password, camera?.page ?: last?.page ?: 0)?.let { (o, c) -> o.also { copy = c } }
                        ?: run {
                            journal = true
                            Edit.beginJournal(journalDir().path, uri.toString(), password)
                        }?.let { e ->
                            e.recover()
                            e.document()?.also { kept = e } ?: null.also { e.close() }
                        }
                        ?: throw java.io.FileNotFoundException(app.getString(R.string.gone))
                    val metrics = app.resources.displayMetrics
                    val previewWidth = min(480, min(metrics.widthPixels, metrics.heightPixels) / 3)
                    val dark = AppAppearance.isDark(app, (app.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES)
                    val theme = PageThemePrefs.get(app).resolve(presetOverride, dark)
                    // A /GoToR link's file opens at the place the link names (a named destination in
                    // it, or a page and a top), not where it was read last.
                    val remote = remoteTarget?.let { t -> d.resolveRemoteDest(t.destPage, t.destTop, t.destName) }
                    linked = remote != null
                    var openPage = (remote?.page ?: camera?.page ?: last?.page ?: 0).coerceIn(0, d.pageCount - 1)
                    // The exact spot, not just the page: points down the page where reading stopped.
                    var openDown = when {
                        remote != null -> max(0f, remote.topOrNull ?: 0f)
                        camera != null && camera.page == openPage -> camera.offset * (d.pageSizes.getOrNull(openPage)?.height ?: 0f)
                        last != null && last.page == openPage -> last.offset
                        else -> 0f
                    }
                    // Saved book text options are laid out before the first page shows, at the same place.
                    if (d.isReflowable && bookStyle != BookStyle()) {
                        val anchor = d.anchorAtJson(openPage, openDown.takeIf { it > 0f })
                        val base = d.reflowOptionsJson()
                        if (base != null) {
                            val cancel = Cancel()
                            var next: Document? = null
                            try {
                                val made = d.reflow(bookStyle.optionsJson(base), cancel)
                                next = made
                                val loc = anchor?.let { made.locateJson(it) }
                                val placed = loc ?: (openPage to null)
                                openPage = placed.first.coerceIn(0, made.pageCount - 1)
                                openDown = max(0f, placed.second ?: 0f)
                                d.close()
                                d = made
                                next = null
                            } catch (e: Exception) {
                                Log.w(TAG, "reflow on open: ${e.message}")
                            } finally {
                                next?.close()
                                cancel.close()
                            }
                        }
                    }
                    val p = Pages(d, previewWidth, tileBudget(), previewBudget(previewWidth), pageTheme = theme)
                    opened = p
                    start = openPage
                    down = openDown
                    firstTiles(p, start, down)
                    p
                }
                val d = p.doc
                val name = named.await()
                val offer = d.isFullScreen && !settings.getBoolean(presentKey(uri), false)
                val shown = ifCurrent(gen) {
                    opened = null
                    pages = p
                    _pageTheme.value = p.pageTheme
                    this@ReaderModel.name = name
                    pendingRemote = null
                    startPage = start
                    page = start
                    offset = down
                    if (camera != null && !linked) zoom = camera.zoom
                    encrypted = password != null
                    _offerPresent.value = offer
                    _bookStyle.value = bookStyle
                    _state.value = State.Ready(name, p)
                }
                if (!shown) return@launch
                beginEditing(d, uri, password, kept)
                kept = null
                // Cheap (nothing is built): only a document with layers reads its rows, after it shows.
                val layered = d.hasLayers()
                val snapshot = if (layered) d.layers() else null
                val media = d.hasMedia()
                // Asked while the file is readable (its grant may not last); the recent list keeps the place.
                val known = recents.find(uri)?.from
                val source = runCatching { source(uri) }.getOrNull() ?: known?.let { Source(it, null) }
                val still = ifCurrent(gen) {
                    _layerSnapshot.value = snapshot
                    _hasLayers.value = layered
                    _hasMedia.value = media
                    _source.value = source
                }
                if (!still) return@launch
                // Written once the document shows: nothing on screen waits for it.
                recents.put(Recent(uri, name, start, d.pageCount, System.currentTimeMillis(), down, source?.place, file.await()?.first, file.await()?.second ?: -1, locked = password != null))
                // An encrypted document's first page isn't kept on disk in the clear (one from before goes).
                if (password == null) keepThumbnail(p, uri) else recents.thumbnail(uri).delete()
                // A long document opened with quick page sizes: the exact ones, once it shows.
                if (!d.sizesExact) launch { d.exactSizes()?.let { s -> withMain { p.useSizes(s) } } }
                // Another app's file, copied while its grant lives: once its recent is in the list, whose recents
                // alone keep their copies (one copied first was pruned before its recent was there).
                if (copy) launch { runCatching { recents.keepCopy(uri) } }
                // A reflowable book's pagination is provisional until every chapter is laid out: settle in the background.
                if (d.isReflowable && d.isPaginationProvisional) settleInBackground(d, p, start, down)
            } catch (e: NeedsPassword) {
                val n = named.await()
                ifCurrent(gen) {
                    name = n
                    if (e.wrong) tries++
                    _state.value = State.Password(n, e.wrong, tries, journal)
                }
            } catch (e: Exception) {
                Log.w(TAG, "can't open the document: ${e.message}")
                // The provider's own wording ("… has no access to content://…") says nothing to a reader.
                val failure = when {
                    e is SecurityException || e is java.io.FileNotFoundException -> Failure.Gone
                    e is EngineException && e.status == STATUS_INVALID -> Failure.Damaged
                    e is EngineException && e.status == STATUS_INVALID_DOCUMENT -> Failure.DamagedDocument
                    e is EngineException && e.status == STATUS_TRUNCATED -> Failure.Truncated
                    e is EngineException && e.status == STATUS_DRM_PROTECTED -> Failure.Drm
                    e is EngineException && e.status == STATUS_FORMAT_DISABLED -> Failure.FormatDisabled
                    e is EngineException && e.status == STATUS_IO || e is java.io.IOException -> Failure.Unreadable
                    else -> Failure.Other
                }
                val n = named.await()
                val format = if (failure == Failure.FormatDisabled || failure == Failure.DamagedDocument) resolveFormat(uri, n, e.message.orEmpty()) else null
                ifCurrent(gen) { _state.value = State.Failed(n, failure, e.message.orEmpty(), format?.code, format?.name) }
            } finally {
                // Opened but never shown (a later load came first, or this one failed past opening): the render
                // threads stop, then the document closes.
                opened?.let { p ->
                    p.close()
                    p.doc.close()
                }
                kept?.close()
            }
        }
    }

    /**
     * The file behind [uri] while its grant lasts, else the copy kept of it; and whether a copy is to
     * be kept. A grant from another app (VIEW or SEND) ends with the activity it was given to, so the
     * recent list can't reopen the URI later; the copy is taken while the grant lives, unless the
     * grant was persisted.
     */
    private fun openDocument(uri: Uri, password: String?, startPage: Int): Pair<Document, Boolean>? {
        val app = getApplication<Application>()
        val pfd = try {
            app.contentResolver.openFileDescriptor(uri, "r")
        } catch (e: SecurityException) {
            null
        } catch (e: java.io.FileNotFoundException) {
            null
        }
        if (pfd == null) {
            // Unsaved edits on it: the document as they were made on it, kept with their journal.
            if (keptInJournal(uri)) return null
            val copy = recents.copy(uri)
            if (!copy.exists()) throw java.io.FileNotFoundException(app.getString(R.string.gone))
            return Document.open(copy.path, password, startPage) to false
        }
        val d = pfd.use { Document.open(it.fd, password, startPage) }
        val persisted = app.contentResolver.persistedUriPermissions.any { it.uri == uri && it.isReadPermission }
        // The app's own file (a scan in Scans) is there to reopen; another app's is copied while its grant lives.
        return d to (!persisted && uri.authority != app.packageName + SCANS_AUTHORITY)
    }

    /**
     * Four screens of tiles (the screen at two levels, and a screen ahead and behind), between 32 and
     * 96 MB: more is prefetch that's evicted again. A quarter of the memory class (128 MB on the
     * emulator) left the process at 160-190 MB after ten flings.
     */
    private fun tileBudget(): Int {
        val m = getApplication<Application>().resources.displayMetrics
        val screen = m.widthPixels.toLong() * m.heightPixels * 4
        return (screen * 4).coerceIn(32L shl 20, 96L shl 20).toInt()
    }

    /**
     * The pages' previews: a quarter of the tiles' budget, or a screen of the Pages sheet's
     * thumbnails (104 dp wide, a Letter page's shape) at [previewWidth] and a row more, if that's
     * more, up to half the tiles' budget. A quarter (10 MB) held 14 of a 1080 x 2400 phone's 18,
     * and each preview drawn pushed out one still showing, drawn again, round and round.
     */
    private fun previewBudget(previewWidth: Int): Int {
        val m = getApplication<Application>().resources.displayMetrics
        val tiles = tileBudget().toLong()
        val cell = THUMB_GRID_DP * m.density
        val cells = max(1, (m.widthPixels / cell).toInt()) * (ceil(m.heightPixels / (cell * 1.3f)).toInt() + 1)
        val one = previewWidth.toLong() * previewWidth * 4 * 13 / 10
        return (cells * one).coerceIn(tiles / 4, tiles / 2).toInt()
    }

    /** The first page's preview, saved for the recent list once it's drawn. */
    /**
     * The first screen's tiles of [page] start rendering as the document opens, before the page view
     * exists: on a phone held upright, where the view's first request is known (the window's width,
     * one page a row, zoom 1), and asks for these same tiles.
     */
    private fun firstTiles(p: Pages, page: Int, offset: Float) {
        val app = getApplication<Application>()
        val c = app.resources.configuration
        if (c.screenWidthDp >= 600 || c.screenWidthDp > c.screenHeightDp) return
        val m = app.resources.displayMetrics
        p.wantFirstScreen(page, offset, m.widthPixels, m.heightPixels, 8 * m.density)
    }

    private fun keepThumbnail(p: Pages, u: Uri) {
        lateinit var l: () -> Unit
        l = {
            p.preview(0)?.let { bmp ->
                p.removePreviewListener(l)
                // Recents keeps the original page even when the preview on screen is themed.
                val original = p.pageTheme.isOriginal
                viewModelScope.launch(Dispatchers.IO) {
                    if (!original) return@launch writeThumbnail(p.doc, u)
                    val f = recents.thumbnail(u)
                    f.parentFile?.mkdirs()
                    // At the size the recent list shows it (44 dp wide), not the preview's.
                    val w = (THUMB_DP * getApplication<Application>().resources.displayMetrics.density).roundToInt()
                    val small = bmp.scale(w, max(1, w * bmp.height / bmp.width))
                    f.outputStream().use { small.compress(Bitmap.CompressFormat.PNG, 100, it) }
                }
            }
        }
        // It may have landed already (the first page draws as the document opens).
        withMain {
            p.addPreviewListener(l)
            l()
        }
    }

    private fun withMain(f: () -> Unit) = viewModelScope.launch(Dispatchers.Main) { f() }

    /**
     * Where [uri]'s file is: its folder (MediaStore's relative path, or a document's parent), shown in
     * Files or the downloads list; else the app that handed it over, which nothing here can open at
     * the file. Null when neither is known.
     */
    private fun source(uri: Uri): Source? {
        val app = getApplication<Application>()
        val pm = app.packageManager
        fun usable(i: Intent) = i.takeIf { it.resolveActivity(pm) != null }
        fun folder(relative: String): Source {
            val path = relative.trim('/')
            val open = if (path.equals(Environment.DIRECTORY_DOWNLOADS, ignoreCase = true)) {
                Intent(DownloadManager.ACTION_VIEW_DOWNLOADS)
            } else {
                Intent(Intent.ACTION_VIEW).setDataAndType(DocumentsContract.buildDocumentUri(STORAGE, "primary:" + path), DocumentsContract.Document.MIME_TYPE_DIR)
            }
            return Source(path.substringAfterLast('/'), usable(open))
        }
        when {
            uri.scheme == "file" -> return uri.path?.let { File(it).parentFile?.name }?.let { Source(it, null) }
            uri.authority == MediaStore.AUTHORITY -> {
                val relative = app.contentResolver.query(uri, arrayOf(MediaStore.MediaColumns.RELATIVE_PATH), null, null, null)?.use { c -> if (c.moveToFirst()) c.getString(0) else null }
                if (!relative.isNullOrBlank()) return folder(relative)
            }
            uri.authority == STORAGE && DocumentsContract.isDocumentUri(app, uri) -> {
                val id = DocumentsContract.getDocumentId(uri)
                val parent = id.substringBeforeLast('/', "")
                if (parent.isNotEmpty()) {
                    val open = Intent(Intent.ACTION_VIEW).setDataAndType(DocumentsContract.buildDocumentUri(STORAGE, parent), DocumentsContract.Document.MIME_TYPE_DIR)
                    return Source(parent.substringAfterLast('/').substringAfterLast(':'), usable(open))
                }
            }
        }
        // Another app's file (a download in Chrome, a mail's attachment): that app's name.
        val provider = uri.authority?.let { pm.resolveContentProvider(it, 0) } ?: return null
        return Source(provider.applicationInfo.loadLabel(pm).toString(), null)
    }

    /**
     * What tells [uri]'s file from others whichever way it was reached (the picker's Recent or
     * Downloads, Files, the downloads list): its address in the media store, or null (another app's
     * file, the downloads list's own ids); and its size in bytes, or -1.
     */
    private fun fileOf(uri: Uri): Pair<String?, Long> {
        val app = getApplication<Application>()
        val media = runCatching {
            val m = when {
                uri.authority == MediaStore.AUTHORITY -> uri
                // The downloads list names a media store file "msf:<id>" (and has ids of its own besides).
                uri.authority == DOWNLOADS && DocumentsContract.isDocumentUri(app, uri) ->
                    DocumentsContract.getDocumentId(uri).removePrefix("msf:").takeIf { it != DocumentsContract.getDocumentId(uri) }?.let { MediaStore.Files.getContentUri(MediaStore.VOLUME_EXTERNAL, it.toLong()) }
                else -> MediaStore.getMediaUri(app, uri)
            }
            m?.let {
                // One id across the external volumes ("external" names them all; a document's says which).
                val volume = MediaStore.getVolumeName(it).takeIf { v -> v == MediaStore.VOLUME_INTERNAL } ?: MediaStore.VOLUME_EXTERNAL
                "media:" + volume + ":" + ContentUris.parseId(it)
            }
        }.getOrNull()
        val size = runCatching {
            app.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)?.use { c -> if (c.moveToFirst() && !c.isNull(0)) c.getLong(0) else null }
        }.getOrNull() ?: -1L
        return media to size
    }

    /**
     * [d]'s first page as the recent list shows it (44 dp wide), for [u]'s row: written when a save
     * changes it, so the row shows the file as it is now. Not for an encrypted document (no page of
     * it is kept on disk in the clear).
     */
    private fun writeThumbnail(d: Document, u: Uri) {
        if (encrypted) return
        val size = d.pageSizes.firstOrNull() ?: return
        val w = (THUMB_DP * getApplication<Application>().resources.displayMetrics.density).roundToInt()
        val h = max(1, (w * size.height / size.width).roundToInt())
        val bmp = createBitmap(w, h)
        val drawn = Cancel().use { d.renderInto(0, w / size.width, 0, 0, w, h, bmp, it, theme = PageTheme.ORIGINAL) } != Document.FAILED
        if (drawn) runCatching {
            val f = recents.thumbnail(u)
            f.parentFile?.mkdirs()
            f.outputStream().use { bmp.compress(Bitmap.CompressFormat.PNG, 100, it) }
        }
        bmp.recycle()
    }

    private fun displayName(uri: Uri): String = displayName(getApplication(), recents, uri)

    fun loadOutline() {
        if (_outline.value != null) return
        val d = doc ?: return
        viewModelScope.launch(Dispatchers.IO) { _outline.value = d.outline() }
    }

    /** Turns layer [id] on or off from the panel (a /Locked one doesn't move; a radio button's siblings go off). Never its children's. */
    fun setLayerVisible(id: Long, visible: Boolean) {
        val d = doc ?: return
        viewModelScope.launch(layerOps) { if (d.setLayerVisible(id, visible) == LayerToggleResult.CHANGED) layersChanged(d) }
    }

    /** Every layer back as the document has it. */
    fun resetLayers() {
        val d = doc ?: return
        viewModelScope.launch(layerOps) { if (d.resetLayers()) layersChanged(d) }
    }

    /** Runs a SetOCGState action ([json]: a link's, an outline entry's or a script's): the document's own, so a locked layer moves too. */
    /** A form widget's non-script actions (a push button's submit, launch, layer switch, page or URI). */
    fun widgetActions(page: Int, widget: Long): List<Link> = doc?.widgetActions(page, widget).orEmpty()

    fun applySetOcgState(json: String) {
        val d = doc ?: return
        viewModelScope.launch(layerOps) { if (d.applySetOcgState(json)) layersChanged(d) }
    }

    /** [d]'s layers changed, on the layers' thread: its rows read again here, then shown. */
    private suspend fun layersChanged(d: Document) {
        val snap = d.layers()
        withContext(Dispatchers.Main) { if (doc === d) onLayersChanged(snap) }
    }

    /**
     * What a change to the layers makes stale, on the main thread: the panel's rows, every page's
     * tiles and thumbnails (drawn again in place, the old ones shown until the new land), the links
     * read, and the search's matches (found again, the old ones shown meanwhile).
     */
    private fun onLayersChanged(snap: LayerSnapshot?) {
        _layerSnapshot.value = snap
        _layerGeneration.value++
        pages?.layersChanged()
        snippets.clear()
        val s = _search.value
        if (s.query.isNotBlank()) search(s.query, page, keep = true)
    }

    /**
     * Another document drawn (an edit, a save, a script's change swapped it in): its layers read, and
     * when they aren't as the panel showed them, shown and drawn as a change's.
     */
    private fun rereadLayers() {
        if (_hasLayers.value != true) return
        val d = doc ?: return
        viewModelScope.launch(layerOps) {
            val snap = d.layers()
            withContext(Dispatchers.Main) {
                if (doc !== d) return@withContext
                val before = _layerSnapshot.value
                if (before == null || snap == null || before.rows != snap.rows) onLayersChanged(snap) else _layerSnapshot.value = snap
            }
        }
    }

    /**
     * Searches every page for [query], from [from] onwards and round, [CHUNK] pages a call off the
     * main thread; hits show as they're found, in page order. A new query cancels the last, in the
     * core too.
     */
    fun search(query: String, from: Int, keep: Boolean = false) {
        stopSearch()
        if (query != _search.value.query) _replaceNotice.value = null
        val q = query.trim()
        // [keep]: the same query found again (the layers changed), its matches shown until the new ones land.
        _search.value = if (keep && query == _search.value.query) _search.value.copy(done = q.isEmpty()) else Search(query, done = q.isEmpty())
        val d = doc ?: return
        if (q.isEmpty()) return
        // Its flag, raised by the next search or a close at once (stopSearch): a job's own completion comes only
        // once the core's call in flight has returned, which on a long document is seconds.
        val cancel = Cancel().also { searchCancel = it }
        searchJob = viewModelScope.launch(Dispatchers.IO) {
            // Typing a word shouldn't search each prefix.
            delay(150)
            val byPage = arrayOfNulls<List<SearchHit>>(d.pageCount)
            var last = 0L
            var k = 0
            while (k < d.pageCount) {
                ensureActive()
                val first = (from + k) % d.pageCount
                val n = min(CHUNK, d.pageCount - first).coerceAtMost(d.pageCount - k)
                val hits = d.search(q, first, n, cancel)
                for (p in first until first + n) byPage[p] = emptyList()
                hits.groupBy { it.page }.forEach { (p, list) -> byPage[p] = list }
                k += n
                val now = System.nanoTime()
                if (now - last > 100_000_000 || k >= d.pageCount) {
                    last = now
                    ensureActive()
                    publish(query, byPage, from, k >= d.pageCount)
                }
            }
        }
        // Freed once the job is over: after the core's call has returned, or at once if it never began.
        searchJob?.invokeOnCompletion { cancel.close() }
    }

    /** The search under way stops, in the core too (its call in flight returns at its next check). */
    private fun stopSearch() {
        searchJob?.cancel()
        searchCancel?.cancel()
        searchCancel = null
    }

    // The search under way's flag (main thread): Cancel.cancel is safe on one closed already.
    private var searchCancel: Cancel? = null

    private fun publish(query: String, byPage: Array<List<SearchHit>?>, from: Int, done: Boolean) {
        val hits = byPage.flatMap { it ?: emptyList() }
        val keep = _search.value.current.takeIf { it >= 0 && _search.value.hits.isNotEmpty() }
        val current = keep?.let { old -> hits.indexOfFirst { it.page == _search.value.hits[old].page }.takeIf { it >= 0 } }
            ?: hits.indexOfFirst { it.page >= from }.let { if (it < 0 && hits.isNotEmpty()) 0 else it }
        _search.value = Search(query, hits, current, done)
    }

    /** Moves to the next (+1) or previous (-1) match, round the document. */
    /** Makes match [index] the current one. */
    fun jump(index: Int) {
        val s = _search.value
        if (index in s.hits.indices) _search.value = s.copy(current = index)
    }

    /**
     * The words around [hit], one line, cut at word edges (an ellipsis where it was cut); read off the
     * main thread and kept for the rows that ask again.
     */
    suspend fun snippet(hit: SearchHit): Snippet? {
        snippets[hit]?.let { return it }
        val d = doc ?: return null
        return withContext(Dispatchers.IO) {
            val raw = d.snippet(hit, 80) ?: return@withContext null
            fun flat(s: String) = s.replace(Regex("\\s+"), " ")
            val before = flat(raw.before).let { b -> if (b.length >= 80) "…" + b.substring(b.indexOf(' ').coerceAtLeast(0)).trimStart() else b.trimStart() }
            val after = flat(raw.after).let { a -> if (a.length >= 80) a.substring(0, a.lastIndexOf(' ').coerceAtLeast(0)).trimEnd() + "…" else a.trimEnd() }
            Snippet(before, flat(raw.match), after).also { snippets[hit] = it }
        }
    }

    private val snippets = java.util.concurrent.ConcurrentHashMap<SearchHit, Snippet>()

    fun step(by: Int) {
        val s = _search.value
        if (s.hits.isEmpty()) return
        _search.value = s.copy(current = ((max(0, s.current) + by) % s.hits.size + s.hits.size) % s.hits.size)
    }

    fun closeSearch() {
        stopSearch()
        _search.value = Search()
        _replaceNotice.value = null
    }

    /**
     * The current match ([all]: every match) replaced with [with], as the desktop's find bar does, one undo step; then the
     * search again, from the replaced match's page, and what it did said ([replaceNotice]).
     */
    fun replace(all: Boolean, with: String) {
        val s = _search.value
        val q = s.query.trim()
        if (q.isEmpty() || _replacing.value != null) return
        val hit = if (all) null else s.hits.getOrNull(s.current) ?: return
        var done: Edit.Replaced? = null
        _replacing.value = all
        change({ e -> e.replace(q, hit, with).let { (c, r) -> done = r; c } }) { c ->
            _replacing.value = null
            val r = done ?: return@change
            if (c?.ok != true) return@change
            val kinds = mutableListOf<Skipped>()
            for (x in r.refused) {
                val i = kinds.indexOfFirst { it.kind == x.kind }
                if (i < 0) kinds += Skipped(x.kind, 1, listOf(x.page))
                else kinds[i] = kinds[i].let { k -> k.copy(count = k.count + 1, pages = if (x.page in k.pages) k.pages else k.pages + x.page) }
            }
            _replaceNotice.value = ReplaceNotice(System.nanoTime(), r.replaced, r.refused.size, kinds)
            search(s.query, hit?.page ?: s.hits.getOrNull(s.current)?.page ?: 0)
        }
    }

    fun dismissReplace() {
        _replaceNotice.value = null
    }

    fun trim(level: Int) {
        playback.trim(level)
        trim3D?.invoke(level)
        val m = getApplication<Application>().resources.displayMetrics
        pages?.trim(level, m.widthPixels * m.heightPixels * 4 * 2)
        // The core's caches too, once it's loaded (a document is open): off the main thread.
        if (doc == null || level < ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) return
        viewModelScope.launch(Dispatchers.IO) { Document.trim(all = level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL) }
    }

    /** The core's cache budget: a quarter of the app's memory class (64 MB on a 256 MB phone), 48 to 96 MB. */
    private fun coreBudget(app: Application): Long {
        val mb = (app.getSystemService(ActivityManager::class.java).memoryClass / 4).coerceIn(48, 96)
        return mb * 1024L * 1024L
    }

    /** Whether it took a password to open (the system's print preview couldn't read the file). */
    var encrypted = false
        private set

    /** The original file's bytes: from where it is while its grant lasts, else the copy kept of it. */
    fun original(): java.io.InputStream {
        val u = uri ?: throw java.io.FileNotFoundException()
        val app = getApplication<Application>()
        return runCatching { app.contentResolver.openInputStream(u) }.getOrNull() ?: recents.copy(u).inputStream()
    }

    /** Shows [uri] instead of the document showing (a share into the open reader). */
    fun switchTo(uri: Uri) {
        if (uri == this.uri) return
        restart(uri)
    }

    /** Reads the same file again (its bytes changed under it: a reduced copy put in its place). */
    fun reopen(uri: Uri) = restart(uri)

    private fun restart(uri: Uri) {
        savePosition()
        cancelBookWork()
        // The clip playing is the document's: it stops before the document goes.
        playback.close()
        stopSearch()
        // A load still under way is the old document's: it shows nothing (ifCurrent).
        val oldPages = synchronized(loadLock) {
            loads++
            pages.also { pages = null }
        }
        val oldDoc = oldPages?.doc
        scripts.closing()
        scripts = DocumentScripts(this)
        // The Reduce file size sheet was the old document's: its copies go, and one under way is dropped.
        if (_reduce.value != null) dismissReduce()
        val oldEdit = edit
        edit = null
        _edits.value = null
        _annot.value = null
        _certified.value = 0
        _signatureCount.value = 0
        signatureCheckSeq++
        _signatureCheck.value = null
        readOnly = false
        // Everything said about the document before goes with it (a new intent reuses the reader):
        // its notices, alerts, sheet and the pages just scanned in.
        _repaired.value = false
        repairedClosed = false
        readOnlyDismissed = false
        _saveCopy.value = null
        _saveError.value = null
        _closing.value = false
        afterClose = null
        _fit.value = Edit.FIT_SAME
        _fileChanged.value = false
        afterFit = null
        _leaveFailed.value = null
        exportCancel?.cancel()
        _export.value = null
        _exported.value = null
        _added.value = null
        // Back and Forward, a link's question and the full-screen offer were the old document's.
        back.clear()
        forward.clear()
        _remote.value = null
        _jump.value = null
        _offerPresent.value = false
        // The session ends after any change it's making (its own thread); unsaved edits stay journaled.
        oldEdit?.let(::endEdit)
        // The workers stop before the document closes, off the main thread.
        viewModelScope.launch(Dispatchers.IO) {
            oldPages?.close()
            oldDoc?.close()
        }
        if (this.uri != uri) {
            _pageThemeOverride.value = null
        }
        this.uri = uri
        name = null
        tries = 0
        encrypted = false
        offset = 0f
        at = null
        zoom = 1f
        across = 0f
        snippets.clear()
        _search.value = Search()
        _bookJump.value = null
        _outline.value = null
        _hasLayers.value = null
        _hasMedia.value = false
        _layerSnapshot.value = null
        _source.value = null
        _state.value = State.Opening
        load(uri, null)
    }

    /**
     * The other files of a share (SEND_MULTIPLE): into the recent list, each read now, while its
     * grant lasts (its name, its pages, a copy kept unless the grant was persisted).
     */
    fun queue(uris: List<Uri>) {
        if (uris.isEmpty()) return
        val app = getApplication<Application>()
        viewModelScope.launch(Dispatchers.IO) {
            for (u in uris.reversed()) {
                runCatching {
                    // An encrypted file can't be counted without its password: it joins without a page count.
                    val n = app.contentResolver.openFileDescriptor(u, "r")?.use { pfd ->
                        try {
                            Document.open(pfd.fd).use { it.pageCount }
                        } catch (_: NeedsPassword) {
                            0
                        }
                    } ?: return@runCatching
                    val persisted = app.contentResolver.persistedUriPermissions.any { it.uri == u && it.isReadPermission }
                    val (file, size) = fileOf(u)
                    val r = Recent(u, displayName(u), 0, n, System.currentTimeMillis(), file = file, size = size)
                    if (recents.find(r) == null) recents.put(r)
                    // After its recent: the copies kept are the recents' (one copied first was pruned at once).
                    if (!persisted) recents.keepCopy(u)
                }
            }
        }
    }

    /** Opens the same file again (reading it failed: it may work now). */
    fun retry() {
        val u = uri ?: return
        if (_state.value !is State.Failed) return
        _state.value = State.Opening
        load(u, null)
    }

    /** Turns [code]'s built-in format on (saved in prefs, applied to the core), then opens the file again. */
    fun enableFormatAndRetry(code: String) {
        FormatPrefs.setEnabled(getApplication(), code, true)
        retry()
    }

    /** Drops the document from the recent list: it's gone, and another pick replaces it. */
    fun forget() {
        val u = uri ?: return
        viewModelScope.launch(Dispatchers.IO) { recents.remove(u) }
    }

    fun setFitPage(on: Boolean) {
        _fitPage.value = on
        viewModelScope.launch(Dispatchers.IO) { settings.edit { putBoolean(FIT_PAGE, on) } }
    }

    fun setShowNotes(on: Boolean) {
        _showNotes.value = on
        viewModelScope.launch(Dispatchers.IO) { settings.edit { putBoolean(SHOW_NOTES, on) } }
    }

    /** A book text option changed (or Reset): kept under book.* prefs and laid out again at the same place. */
    fun setBookStyle(style: BookStyle) {
        if (style == _bookStyle.value) return
        _bookStyle.value = style
        val app = getApplication<Application>()
        viewModelScope.launch(Dispatchers.IO) { style.save(app) }
        val (pg, top) = where?.invoke() ?: (page to offset)
        reflowTo(style, pg, top)
    }

    fun resetBookStyle() = setBookStyle(BookStyle())

    /** The place a reflow or settled layout moved the pages to was shown. */
    fun bookJumped() {
        _bookJump.value = null
    }

    /**
     * Lays the open reflowable document out again with [style], keeping the reading place through
     * anchorAtJson on the old layout and locateJson on the new one. Off the main thread.
     */
    private fun reflowTo(style: BookStyle, fromPage: Int, fromTop: Float) {
        val p = pages ?: return
        val d = p.doc
        if (!d.isReflowable) return
        cancelBookWork()
        val cancel = Cancel().also { reflowCancel = it }
        val job = viewModelScope.launch(bookOps) {
            var next: Document? = null
            try {
                val anchor = d.anchorAtJson(fromPage, fromTop.takeIf { it > 0f })
                val base = d.reflowOptionsJson() ?: return@launch
                val options = style.optionsJson(base)
                ensureActive()
                val made = try {
                    d.reflow(options, cancel)
                } catch (e: Exception) {
                    if (e !is CancellationException) Log.w(TAG, "reflow: ${e.message}")
                    return@launch
                }
                next = made
                ensureActive()
                val loc = anchor?.let { made.locateJson(it) }
                var swapped = false
                withContext(Dispatchers.Main) {
                    if (pages !== p || p.doc !== d) return@withContext
                    next = null
                    swapDocument(p, made, loc)
                    swapped = true
                }
                if (swapped) settleInBackground(made, p, loc?.first ?: fromPage, loc?.second ?: fromTop)
            } catch (e: CancellationException) {
                // A newer option change or closing the document cancelled this layout.
            } catch (e: Exception) {
                Log.w(TAG, "reflow: ${e.message}")
            } finally {
                next?.close()
                cancel.close()
            }
        }
        reflowJob = job
    }

    /**
     * Lays out every page of [d] in the background when its pagination is provisional, swapping the
     * settled document in at the place being read when done. Off the main thread.
     */
    private fun settleInBackground(d: Document, p: Pages, fallbackPage: Int, fallbackTop: Float) {
        if (!d.isReflowable || !d.isPaginationProvisional) return
        settleCancel?.cancel()
        settleJob?.cancel()
        val cancel = Cancel().also { settleCancel = it }
        val job = viewModelScope.launch(bookOps) {
            var next: Document? = null
            try {
                val got = try {
                    d.settlePagination(cancel)
                } catch (e: Exception) {
                    if (e !is CancellationException) Log.w(TAG, "settle pagination: ${e.message}")
                    return@launch
                }
                val settled = got ?: return@launch
                next = settled
                ensureActive()
                val at = withContext(Dispatchers.Main) {
                    if (pages !== p || p.doc !== d) return@withContext null
                    where?.invoke() ?: (page to offset)
                } ?: return@launch
                val anchor = d.anchorAtJson(at.first.coerceIn(0, max(0, d.pageCount - 1)), at.second.takeIf { it > 0f })
                val loc = anchor?.let { settled.locateJson(it) }
                val placed = loc ?: (at.first to at.second)
                var taken = false
                try {
                    withContext(Dispatchers.Main) {
                        if (pages !== p || p.doc !== d) return@withContext
                        taken = true
                        next = null
                        swapDocument(p, settled, placed)
                    }
                } finally {
                    if (!taken) {
                        next = null
                        settled.close()
                    }
                }
            } catch (e: CancellationException) {
                // Cancelled by a newer layout or closing the document.
            } catch (e: Exception) {
                Log.w(TAG, "settle pagination: ${e.message}")
            } finally {
                next?.close()
                cancel.close()
            }
        }
        settleJob = job
    }

    /** Puts [next] in place of the pages' document, keeping its place [place] and starting its tiles afresh. */
    private fun swapDocument(p: Pages, next: Document, place: Pair<Int, Float?>?) {
        val old = p.doc
        val dirty = List(max(old.pageCount, next.pageCount)) { i -> Dirty(i, true, FloatArray(0)) }
        p.swap(next, dirty)
        p.useSizes(next.pageSizes)
        _outline.value = null
        _hasMedia.value = next.hasMedia()
        rereadLayers()
        val pg = (place?.first ?: page).coerceIn(0, max(0, next.pageCount - 1))
        val top = if (place != null) max(0f, place.second ?: 0f) else max(0f, offset)
        page = pg
        offset = top
        stopSearch()
        val q = _search.value.query
        if (q.isNotBlank()) search(q, pg)
        _docRevision.value++
        _bookJump.value = PagePlace(pg, top)
        onChanged?.invoke()
    }

    /** Cancels any reflow or settling under way (a new document, a newer option, or leaving). */
    private fun cancelBookWork() {
        reflowCancel?.cancel()
        reflowCancel = null
        reflowJob?.cancel()
        reflowJob = null
        settleCancel?.cancel()
        settleCancel = null
        settleJob?.cancel()
        settleJob = null
    }

    /** The built-in format an open failure concerns: from its error message, or the file's name or MIME type. */
    private fun resolveFormat(uri: Uri, name: String?, detail: String): Formats.Format? {
        Formats.errorCode(detail)?.let { code -> Formats.byCode(code) }?.let { return it }
        Formats.byFilename(name)?.let { return it }
        Formats.byFilename(uri.lastPathSegment)?.let { return it }
        val mime = runCatching { getApplication<Application>().contentResolver.getType(uri) }.getOrNull()
        return Formats.byMime(mime)
    }

    /** Re-reads Settings' page theme and the effective app dark mode, keeping this tab's override. */
    fun refreshPageTheme() {
        val app = getApplication<Application>()
        val dark = AppAppearance.isDark(app, (app.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES)
        appDark = dark
        val theme = PageThemePrefs.get(app).resolve(_pageThemeOverride.value, appDark)
        pages?.usePageTheme(theme)
        _pageTheme.value = theme
    }

    /** The screen's effective app dark mode (System/Light/Dark applied to the OS mode). */
    fun setAppDark(dark: Boolean) {
        if (appDark == dark) return
        appDark = dark
        refreshPageTheme()
    }

    /** null uses the global default; a preset is always pinned, even when it matches the current default. */
    fun setPagePreset(preset: PagePreset?) {
        _pageThemeOverride.value = preset
        val app = getApplication<Application>()
        val dark = AppAppearance.isDark(app, (app.resources.configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK) == Configuration.UI_MODE_NIGHT_YES)
        appDark = dark
        val theme = PageThemePrefs.get(app).resolve(preset, appDark)
        pages?.usePageTheme(theme)
        _pageTheme.value = theme
    }

    fun setDim(on: Boolean) {
        _dim.value = on
        viewModelScope.launch(Dispatchers.IO) { settings.edit { putBoolean(DIM, on) } }
    }

    fun savePosition() {
        val u = uri ?: return
        val d = doc ?: return
        // The page the view names (its onPage), before the place below replaces it: at a page's
        // edge the top of the view is still on the page before, and Home says the named one.
        val shown = page
        where?.invoke()?.let { (p, o) ->
            page = p
            offset = o
        }
        val p = page
        val o = offset
        viewModelScope.launch(Recents.IO) {
            recents.find(u)?.let { recents.put(it.copy(page = p, offset = o, shown = shown, pages = d.pageCount, opened = System.currentTimeMillis())) }
        }
    }

    override fun onCleared() {
        scripts.closing()
        cancelBookWork()
        playback.close()
        stopSearch()
        exportCancel?.cancel()
        // Unsaved edits stay journaled for the next time.
        edit?.let(::endEdit)
        // Nothing on screen draws them from here; the workers stop and then the document closes off the main
        // thread (joining a render thread mid-tile, and the document's lock waiting for its renders, held up a
        // tab's close or Back).
        val p = pages ?: return
        pages = null
        thread(name = "close document") {
            p.close()
            p.doc.close()
        }
    }

    // ---- Editing ----
    //
    // The document's edit session (the core's, the desktop's model): begun once the document
    // shows, journaled in the app's own folder as each change is made, so edits a crash, a kill or
    // leaving left unsaved come back the next time; the file is written only when the person saves.
    // Every session call runs on one thread of its own (each may write the journal); a change hands
    // the document as edited to the pages, which draw its new tiles over the old ones.

    private val _edits = MutableStateFlow<EditState?>(null)
    /** The session's state: what undo and redo can do, whether edits are unsaved (null: no session). */
    val edits: StateFlow<EditState?> = _edits

    private val _annot = MutableStateFlow<Annot?>(null)
    /** The annotation selected (a frame on the page, its actions in the bar), or null. */
    val annot: StateFlow<Annot?> = _annot

    private val _saveCopy = MutableStateFlow<String?>(null)
    /** Saving can't write the file where it is: the name to suggest for a copy (the screen asks where). */
    val saveCopy: StateFlow<String?> = _saveCopy

    private val _saveError = MutableStateFlow<String?>(null)
    /** Why the last save failed, until the next one. */
    val saveError: StateFlow<String?> = _saveError

    private var edit: Edit? = null
    private val editor = Dispatchers.IO.limitedParallelism(1)

    // Saving on leaving and ending a session outlive the screen (Back clears the model right after
    // it stops), in order with the changes before them, on the editor's thread.
    private val editScope = CoroutineScope(SupervisorJob() + editor)

    /** The app's own folder of edit journals (never the cache: they're the person's unsaved work). */
    private fun journalDir() = File(getApplication<Application>().filesDir, "journals").apply { mkdirs() }

    /** Whether [uri]'s journal holds unsaved edits and the document's bytes they were made on (Edit.journals: its real count). */
    private fun keptInJournal(uri: Uri): Boolean = runCatching {
        val list = JSONArray(Edit.journals(journalDir().path))
        (0 until list.length()).map(list::getJSONObject).any { it.optString("key") == uri.toString() && it.optInt("edits") > 0 && it.optBoolean("base") }
    }.getOrDefault(false)

    private fun endEdit(e: Edit) {
        editScope.launch { e.close() }
    }
    // Once the file proved read-only (a share from another app): Replace with a reduced copy is off.
    private var readOnly = false

    /** The page view's: what it drew for a change that didn't go through goes; its text selection after one did (it was the old document's). */
    var onEditFailed: (() -> Unit)? = null
    var onChanged: (() -> Unit)? = null
    /** The page view's: pages added, removed or moved (for each page now, the page it was; -1: new), to stay on the page it showed. */
    var onPagesMoved: ((IntArray) -> Unit)? = null
    /** A tablet tab's: the document now lives at another URI (renamed, or a copy saved that the session reads on from), with its name. */
    var onMoved: ((Uri, String) -> Unit)? = null

    // The password goes straight to the session (which keeps its own copy, wiped with it), not kept here.
    private fun beginEditing(d: Document, key: Uri, password: String?, kept: Edit? = null) {
        // Read-only formats have no edit session, journal or change path.
        if (!d.isEditable) {
            kept?.let(::endEdit)
            return
        }
        viewModelScope.launch(editor) {
            val e = kept ?: runCatching { Edit.begin(d, password, journalDir().path, key.toString()) }.getOrNull() ?: return@launch
            // The session is this coroutine's until the main thread takes it: ended here if it never does (another
            // document opened meanwhile, or the model cleared on its way there).
            var taken = false
            try {
                val n = e.recoverable()
                val s = e.state()
                val cert = e.certified()
                val sigCount = e.signatures()
                // The catalog's word on scripts: a few dictionary lookups, no VM.
                val hints = d.scriptHints()
                withContext(Dispatchers.Main) {
                    // Another document opened meanwhile: this session ends unused.
                    if (uri != key || pages?.doc !== d) return@withContext
                    taken = true
                    edit = e
                    // The edits left unsaved last time come back, unsaved, ahead of any change on the
                    // session's thread; then whether the file is still theirs, and only then the open
                    // scripts (the core refuses their changes while the edits wait). Its state is said
                    // once they're back (never clean first: a tab's dot would blink).
                    if (n > 0) {
                        change({ it.recover() }) { c ->
                            if (_edits.value == null) _edits.value = c?.state ?: s
                            checkFit { scripts.begun(hints) }
                        }
                    } else {
                        _edits.value = s
                        if (kept != null) checkFit { scripts.begun(hints) }
                    }
                    waitingScans?.let {
                        waitingScans = null
                        addScans(it)
                    }
                    _certified.value = cert
                    _signatureCount.value = sigCount
                    if (n == 0 && kept == null) scripts.begun(hints)
                }
            } finally {
                if (!taken) e.close()
            }
        }
    }

    /**
     * Runs [f] on the session; a change that went through swaps in the document as edited (its new
     * tiles drawn over the old as they land). [done] hears how it went, on the main thread.
     */
    private fun change(f: (Edit) -> Change?, done: (Change?) -> Unit = {}) {
        val e = edit ?: return done(null)
        _closeUp.value = null
        viewModelScope.launch(editor) {
            val c = runCatching { f(e) }.getOrNull()
            // Pages added, removed or moved: where each came from, for the reading to stay on its page.
            val map = if (c?.changed == true && c.state.pagesMoved) runCatching { e.pageMap() }.getOrNull() else null
            // A change that stopped part way (a restore with an edit that no longer applies) shows what it did.
            val shown = c?.takeIf { it.changed }
            val edited = if (shown != null) e.document() else null
            // The document as edited is this coroutine's until the pages take it: closed here if they never do.
            var taken = false
            try {
                withContext(Dispatchers.Main) {
                    // Another document opened meanwhile: the change was the old session's, and nothing of it shows
                    // on this one (a slow change's document once replaced the new document's pages).
                    if (edit !== e) return@withContext done(null)
                    if (c == null || !c.ok) onEditFailed?.invoke()
                    val p = pages
                    if (shown != null) {
                        _edits.value = shown.state
                        reduceStale()
                    }
                    if (shown != null && edited != null && p != null) {
                        taken = true
                        p.swap(edited, shown.dirty)
                        _hasMedia.value = edited.hasMedia()
                        if (map != null) playback.onPagesMoved(map) else playback.onDocumentChanged(shown.dirty.map { it.page })
                        rereadLayers()
                        if (shown.state.pagesMoved) p.useSizes(edited.pageSizes)
                        onChanged?.invoke()
                        map?.let { onPagesMoved?.invoke(it) }
                    }
                    done(c)
                }
            } finally {
                if (!taken) edited?.close()
            }
        }
    }

    /**
     * Marks the selected text (Edit.HIGHLIGHT, UNDERLINE or STRIKE), then selects what it made (to
     * recolour it): [pick], not while Highlight's tool marks one after another.
     */
    fun mark(kind: Int, style: Style, pick: Boolean = true) {
        val p = pages ?: return
        var made: Annot? = null
        change({ e ->
            p.withSelection { sel -> sel?.let { e.markSelection(it, kind, style) } }
                ?.also { c -> if (c.ok && pick) made = c.dirty.firstOrNull()?.let { d -> e.annots(d.page).lastOrNull { it.kind == kind } } }
        }) { c ->
            if (c != null && c.ok && pick) _annot.value = made
        }
    }

    // ---- Notes ----

    private val _openNote = MutableStateFlow<PageNote?>(null)
    /** The note whose bubble is open (its marker tapped, picked in the Notes tab, or just made). */
    val openNote: StateFlow<PageNote?> = _openNote

    fun openNote(n: PageNote?) {
        _openNote.value = n
    }

    /** Add note on the selection: one highlight carrying the note (as the desktop), its bubble open for the words. */
    fun addNoteOnSelection(style: Style) {
        val p = pages ?: return
        var added: Triple<Int, Int, Long>? = null
        change({ e ->
            p.withSelection { sel -> sel?.let { e.markSelection(it, Edit.HIGHLIGHT, style) } }?.also { c -> if (c.ok) added = e.lastAdded() }
        }) { c ->
            val a = added ?: return@change
            if (c == null || !c.ok) return@change
            viewModelScope.launch(Dispatchers.IO) {
                val n = pages?.doc?.notes(a.first, also = a.second)?.firstOrNull { it.index == a.second } ?: return@launch
                withContext(Dispatchers.Main) { _openNote.value = n }
            }
        }
    }

    /** An edit of note [n], by its id in the session and as it is there. */
    private fun changeNote(n: PageNote, f: (Edit, Long, Annot) -> Change?) = change({ e ->
        val id = e.annotId(n.page, n.index) ?: return@change null
        e.annots(n.page).firstOrNull { it.id == id }?.let { f(e, id, it) }
    })

    fun setNoteWords(n: PageNote, words: String) = changeNote(n) { e, id, a -> e.restyle(n.page, id, Style(a.color[0], a.color[1], a.color[2], a.opacity, a.width), words) }

    fun recolourNote(n: PageNote, rgb: FloatArray, words: String) = changeNote(n) { e, id, a -> e.restyle(n.page, id, Style(rgb[0], rgb[1], rgb[2], a.opacity, a.width), words) }

    fun deleteNote(n: PageNote) {
        _openNote.value = null
        changeNote(n) { e, id, _ -> e.delete(n.page, longArrayOf(id)) }
    }

    /** A sticky note dragged by [dx], [dy] page points. */
    fun moveNote(n: PageNote, dx: Float, dy: Float) = changeNote(n) { e, id, a -> e.move(n.page, id, floatArrayOf(a.rect[0] + dx, a.rect[1] + dy, a.rect[2] + dx, a.rect[3] + dy)) }

    /** Every page's notes as edited now, read off the main thread. */
    suspend fun allNotes(): List<PageNote> = withContext(Dispatchers.IO) {
        val d = pages?.doc ?: return@withContext emptyList()
        (0 until d.pageCount).flatMap { runCatching { d.notes(it) }.getOrDefault(emptyList()) }
    }

    fun addInk(page: Int, points: FloatArray, style: Style) = change({ it.addInk(page, points, intArrayOf(points.size / 3), style) })

    fun addShape(page: Int, kind: Int, x0: Float, y0: Float, x1: Float, y1: Float, style: Style) = change({ it.addShape(page, kind, x0, y0, x1, y1, style) })

    fun addNote(page: Int, x: Float, y: Float, text: String, style: Style) = change({ it.addNote(page, x, y, text, style) })

    /**
     * A text box typed in place, kept (as the desktop's): [text] set in [rect] (its top-left and the
     * width it wraps at; one that [grows] as wide as its text, each as tall as its lines), its size
     * the style's width; a new one ([id] 0) made, or one's text, rectangle, size and colour set, one
     * step to undo; then picked. [done] hears the status (Edit.UNSUPPORTED: a letter no font has).
     */
    fun keepTextBox(page: Int, id: Long, rect: FloatArray, grows: Boolean, text: String, style: Style, done: (Int) -> Unit = {}) {
        var made: Annot? = null
        change({ e ->
            val r = TextBoxSet.of(text, rect, style.width, 0, 0f)?.fitted(rect, grows, style.width) ?: rect
            val c = if (id == 0L) e.addTextBox(page, r[0], r[1], r[2], r[3], text, style) else e.setTextBox(page, id, r, text, style)
            if (c.ok) {
                val kept = if (id == 0L) e.lastAdded()?.third else id
                made = kept?.let { k -> e.annots(page).firstOrNull { it.id == k } }
            }
            c
        }) { c ->
            if (c != null && c.ok) _annot.value = made
            done(c?.status ?: -1)
        }
    }

    /**
     * A picked text box's size or colour from its strip: set again at its width, as tall as its
     * lines (one its text wraps nowhere in growing with it, up to the page's edge), one step to undo.
     */
    fun restyleTextBox(a: Annot, size: Float, rgb: FloatArray) {
        val pageW = pages?.doc?.pageSizes?.getOrNull(a.page)?.width ?: 612f
        changeAnnot(a) { e ->
            val text = a.text.orEmpty()
            val grows = TextBoxSet.of(text, a.rect, a.width, 0, 0f)?.wrapsNowhere == true
            val room = if (grows) floatArrayOf(a.rect[0], a.rect[1], max(pageW - 8f, a.rect[0] + size * 2), a.rect[3]) else a.rect
            val r = TextBoxSet.of(text, room, size, 0, 0f)?.fitted(room, grows, size) ?: a.rect
            e.setTextBox(a.page, a.id, r, text, Style(rgb[0], rgb[1], rgb[2], a.opacity, size))
        }
    }

    /** Annotation [id] of [page] deleted (a text box left empty), one step to undo. */
    fun deleteAnnot(page: Int, id: Long) = change({ it.delete(page, longArrayOf(id)) }) { c -> if (c != null && c.ok && _annot.value?.id == id) _annot.value = null }

    /** Where annotation [a] is in its page's /Annots (what the page under it is drawn without), to [done] on the main thread. */
    fun annotPlace(a: Annot, done: (Int?) -> Unit) {
        val e = edit ?: return done(null)
        viewModelScope.launch(editor) {
            val i = runCatching { e.annotPlace(a.page, a.id) }.getOrNull()
            withContext(Dispatchers.Main) { done(i) }
        }
    }

    /** Turns [pages] by [degrees] clockwise (90, or -90: a quarter turn back), one step to undo. */
    fun rotatePages(pages: List<Int>, degrees: Int) = change({ it.rotatePages(pages.toIntArray(), degrees) })

    /** A blank page after page [after], the size of that page, one step to undo (the reading stays on its page). */
    fun insertBlankPage(after: Int) = change({ it.insertBlankPage(after) })

    /**
     * Every page of the PDF at [uri] after page [after], one step to undo; [password] an encrypted one's. [done]
     * hears the status (Edit.PASSWORD_NEEDED or PASSWORD_WRONG: ask for it), the file's name and, on a failure, why
     * (null: it wasn't tried, the edits kept from before restored first).
     */
    fun insertFile(uri: Uri, after: Int, password: String?, done: (status: Int, name: String, why: String?) -> Unit) {
        val app = getApplication<Application>()
        var why: String? = null
        var name = ""
        change({ e ->
            why = ""
            name = displayName(uri)
            runCatching { app.contentResolver.openFileDescriptor(uri, "r")?.use { e.insertFile(it.fd, password, after + 1) } }
                .onFailure { why = it.message.orEmpty() }.getOrNull()
                ?.also { c -> if (!c.ok) why = Native.lastError() }
        }) { c -> done(c?.status ?: -1, name, why) }
    }

    /** Stamps [text] on [pages] at [place] (Edit.STAMP_*), one step to undo; [done] hears the status (Edit.INVALID_ARGUMENT: a character the stamp's font can't show). */
    fun addStamp(pages: List<Int>, text: String, place: Int, style: Style, done: (Int) -> Unit) =
        change({ it.addStamp(pages.toIntArray(), text, place, style) }) { c -> done(c?.status ?: -1) }

    /** The pages in [order] (today's indices; one left out is removed), one step to undo (the reading follows its page: [onPagesMoved]). */
    fun setPages(order: List<Int>) = change({ it.setPages(order.toIntArray()) })

    /** [pages] as edited, a new document written to [target] (the system's Save dialog's); [done] hears whether it was. */
    fun extractPages(pages: List<Int>, target: Uri, done: (Boolean) -> Unit) {
        val e = edit ?: return done(false)
        val app = getApplication<Application>()
        viewModelScope.launch(editor) {
            val ok = runCatching { app.contentResolver.openFileDescriptor(target, "rwt")?.use { e.extractPages(pages.toIntArray(), it.fd) == 0 } }.getOrNull() == true
            if (!ok) Log.w(TAG, "extract: " + Native.lastError())
            withContext(Dispatchers.Main) { done(ok) }
        }
    }

    /** Sets [run]'s line to [text], one step to undo; [done] hears the status (Edit.UNSUPPORTED: nothing changed). */
    fun setText(run: TextRun, text: String, done: (Int) -> Unit) = change({ it.setText(run, text).first }) { c -> done(c?.status ?: -1) }

    /**
     * What Edit text found at a point: a paragraph opened to type in (its [block], and the page's
     * [blocks] as told), or a line ([run], null: no text there) opened to type in as a paragraph is
     * ([paragraph]; null: it can't be, [cant] says why), [why] its block isn't a paragraph's edit.
     */
    sealed interface TextAt {
        class Para(val block: TextBlock, val paragraph: Paragraph, val blocks: List<TextBlock>) : TextAt
        class Line(val run: TextRun?, val paragraph: Paragraph?, val cant: String, val why: String?) : TextAt
    }

    /**
     * The paragraph under [x], [y] on [page] (its blocks told with [manual]'s splits and joins),
     * opened for typing hinted at [scale] pixels a point; or its line, opened so too ([oneLine], or
     * where the block can't be a paragraph's edit). [done] hears it on the main thread (the
     * paragraph is its to close).
     */
    fun textAt(page: Int, x: Float, y: Float, manual: FloatArray?, scale: Float, oneLine: Boolean, done: (TextAt) -> Unit) {
        val e = edit ?: return done(TextAt.Line(null, null, "", null))
        viewModelScope.launch(editor) {
            val r = runCatching {
                val all = e.textBlocks(page, manual)
                val hit = all.filter { x >= it.rect[0] - 1 && x <= it.rect[2] + 1 && y >= it.rect[1] - 1 && y <= it.rect[3] + 1 }.let { h -> h.firstOrNull { it.editable } ?: h.firstOrNull() }
                val p = if (!oneLine && hit != null && hit.editable) e.openParagraph(hit, scale) else null
                if (p != null && hit != null) return@runCatching TextAt.Para(hit, p, all)
                val run = e.textRuns(page, x, y, x, y).firstOrNull()
                val line = run?.takeIf { it.blocked == null }?.let { e.openRun(it, scale) }
                // The core's reason, read on the thread that asked.
                TextAt.Line(run, line, run?.blocked ?: if (run != null && line == null) Native.lastError() else "", if (oneLine) null else hit?.why)
            }.getOrElse { TextAt.Line(null, null, "", null) }
            withContext(Dispatchers.Main) { done(r) }
        }
    }

    private val _closeUp = MutableStateFlow<Float?>(null)
    /** What the paragraph just set offers: how far up closing the space it left would bring the text below (page points; null: nothing). Any other change ends it. */
    val closeUp: StateFlow<Float?> = _closeUp

    /** Sets [block] to [text], one step to undo; where it grows past the room below, [grow] (Edit.PUSH, OVERLAP, FIT at [fit]). [done] hears the status. */
    fun setParagraph(block: TextBlock, text: String, grow: Int, fit: Float, done: (Int) -> Unit) {
        var by: Float? = null
        change({ e -> e.setParagraph(block, text, grow, fit).also { by = it.second }.first }) { c ->
            if (c?.ok == true) _closeUp.value = by
            done(c?.status ?: -1)
        }
    }

    /** Closes up the space the paragraph just set left, as it offered. */
    fun closeUpNow() {
        if (_closeUp.value != null) change({ it.closeUp() })
    }

    fun dismissCloseUp() {
        _closeUp.value = null
    }

    /** A tap on [page]: selects the annotation there; else lets the one selected go, or (none) calls [miss]. */
    fun tapAnnot(page: Int, x: Float, y: Float, miss: () -> Unit) {
        val e = edit
        if (e == null) return miss()
        viewModelScope.launch(editor) {
            // Annotations this app edits (not a form widget's or a link's); else an image an editor added.
            val a = runCatching { e.hit(page, x, y)?.takeIf { it.kind != 0 } ?: e.imageAt(page, x, y)?.takeIf { it.added }?.picked() }.getOrNull()
            withContext(Dispatchers.Main) {
                when {
                    a != null -> _annot.value = a
                    _annot.value != null -> _annot.value = null
                    else -> miss()
                }
            }
        }
    }

    fun deselect() {
        _annot.value = null
    }

    fun moveAnnot(a: Annot, rect: FloatArray) {
        val sized = abs((rect[2] - rect[0]) - (a.rect[2] - a.rect[0])) > 0.5f || abs((rect[3] - rect[1]) - (a.rect[3] - a.rect[1])) > 0.5f
        when {
            a.kind == Edit.IMAGE -> changeImage(a) { e, image -> e.moveImage(image, inside(rect, image.room)) }
            // A text box made wider or narrower by a corner: set again at that width, as tall as its lines (as the desktop's edges).
            a.kind == Edit.TEXT_BOX && sized && !a.text.isNullOrEmpty() -> changeAnnot(a) { e ->
                val text = a.text.orEmpty()
                val r = TextBoxSet.of(text, rect, a.width, 0, 0f)?.fitted(rect, false, a.width) ?: rect
                e.setTextBox(a.page, a.id, r, text, Style(a.color[0], a.color[1], a.color[2], a.opacity, a.width))
            }
            else -> changeAnnot(a) { it.move(a.page, a.id, rect) }
        }
    }

    /** A long press with no text under it: the image the page draws there, if any, picked (to move or remove). [done] hears whether one was. */
    fun pickImage(page: Int, x: Float, y: Float, done: (Boolean) -> Unit) {
        val e = edit ?: return done(false)
        viewModelScope.launch(editor) {
            val a = runCatching { e.imageAt(page, x, y)?.picked() }.getOrNull()
            withContext(Dispatchers.Main) {
                if (a != null) _annot.value = a
                done(a != null)
            }
        }
    }

    /**
     * A picture from the photo picker on [page], in the middle of what shows of it ([at], page
     * space): [data] a PNG or JPEG file [w] by [h] pixels, at most half the page each way (and no
     * larger than 72 to the inch), picked once it's in.
     */
    fun addImage(page: Int, at: FloatArray?, data: ByteArray, w: Int, h: Int) {
        val size = pages?.doc?.pageSizes?.getOrNull(page) ?: return
        val s = minOf(size.width / 2 / w, size.height / 2 / h, 1f)
        val iw = w * s
        val ih = h * s
        val x = ((at?.get(0) ?: (size.width / 2)) - iw / 2).coerceIn(0f, max(0f, size.width - iw))
        val y = ((at?.get(1) ?: (size.height / 2)) - ih / 2).coerceIn(0f, max(0f, size.height - ih))
        var made: Annot? = null
        change({ e ->
            e.addImage(page, floatArrayOf(x, y, x + iw, y + ih), ByteBuffer.allocateDirect(data.size).put(data).also { it.flip() })
                .also { c -> if (c.ok) made = e.pageImages(page).lastOrNull { it.added }?.picked() }
        }) { c -> if (c != null && c.ok) _annot.value = made }
    }

    /** A change to the picked image, which then shows as it's become (found again by its index). */
    private fun changeImage(a: Annot, f: (Edit, PageImage) -> Change) {
        var now: Annot? = null
        change({ e ->
            val image = e.pageImages(a.page).firstOrNull { it.index == a.id.toInt() } ?: return@change null
            f(e, image).also { c -> if (c.ok) now = e.pageImages(a.page).firstOrNull { it.index == image.index }?.picked() }
        }) { c ->
            if (_annot.value?.id == a.id && _annot.value?.kind == Edit.IMAGE) _annot.value = if (c != null && c.ok) now else a.copyRect()
        }
    }

    fun restyleAnnot(a: Annot, style: Style, text: String?) = changeAnnot(a) { it.restyle(a.page, a.id, style, text) }

    fun deleteAnnot(a: Annot) {
        if (a.kind == Edit.IMAGE) return changeImage(a) { e, image -> e.deleteImage(image) }
        change({ it.delete(a.page, longArrayOf(a.id)) }) { c -> if (c != null && c.ok) _annot.value = null }
    }

    /** A change to the selected annotation, which then shows as it's become. */
    private fun changeAnnot(a: Annot, f: (Edit) -> Change) {
        var now: Annot? = null
        change({ e -> f(e).also { c -> if (c.ok) now = e.annots(a.page).firstOrNull { it.id == a.id } } }) { c ->
            if (_annot.value?.id == a.id) _annot.value = if (c != null && c.ok) now else a.copyRect()
            if (a.turnable) loadStampInfo(_annot.value)
        }
    }

    // ---- Stamps ----
    // The person's stamps (the same library as the desktop's and iOS's, Stamping.kt's sheet), placed
    // in the middle of the page in view and picked; the picked one turned, faded and kept again.

    /** What the picked stamp is now (its angle, opacity, whether it can be kept), read as it's picked. */
    private val _stampInfo = MutableStateFlow<StampInfo?>(null)
    val stampInfo: StateFlow<StampInfo?> = _stampInfo

    /** What a stamp's fields hold: a standard stamp's word ([key] one of [StampLibrary.STANDARD]), the name, today in the app's language. */
    fun stampFill(key: String): Array<String?> {
        val res = getApplication<Application>().resources
        val word = when (key) {
            "approved" -> R.string.stamp_approved
            "rejected" -> R.string.stamp_rejected
            "draft" -> R.string.stamp_draft
            "final" -> R.string.stamp_final
            "confidential" -> R.string.stamp_confidential
            "received" -> R.string.stamp_received
            "reviewed" -> R.string.stamp_reviewed
            "for-comment" -> R.string.stamp_for_comment
            else -> null
        }?.let(res::getString) ?: ""
        return arrayOf(word, Stamping.library(getApplication())?.name ?: "", Stamping.today())
    }

    /** Stamp [key] in the middle of [page], about the desktop's size (words as tall as it sets them, an image at most 140 wide), then picked. */
    fun placeStamp(key: String, page: Int) {
        val lib = Stamping.library(getApplication()) ?: return
        val size = pages?.doc?.pageSizes?.getOrNull(page) ?: return
        val fill = stampFill(key)
        val pic = lib.picture(key, fill, 100) ?: return
        val aspect = pic.width.toFloat() / max(1, pic.height)
        val image = key !in StampLibrary.STANDARD && lib.mine().firstOrNull { it.id == key }?.image == true
        val w = minOf(if (image) 140f else 200f, (if (image) 100f else 46f) * aspect, size.width * 0.9f, size.height * 0.9f * aspect)
        var made: Annot? = null
        change({ e -> e.placeStamp(lib, key, fill, page, size.width / 2, size.height / 2, w).also { c -> if (c.ok) made = e.annots(page).lastOrNull { it.kind == Edit.STAMP } } }) { c ->
            if (c != null && c.ok) {
                _annot.value = made
                loadStampInfo(made)
            }
        }
    }

    /** The picked annotation's stamp state (none when it isn't a stamp placed here). */
    fun loadStampInfo(a: Annot?) {
        val e = edit
        if (a == null || !a.turnable || e == null) {
            _stampInfo.value = null
            return
        }
        viewModelScope.launch(editor) {
            val info = runCatching { e.stampInfo(a.page, a.id) }.getOrNull()
            withContext(Dispatchers.Main) { if (_annot.value?.id == a.id) _stampInfo.value = info }
        }
    }

    /** The picked stamp turned [by] degrees clockwise from where it stands, to a multiple of 15. */
    fun turnStamp(a: Annot, by: Float) {
        val to = Math.round(((_stampInfo.value?.angle ?: 0f) + by) / 15f) * 15f
        changeAnnot(a) { it.turnStamp(a.page, a.id, ((to % 360f) + 360f) % 360f) }
    }

    fun stampOpacity(a: Annot, opacity: Float) = changeAnnot(a) { it.stampOpacity(a.page, a.id, opacity) }

    /** Save to my stamps: [done] hears whether it was kept. */
    fun keepStamp(a: Annot, done: (Boolean) -> Unit) {
        val e = edit ?: return done(false)
        val lib = Stamping.library(getApplication()) ?: return done(false)
        viewModelScope.launch(editor) {
            val ok = runCatching { e.keepStamp(lib, a.page, a.id) == 0 }.getOrDefault(false)
            withContext(Dispatchers.Main) { done(ok) }
        }
    }

    /** A screen reader's action on the picked stamp (PageView.STAMP_ACTIONS: turn right, turn left, left, right, up, down, bigger, smaller, delete). */
    fun stampAction(a: Annot, i: Int) {
        val size = pages?.doc?.pageSizes?.getOrNull(a.page) ?: return
        val r = a.rect
        val (w, h) = (r[2] - r[0]) to (r[3] - r[1])
        val to = when (i) {
            0 -> return turnStamp(a, 15f)
            1 -> return turnStamp(a, -15f)
            2 -> floatArrayOf(r[0] - 10, r[1], r[2] - 10, r[3])
            3 -> floatArrayOf(r[0] + 10, r[1], r[2] + 10, r[3])
            4 -> floatArrayOf(r[0], r[1] - 10, r[2], r[3] - 10)
            5 -> floatArrayOf(r[0], r[1] + 10, r[2], r[3] + 10)
            6, 7 -> {
                val k = if (i == 6) 1.1f else 1 / 1.1f
                val cx = (r[0] + r[2]) / 2
                val cy = (r[1] + r[3]) / 2
                floatArrayOf(cx - w * k / 2, cy - h * k / 2, cx + w * k / 2, cy + h * k / 2)
            }
            else -> return deleteAnnot(a)
        }
        if (to[2] - to[0] > size.width || to[3] - to[1] > size.height) return
        val dx = (-to[0]).coerceAtLeast(0f) - (to[2] - size.width).coerceAtLeast(0f)
        val dy = (-to[1]).coerceAtLeast(0f) - (to[3] - size.height).coerceAtLeast(0f)
        moveAnnot(a, floatArrayOf(to[0] + dx, to[1] + dy, to[2] + dx, to[3] + dy))
    }

    // A fresh object, so the view lets go of where it was dropped.
    private fun Annot.copyRect() = Annot(page, id, kind, abilities, rect.copyOf(), color, opacity, width, text)

    /** An image, picked as an annotation is: framed, moved and resized by its corners (its shape kept) when it can be, removed from its bar. */
    private fun PageImage.picked() = Annot(page, index.toLong(), Edit.IMAGE, if (movable) Edit.MOVABLE or Edit.RESIZABLE else 0, rect, floatArrayOf(0f, 0f, 0f), 1f, 0f, null)

    /** [r] moved (its size kept, as far as it fits) inside [room]: a clip there would cut it off. */
    private fun inside(r: FloatArray, room: FloatArray): FloatArray {
        val w = min(r[2] - r[0], room[2] - room[0])
        val h = min(r[3] - r[1], room[3] - room[1])
        val x = r[0].coerceIn(room[0], room[2] - w)
        val y = r[1].coerceIn(room[1], room[3] - h)
        return floatArrayOf(x, y, x + w, y + h)
    }

    fun undo() {
        scripts.clearError()
        change({ it.undo() }) { _annot.value = null }
    }

    fun redo() {
        scripts.clearError()
        change({ it.redo() }) { _annot.value = null }
    }

    /**
     * Saves into the file where it is (a "rw" descriptor, closed once the core has synced it); a file
     * that can't be written there (another app's, shared for reading) asks for a copy instead.
     * [done] hears whether it was saved, on the main thread. A file that changed since the edits
     * (or is gone) isn't written: the changed file's prompt asks (or Save As), and [done] hears true
     * once the person's choice is done. [over]: Replace, written over the changed file. [refused]: a
     * closing tab's save, told at once that it didn't save (the prompt still asks, the tab shown).
     */
    fun save(quiet: Boolean = false, over: Boolean = false, refused: (() -> Unit)? = null, done: (Boolean) -> Unit = {}) {
        val u = uri
        val e = edit
        if (e == null || u == null) return done(false)
        if (_fit.value == Edit.FIT_MISSING) return refuse(Edit.FIT_MISSING, refused, done)
        // The document's Will Save scripts, their change in this save (on the session's thread ahead of it).
        scripts.willSave()
        editScope.launch {
            val app = getApplication<Application>()
            val pfd = runCatching { app.contentResolver.openFileDescriptor(u, "rw") }.getOrNull()
            if (pfd == null) {
                // Gone since it opened: Save As, as for one that opened from its journal.
                if (runCatching { e.fit() }.getOrNull() == Edit.FIT_MISSING) {
                    withContext(Dispatchers.Main) { refuse(Edit.FIT_MISSING, refused, done) }
                    return@launch
                }
                withContext(Dispatchers.Main) {
                    readOnly = true
                    if (!quiet) _saveCopy.value = FileNames.sanitizeSuggested(name, app.getString(R.string.document))
                    done(false)
                }
                return@launch
            }
            val r = pfd.use { runCatching { if (over) e.saveOver(it.fd) to false else e.save(it.fd) }.getOrNull() }
            val c = r?.first
            val fit = when (c?.status) {
                Edit.STATUS_CHANGED -> Edit.FIT_CHANGED
                Edit.STATUS_GONE -> Edit.FIT_MISSING
                else -> null
            }
            if (fit != null) {
                withContext(Dispatchers.Main) { refuse(fit, refused, done) }
                return@launch
            }
            // The core's reason, read on the thread that saved.
            val error = if (c != null && c.ok) null else Native.lastError().ifEmpty { app.getString(R.string.error_io) }
            if (error != null) Log.w(TAG, "save: status ${c?.status}: $error")
            val saved = if (c != null && c.ok) e.document() else null
            // The recent list's look of the file as saved (its first page may have changed since it opened).
            saved?.let { writeThumbnail(it, u) }
            // The document as saved is this coroutine's until the pages take it: closed here if they never do.
            var taken = false
            try {
                withContext(Dispatchers.Main) {
                    // Another document opened meanwhile: the file was saved, and nothing of it shows on this one.
                    if (edit !== e) return@withContext done(c != null && c.ok)
                    if (c != null && c.ok) {
                        taken = true
                        drawSaved(saved, c)
                        _edits.value = c.state
                        _fit.value = Edit.FIT_SAME
                        if (r.second) _keptText.value = true
                        _saveError.value = null
                        savedScans()
                        scripts.didSave()
                    } else if (!quiet) {
                        _saveError.value = error
                    }
                    done(c != null && c.ok)
                }
            } finally {
                if (!taken) saved?.close()
            }
        }
    }

    // ---- The file changed, moved or deleted under unsaved edits ----

    private val _fit = MutableStateFlow(Edit.FIT_SAME)
    /** Whether the file is still the one the edits are on (Edit.FIT_*): MISSING says so over the pages, and Save goes to Save As. */
    val fit: StateFlow<Int> = _fit

    private val _fileChanged = MutableStateFlow(false)
    /** The file changed since the unsaved edits: the prompt's (Save as Copy, Replace, Discard Edits, Cancel). */
    val fileChanged: StateFlow<Boolean> = _fileChanged
    // What asked (Save, Back's Save): carried on once the person's choice is done.
    private var afterFit: (() -> Unit)? = null

    /**
     * Whether the file is still the one the session's edits are on, asked on the session's thread
     * (it reads the file): as a session opens with edits back from the journal, and for a tab
     * shown again. Changed with edits unsaved: the prompt asks. [checked] once it's known.
     */
    fun checkFit(checked: () -> Unit = {}) {
        val e = edit ?: return checked()
        viewModelScope.launch(editor) {
            val f = runCatching { e.fit() }.getOrDefault(Edit.FIT_SAME)
            withContext(Dispatchers.Main) {
                if (edit === e) {
                    _fit.value = f
                    if (f == Edit.FIT_CHANGED && _edits.value?.unsaved == true) askFit(f, null)
                }
                checked()
            }
        }
    }

    /** The file isn't the edits' any more ([fit]): changed, the prompt; gone, Save As. [then] once it's done. */
    private fun askFit(fit: Int, then: (() -> Unit)?) {
        _fit.value = fit
        afterFit = then
        if (fit == Edit.FIT_CHANGED) _fileChanged.value = true else _saveCopy.value = FileNames.sanitizeSuggested(name, getApplication<Application>().getString(R.string.document))
    }

    // A save the file's fit refused: the prompt (or Save As) asks; [done] hears true once the choice is done, or a
    // closing tab hears at once that it wasn't saved ([refused]).
    private fun refuse(fit: Int, refused: (() -> Unit)?, done: (Boolean) -> Unit) {
        if (refused == null) return askFit(fit) { done(true) }
        askFit(fit, null)
        refused()
    }

    enum class FitAnswer { Copy, Replace, Discard, Cancel }

    /**
     * The changed file's prompt answered: Save as Copy asks where (Save As); Replace writes the
     * edits over the changed file; Discard Edits drops them and shows the file as it is now; Cancel
     * keeps them, journaled. Nothing is written or dropped but by the answer.
     */
    fun answerFit(a: FitAnswer) {
        _fileChanged.value = false
        val then = afterFit
        if (a != FitAnswer.Copy) afterFit = null
        when (a) {
            FitAnswer.Copy -> askSaveCopy()
            FitAnswer.Replace -> save(over = true) { ok -> if (ok) then?.invoke() }
            FitAnswer.Discard -> change({ it.discard() }) { c ->
                if (c != null && c.ok) {
                    _fit.value = Edit.FIT_SAME
                    then?.invoke()
                }
            }
            FitAnswer.Cancel -> Unit
        }
    }

    private val _leaveFailed = MutableStateFlow<Boolean?>(null)
    /** Leaving couldn't save the edits: the alert's, true when the file can't be written where it is. */
    val leaveFailed: StateFlow<Boolean?> = _leaveFailed

    private val _closing = MutableStateFlow(false)
    /** Leaving with unsaved edits: the close prompt's (Save, Don't Save, Cancel), as the desktop's. */
    val closing: StateFlow<Boolean> = _closing
    private var afterClose: (() -> Unit)? = null

    /**
     * Leaving (Back, the bar's arrow) closes the document: [done] leaves at once, or once the close
     * prompt is answered when there are unsaved edits. Nothing else writes the file unasked.
     */
    fun leave(done: () -> Unit) {
        if (_edits.value?.unsaved != true || edit == null) return done()
        afterClose = done
        _closing.value = true
    }

    /**
     * The close prompt's answer: Save (true) saves, then leaves; Don't Save (false) drops the edits
     * and their journal, then leaves; Cancel (null) stays. Either fails staying, the edits journaled.
     */
    fun answerClose(save: Boolean?) {
        _closing.value = false
        val done = afterClose ?: return
        afterClose = null
        when (save) {
            true -> saveAndLeave(done)
            false -> change({ it.discard() }) { c -> if (c != null && c.ok) done() }
            null -> Unit
        }
    }

    /** Saves where the file is, then [done] leaves; a save that fails says so ([leaveFailed]) and stays. */
    fun saveAndLeave(done: () -> Unit) {
        save(quiet = true) { ok ->
            when {
                !ok -> _leaveFailed.value = readOnly
                // Saved as an update to a signed file: said before leaving.
                _keptText.value -> afterKeptText = done
                else -> done()
            }
        }
    }

    private val _keptText = MutableStateFlow(false)
    /** A save appended to a signed file whose text was changed: the text replaced is still in it, which is said. */
    val keptText: StateFlow<Boolean> = _keptText
    private var afterKeptText: (() -> Unit)? = null

    fun dismissKeptText() {
        _keptText.value = false
        afterKeptText?.invoke()
        afterKeptText = null
    }

    fun dismissLeaveFailed() {
        _leaveFailed.value = null
    }

    /**
     * A closing tab's Don't Save: its edits and their journal go, on the session's own thread, so
     * the tab released right after (its model cleared) ends the session only once they have.
     */
    fun dropEdits() {
        val e = edit ?: return
        editScope.launch { e.discard() }
    }

    /** A hidden tab's render caches cut to what it showed, at most [tileBytes] of tiles (0: its previews alone); its document, session and place stay. */
    fun hideCaches(tileBytes: Int) {
        pages?.hide(shown, tileBytes)
    }

    /** Saves the document as edited to [target] (chosen in the system's picker), and reads on from it. */
    fun saveCopyTo(target: Uri) {
        _saveCopy.value = null
        val e = edit ?: return
        viewModelScope.launch(editor) {
            val app = getApplication<Application>()
            val pfd = runCatching { app.contentResolver.openFileDescriptor(target, "rwt") }.getOrNull()
            val c = pfd?.use { runCatching { e.saveAs(it.fd, target.toString()) }.getOrNull() }
            if (c == null || !c.ok) {
                val error = Native.lastError().ifEmpty { app.getString(R.string.error_io) }
                withContext(Dispatchers.Main) { _saveError.value = error }
                return@launch
            }
            val saved = e.document()
            runCatching { app.contentResolver.takePersistableUriPermission(target, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION) }
            val newName = displayName(target)
            val src = runCatching { source(target) }.getOrNull()
            // Its look before its row: the recent list never shows the copy without one.
            saved?.let { writeThumbnail(it, target) }
            val (file, size) = fileOf(target)
            // The document as saved is this coroutine's until the pages take it: closed here if they never do.
            var taken = false
            val current = try {
                withContext(Dispatchers.Main) {
                    // Another document opened meanwhile: the copy is written, and nothing of it shows on this one.
                    if (edit !== e) return@withContext false
                    taken = true
                    // The session goes on from the copy: it's the document now, writable where it is.
                    drawSaved(saved, c)
                    savedScans()
                    val p = pages ?: return@withContext true
                    uri = target
                    name = newName
                    onMoved?.invoke(target, newName)
                    readOnly = false
                    _edits.value = c.state
                    _fit.value = Edit.FIT_SAME
                    _saveError.value = null
                    _state.value = State.Ready(newName, p)
                    _source.value = src
                    afterFit?.invoke()
                    afterFit = null
                    true
                }
            } finally {
                if (!taken) saved?.close()
            }
            if (current) recents.put(Recent(target, newName, page, pages?.doc?.pageCount ?: 0, System.currentTimeMillis(), offset, src?.place, file, size))
        }
    }

    /**
     * Renames the file where it is to [to] (".pdf" added): the session reads on from it, its recent renamed in place;
     * when its URI changed, the journal follows it (edits not saved yet stay unsaved, and come back under the new
     * URI). [done] hears how it went, on the main thread.
     */
    internal fun rename(to: String, done: (Renamed) -> Unit) {
        val u = uri ?: return
        val e = edit
        viewModelScope.launch(Dispatchers.IO) {
            val r = renameFile(getApplication(), u, to)
            if (r is Renamed.Done) recents.rename(u, r.uri, r.name)
            // The journal follows first (in order with the session's changes), then the tab names the new URI.
            if (r is Renamed.Done && r.uri != u && e != null) withContext(editor) { if (e.rekey(r.uri.toString()) != 0) Log.w(TAG, "rename: the journal stays under the old URI: ${Native.lastError()}") }
            val src = (r as? Renamed.Done)?.let { runCatching { source(it.uri) }.getOrNull() }
            withContext(Dispatchers.Main) {
                if (r is Renamed.Done && uri == u) {
                    uri = r.uri
                    name = r.name
                    onMoved?.invoke(r.uri, r.name)
                    pages?.let { _state.value = State.Ready(r.name, it) }
                    if (src != null) _source.value = src
                }
                done(r)
            }
        }
    }

    /** The picker for a copy is up. */
    fun pickCopy() {
        _saveCopy.value = null
    }

    /** The picker closed without a place for the copy. */
    /**
     * After a save the session goes on from the saved file: the pages draw from its document from
     * now on. It looks as the one before (nothing to redraw: the tiles shown stay), which closes
     * once its renders end. A file written whole may number its objects anew: the fields are read
     * again and the annotation picked is let go.
     */
    private fun drawSaved(saved: Document?, c: Change) {
        val p = pages
        if (saved == null || p == null) {
            saved?.close()
            return
        }
        p.swap(saved, c.dirty)
        rereadLayers()
        _annot.value = null
        onChanged?.invoke()
    }

    fun dismissSaveCopy() {
        _saveCopy.value = null
        afterFit = null
    }

    /** Save a copy… in the More menu: the screen asks where. */
    fun askSaveCopy() {
        if (edit != null) _saveCopy.value = FileNames.sanitizeSuggested(name, getApplication<Application>().getString(R.string.document))
    }

    fun dismissSaveError() {
        _saveError.value = null
    }

    // ---- A damaged file ----

    private val _repaired = MutableStateFlow(false)
    /** The file was damaged and is read repaired (the desktop's notice), until the notice is closed. */
    val repaired: StateFlow<Boolean> = _repaired

    private var repairedClosed = false

    /** Asks the core again (cheap): at the start, and as pages are drawn, some repairs being found only then. */
    fun checkRepairs() {
        if (_repaired.value || repairedClosed) return
        if (doc?.repaired() == true) _repaired.value = true
    }

    fun closeRepaired() {
        repairedClosed = true
        _repaired.value = false
    }

    // ---- A read-only document ----

    /** The read-only notice was closed for the open document (a new document shows it again). */
    var readOnlyDismissed by mutableStateOf(false)
        private set

    fun dismissReadOnly() {
        readOnlyDismissed = true
    }

    // ---- Export (Word, Excel) ----
    //
    // The core writes the whole document as it's shown into a new file, unsaved edits and all (the
    // pages' document is the session's as edited after every change, as the desktop's tab is),
    // leaving the original as it is: into the app's cache, to hand to the share sheet, or one picked
    // in Files (written there, and removed again if it fails).

    /** Where an export's file goes: the share sheet, or a file picked in Files. */
    enum class ExportTo { Share, Files }

    /** The Export sheet: the [format] picked (Native.EXPORT_*), where the file under way goes ([running]), and why the last one failed. */
    data class Export(val format: Int = Native.EXPORT_DOCX, val running: ExportTo? = null, val error: String? = null)

    private val _export = MutableStateFlow<Export?>(null)
    /** The Export sheet while it shows. */
    val export: StateFlow<Export?> = _export

    private val _exported = MutableStateFlow<Uri?>(null)
    /** A file written for the share sheet: the screen hands it on, then calls [sharedExport]. */
    val exported: StateFlow<Uri?> = _exported

    @Volatile
    private var exportCancel: Cancel? = null

    /** Export in the More menu. */
    fun askExport() {
        if (doc != null) _export.value = Export()
    }

    /** Convert to PDF… in the More menu: the Export sheet, its PDF format picked. */
    fun askConvertToPdf() {
        val d = doc ?: return
        if (!d.canConvertToPdf) return
        _export.value = Export(format = Native.EXPORT_PDF)
    }

    fun setExportFormat(format: Int) {
        _export.value = _export.value?.takeIf { it.running == null }?.copy(format = format, error = null) ?: return
    }

    /** The file under way stops (its sheet stays). */
    fun cancelExport() {
        exportCancel?.cancel()
    }

    /** The sheet closed: a file under way stops. */
    fun dismissExport() {
        exportCancel?.cancel()
        _export.value = null
    }

    fun sharedExport() {
        _exported.value = null
    }

    /** The exported file's name: the document's, as Word or Excel. */
    fun exportName(format: Int): String {
        val fallback = getApplication<Application>().getString(R.string.document)
        // T10-001: strip bidi/format controls and separators before suggesting or writing export filenames.
        val base = FileNames.sanitizeSuggested(name, fallback)
            .replace(Regex("\\.pdf$", RegexOption.IGNORE_CASE), "")
            .ifBlank { fallback }
        return base + when (format) {
            Native.EXPORT_XLSX -> ".xlsx"
            Native.EXPORT_PDF -> ".pdf"
            else -> ".docx"
        }
    }

    /** Writes the file into the cache for the share sheet ([exported]). */
    fun exportToShare() {
        val app = getApplication<Application>()
        runExport(ExportTo.Share) { format ->
            val dir = File(app.cacheDir, EXPORTS).apply { deleteRecursively(); mkdirs() }
            val file = File(dir, exportName(format))
            Target(ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_WRITE_ONLY or ParcelFileDescriptor.MODE_CREATE or ParcelFileDescriptor.MODE_TRUNCATE),
                done = { FileProvider.getUriForFile(app, app.packageName + SCANS_AUTHORITY, file) }, discard = { file.delete() })
        }
    }

    /** Writes the file into [target], picked in Files. */
    fun exportTo(target: Uri) {
        val app = getApplication<Application>()
        runExport(ExportTo.Files) {
            Target(app.contentResolver.openFileDescriptor(target, "rwt") ?: throw java.io.IOException("can't write $target"),
                done = { null }, discard = { runCatching { DocumentsContract.deleteDocument(app.contentResolver, target) } })
        }
    }

    /** A file open for an export: what [done] hands on once it's written, [discard] when it isn't. */
    private class Target(val pfd: ParcelFileDescriptor, val done: () -> Uri?, val discard: () -> Unit)

    private fun runExport(to: ExportTo, open: (format: Int) -> Target) {
        val e = _export.value?.takeIf { it.running == null } ?: return
        val d = doc ?: return
        val app = getApplication<Application>()
        val cancel = Cancel().also { exportCancel = it }
        _export.value = e.copy(running = to, error = null)
        viewModelScope.launch(Dispatchers.IO) {
            val target = runCatching { open(e.format) }.getOrNull()
            val report = LongArray(9)
            val written = target?.pfd?.use { d.export(e.format, it.fd, cancel, report) } ?: STATUS_IO
            // Excel with no tables found (the report's count): no workbook of paragraphs, it's said instead.
            val status = if (written == STATUS_OK && e.format == Native.EXPORT_XLSX && report[REPORT_TABLES] == 0L) NO_TABLES else written
            // The core's words for what went wrong, read on the thread that saw it.
            val why = if (status == STATUS_IO || status == STATUS_OK) "" else Native.lastError()
            exportCancel = null
            cancel.close()
            val uri = if (status == STATUS_OK) {
                runCatching { target?.done?.invoke() }.getOrNull()
            } else {
                target?.discard?.invoke()
                null
            }
            withContext(Dispatchers.Main) {
                val now = _export.value ?: return@withContext
                when (status) {
                    STATUS_OK -> {
                        _export.value = null
                        uri?.let { _exported.value = it }
                    }
                    STATUS_CANCELLED -> _export.value = now.copy(running = null)
                    STATUS_IO -> _export.value = now.copy(running = null, error = if (e.format == Native.EXPORT_PDF) app.getString(R.string.convert_to_pdf_failed) else app.getString(R.string.export_cant_write))
                    NO_TABLES -> _export.value = now.copy(running = null, error = app.getString(R.string.export_no_tables))
                    else -> _export.value = now.copy(running = null, error = if (e.format == Native.EXPORT_PDF) app.getString(R.string.convert_to_pdf_failed) else app.getString(R.string.export_failed, why.ifEmpty { "$status" }))
                }
            }
        }
    }

    // ---- Reduce file size ----
    //
    // The core writes a smaller copy of the document as edited (unsaved edits and all, checked to
    // open with every page, encrypted as the file is) into the app's cache, so its size can be
    // said before anything is kept: then it goes to the share sheet, to a file picked in Files
    // (SAF), or in the original's place. One copy at a time, off the main thread; the level left
    // behind when another is picked is cancelled rather than run to its end (a big scan's costs
    // battery and memory). Each level's copy is kept while the sheet is open, so going back to one
    // shows it at once. A copy that's still being written when another level is picked, or the
    // sheet closes, can't be stopped mid-write (the core's save runs to its end): the next one
    // waits for it, so there's never more than one in memory. Target size is a fourth choice, the
    // finest copy under a size: each size's copy is kept as a level's is.

    /** A level's copy, once it's made: its sizes (Target size's: the size it was made to fit under, and whether it does), or why there's none. */
    sealed interface Outcome {
        data class Made(val file: File, val reduced: Edit.Reduced, val target: Long = 0, val met: Boolean = true) : Outcome
        data class Failed(val error: String) : Outcome
    }

    /** What a copy is made for: a level, or [REDUCE_TARGET] and the size to fit under (0 for the levels). */
    data class ReducePick(val level: Int, val target: Long)

    /**
     * The Reduce file size sheet: the level picked (Edit.REDUCE_*, or [REDUCE_TARGET] and its [target] in bytes), what
     * each came to, which is being made, whether the document is signed, and whether the original can be written where
     * it is (Replace original… is offered only then).
     */
    @Immutable
    data class Reduce(val level: Int = Edit.REDUCE_LOSSLESS, val target: Long = REDUCE_TARGETS[1], val outcomes: Map<ReducePick, Outcome> = emptyMap(), val running: ReducePick? = null, val signed: Boolean = false, val replaceable: Boolean = false) {
        val pick: ReducePick get() = ReducePick(level, if (level == REDUCE_TARGET) target else 0)
        val outcome: Outcome? get() = outcomes[pick]
        /** The copy to keep: the pick's, when it's smaller than the file (for Target size, even when it's still over). */
        val smaller: File? get() = (outcome as? Outcome.Made)?.takeIf { it.reduced.smaller }?.file
    }

    private val _reduce = MutableStateFlow<Reduce?>(null)
    /** The Reduce file size sheet while it shows. */
    val reduce: StateFlow<Reduce?> = _reduce

    private val _reduced = MutableStateFlow<Uri?>(null)
    /** A reduced copy for the share sheet: the screen hands it on, then calls [sharedReduced]. */
    val reduced: StateFlow<Uri?> = _reduced

    // The copy being written, of whichever sheet: set until its end is heard on the main thread, so
    // the next copy (another level, or a sheet opened again) waits for it.
    private var reduceCancel: Cancel? = null
    // Which sheet is open: a copy the sheet it was for has closed on is dropped.
    private var reduceSheet = 0
    // Bumped by every change shown (main thread): a copy made from the document as it was before one is dropped.
    private var reduceEdits = 0L

    /**
     * The document as edited changed (an edit, an undo, a script's): the sheet's copies were made from it as it was,
     * so they go and the pick's is made again (Replace original… with one would lose the change, its journal
     * discarded with the edits it thinks the copy holds).
     */
    private fun reduceStale() {
        reduceEdits++
        val r = _reduce.value ?: return
        if (r.outcomes.isEmpty() && r.running == null) return
        reduceCancel?.cancel()
        _reduce.value = r.copy(outcomes = emptyMap())
        runReduce()
    }

    /** Reduce file size… in the More menu. */
    fun askReduce() {
        if (edit == null) return
        val u = uri ?: return
        _reduce.value = Reduce()
        val app = getApplication<Application>()
        viewModelScope.launch(editor) {
            val signed = (edit?.signatures() ?: 0) > 0
            val writable = writable(app, u)
            withContext(Dispatchers.Main) {
                _reduce.value = _reduce.value?.copy(signed = signed, replaceable = writable && !readOnly && u == uri)
            }
        }
        runReduce()
    }

    /** Another level picked: its copy, if it isn't made already; the one under way is dropped, and its end starts this one. */
    fun setReduceLevel(level: Int) {
        val r = _reduce.value ?: return
        if (r.level == level) return
        reduceCancel?.cancel()
        _reduce.value = r.copy(level = level)
        runReduce()
    }

    /** Target size's size picked (a preset, or one typed and applied): its copy, as for a level picked. */
    fun setReduceTarget(bytes: Long) {
        val r = _reduce.value ?: return
        if (bytes <= 0 || (r.level == REDUCE_TARGET && r.target == bytes)) return
        reduceCancel?.cancel()
        _reduce.value = r.copy(level = REDUCE_TARGET, target = bytes)
        runReduce()
    }

    /** The copy for the level picked, unless it's made or one is under way (its end starts the next). */
    private fun runReduce() {
        val r = _reduce.value ?: return
        if (r.running != null || reduceCancel != null || r.outcomes.containsKey(r.pick)) return
        val e = edit ?: return
        val app = getApplication<Application>()
        val pick = r.pick
        val sheet = reduceSheet
        val edits = reduceEdits
        _reduce.value = r.copy(running = pick)
        val cancel = Cancel().also { reduceCancel = it }
        viewModelScope.launch(Dispatchers.IO) {
            // Each sheet's own folder: one opened again doesn't write where the last one's are
            // still being deleted.
            val dir = File(File(app.cacheDir, REDUCED), sheet.toString()).apply { mkdirs() }
            val file = File(dir, "${pick.level}-${pick.target}-" + reduceName())
            // By path: the core writes the copy straight to the cache file, instead of holding the
            // whole PDF in memory on its way to a descriptor.
            val made = runCatching {
                if (pick.level == REDUCE_TARGET) e.reduceToTarget(pick.target, file.path, cancel)?.let { Outcome.Made(file, it.reduced, it.targetBytes, it.met) }
                else e.reduce(pick.level, file.path, cancel)?.let { Outcome.Made(file, it) }
            }.getOrNull()
            val status = e.status
            val why = if (made != null) "" else Native.lastError()
            cancel.close()
            if (made == null) file.delete()
            val kept = withContext(Dispatchers.Main) {
                if (reduceCancel === cancel) reduceCancel = null
                val now = _reduce.value?.takeIf { sheet == reduceSheet }
                if (now == null) {
                    // Its sheet closed: the copy goes, and a sheet opened since starts its own.
                    runReduce()
                    return@withContext false
                }
                // Cancelled (another level picked), or made from the document before a change: no
                // outcome for it, so coming back to that level makes it again.
                if (edits != reduceEdits) {
                    file.delete()
                    if (now.running == pick) _reduce.value = now.copy(running = null)
                    runReduce()
                    return@withContext true
                }
                if (made == null && status == STATUS_CANCELLED) {
                    if (now.running == pick) _reduce.value = now.copy(running = null)
                    runReduce()
                    return@withContext true
                }
                val outcome = made ?: Outcome.Failed(app.getString(R.string.reduce_cant, why.ifEmpty { status.toString() }))
                _reduce.value = now.copy(outcomes = now.outcomes + (pick to outcome), running = if (now.running == pick) null else now.running)
                runReduce()
                true
            }
            if (!kept) dir.deleteRecursively()
        }
    }

    /**
     * Whether [u] can be written where it is, asked without opening it for writing (a provider may
     * take a descriptor opened so as a change: MediaStore rescans the file, Drive uploads it): a
     * path that can be written, or a content URI the app may write (another app's file shared for
     * reading may not) whose provider takes writes.
     */
    private fun writable(app: Application, u: Uri): Boolean = runCatching {
        when (u.scheme) {
            "file" -> u.path?.let { File(it).canWrite() } == true
            "content" -> app.checkCallingOrSelfUriPermission(u, Intent.FLAG_GRANT_WRITE_URI_PERMISSION) == PackageManager.PERMISSION_GRANTED &&
                (!DocumentsContract.isDocumentUri(app, u) ||
                    app.contentResolver.query(u, arrayOf(DocumentsContract.Document.COLUMN_FLAGS), null, null, null)?.use { c ->
                        c.moveToFirst() && c.getInt(0) and DocumentsContract.Document.FLAG_SUPPORTS_WRITE != 0
                    } == true)
            else -> false
        }
    }.getOrDefault(false)

    /** The reduced copy's name: the document's, as the desktop names it. */
    fun reduceName(): String {
        val app = getApplication<Application>()
        val fallback = app.getString(R.string.document)
        val base = FileNames.sanitizeSuggested(name, fallback)
            .replace(Regex("\\.pdf$", RegexOption.IGNORE_CASE), "")
            .ifBlank { fallback }
        return app.getString(R.string.reduce_file_name, base)
    }

    // The sheet's copy on its way to the share sheet, a file picked in Files, the original's place.
    private var reduceShare: Job? = null
    private var reduceSave: Job? = null
    private var reduceReplace: Job? = null

    /** The copy for the share sheet ([reduced]). */
    fun shareReduced() {
        val file = _reduce.value?.smaller ?: return
        if (reduceShare?.isActive == true) return
        val app = getApplication<Application>()
        val name = reduceName()
        // Copied off the main thread: a big scan's copy is hundreds of megabytes.
        reduceShare = viewModelScope.launch(Dispatchers.IO) {
            // Shared under its own name, not the level's name in the cache, from a folder of its
            // own that the sheet closing leaves alone (the app it went to may not have read it
            // yet): emptied by the next share, as exports are.
            val uri = runCatching {
                val named = File(File(app.cacheDir, REDUCED_SHARED).apply { deleteRecursively(); mkdirs() }, name)
                file.copyTo(named, overwrite = true)
                FileProvider.getUriForFile(app, app.packageName + SCANS_AUTHORITY, named)
            }.getOrNull()
            withContext(Dispatchers.Main) {
                // The sheet closed meanwhile: nothing goes to the share sheet.
                if (_reduce.value?.smaller != file) return@withContext
                if (uri != null) _reduced.value = uri else _saveError.value = app.getString(R.string.error_io)
            }
        }
    }

    fun sharedReduced() {
        _reduced.value = null
    }

    /** The copy written into [target], picked in Files (SAF). */
    fun saveReducedTo(target: Uri) {
        val file = _reduce.value?.smaller ?: return
        if (reduceSave?.isActive == true) return
        val app = getApplication<Application>()
        reduceSave = viewModelScope.launch(Dispatchers.IO) {
            val ok = runCatching {
                app.contentResolver.openFileDescriptor(target, "rwt")!!.use { pfd ->
                    java.io.FileOutputStream(pfd.fileDescriptor).use { out -> file.inputStream().use { it.copyTo(out) } }
                }
                true
            }.getOrDefault(false)
            withContext(Dispatchers.Main) {
                if (!ok) _saveError.value = app.getString(R.string.error_io)
                else if (_reduce.value?.smaller == file) dismissReduce()
            }
        }
    }

    /**
     * The copy in the original's place: written into the document's own file, then the document is
     * read again from it (its unsaved edits are in the copy, so they go with the journal).
     */
    fun replaceWithReduced() {
        val r = _reduce.value ?: return
        if (readOnly || !r.replaceable) return
        val file = r.smaller ?: return
        val u = uri ?: return
        val e = edit ?: return
        if (reduceReplace?.isActive == true) return
        val app = getApplication<Application>()
        reduceReplace = viewModelScope.launch(editor) {
            val ok = runCatching { overwrite(app, u, file) }.onFailure { Log.w(TAG, "reduce: ${it.message}") }.getOrDefault(false)
            if (!ok) {
                withContext(Dispatchers.Main) { _saveError.value = app.getString(R.string.error_io) }
                return@launch
            }
            // The file is the copy now: the session's edits are in it, so they go with the journal.
            e.discard()
            withContext(Dispatchers.Main) {
                // Another document opened meanwhile (its sheet closed with it): the file is replaced, and the
                // reader stays on the document it shows.
                if (uri != u) return@withContext
                dismissReduce()
                reopen(u)
            }
        }
    }

    /**
     * [u]'s bytes made [copy]'s, so a failure loses nothing: the copy is read first (gone from the cache, or not a
     * PDF: nothing is touched), the original is kept whole in the cache before it's written over ("rwt" empties it
     * the moment it opens), and a write that fails part way puts it back. Whether it was replaced.
     */
    private fun overwrite(app: Application, u: Uri, copy: File): Boolean {
        val r = app.contentResolver
        val head = ByteArray(5)
        val pdf = copy.length() > head.size && copy.inputStream().use { it.read(head) == head.size } && String(head, Charsets.US_ASCII) == "%PDF-"
        if (!pdf) return false
        val original = File(app.cacheDir, REDUCE_ORIGINAL)
        r.openInputStream(u)?.use { input -> original.outputStream().use { input.copyTo(it) } } ?: return false
        // The source is opened before the target: a source that can't be read never empties the file.
        fun write(from: File) = from.inputStream().use { input ->
            (r.openFileDescriptor(u, "rwt") ?: throw java.io.FileNotFoundException(u.toString())).use { pfd ->
                java.io.FileOutputStream(pfd.fileDescriptor).use { out ->
                    input.copyTo(out)
                    runCatching { out.fd.sync() }
                }
            }
        }
        return try {
            write(copy)
            original.delete()
            true
        } catch (e: Exception) {
            Log.w(TAG, "reduce: the original wasn't replaced: ${e.message}")
            // Put back; if even that fails, the original stays in the cache.
            runCatching { write(original) }.onSuccess { original.delete() }.onFailure { Log.w(TAG, "reduce: the original is in the cache at ${original.path}: ${it.message}") }
            false
        }
    }

    /**
     * The sheet closed: the copy under way is stopped (its end, heard in [runReduce], drops it) and
     * the sheet's copies go, once what's being copied from them is (the original's file half
     * written would be lost); one shared stays for the app it went to (see [shareReduced]).
     */
    fun dismissReduce() {
        reduceCancel?.cancel()
        _reduce.value = null
        _reduced.value = null
        val dir = File(File(getApplication<Application>().cacheDir, REDUCED), reduceSheet.toString())
        reduceSheet++
        val copying = listOfNotNull(reduceShare, reduceSave, reduceReplace)
        viewModelScope.launch(Dispatchers.IO) {
            copying.forEach { it.join() }
            dir.deleteRecursively()
        }
    }

    // ---- Forms and signatures ----
    //
    // A page's form fields are read on the session's thread when the page shows and again after
    // each change; filling a field is a change like any other (undone, journaled, saved). A
    // signature is placed in a signature field's rectangle or the middle of the page, then picked.

    private val _certified = MutableStateFlow(0)
    /** 0, or the document's certification level (1: filling breaks it): the pill while a field is filled. */
    val certified: StateFlow<Int> = _certified

    private val _signatureCount = MutableStateFlow(0)
    /** The open document's digital signature count (0: not signed). */
    val signatureCount: StateFlow<Int> = _signatureCount

    /** The open document's signatures being checked, or their reports (null: Signature details is closed). */
    sealed interface SignatureCheck {
        /** Verification is under way. */
        data object Loading : SignatureCheck
        /** Verified reports, as a JSON array (reader.signatures/1). */
        data class Loaded(val json: String) : SignatureCheck
        /** Verification couldn't run. */
        data object Failed : SignatureCheck
    }

    private val _signatureCheck = MutableStateFlow<SignatureCheck?>(null)
    /** The signature check while Signature details shows, or null when it's closed. */
    val signatureCheck: StateFlow<SignatureCheck?> = _signatureCheck
    private var signatureCheckSeq = 0

    /** Verifies the saved document's signatures offline on the editor's thread, for Signature details. */
    fun verifySignatures() {
        val e = edit ?: return
        val seq = ++signatureCheckSeq
        _signatureCheck.value = SignatureCheck.Loading
        viewModelScope.launch(editor) {
            val json = runCatching { e.verifySignaturesJson() }.getOrNull()
            withContext(Dispatchers.Main) {
                if (edit === e && seq == signatureCheckSeq && _signatureCheck.value != null) {
                    _signatureCheck.value = if (json == null) SignatureCheck.Failed else SignatureCheck.Loaded(json)
                }
            }
        }
    }

    fun closeSignatures() {
        signatureCheckSeq++
        _signatureCheck.value = null
    }

    /** The page view's: a page's fields as filled now. */
    var onFields: ((Int, List<Field>) -> Unit)? = null

    /** The screen's: a field's words typed in, put in as the reader goes out of sight. */
    var onLeave: (() -> Unit)? = null

    fun loadFields(page: Int) {
        val e = edit ?: return
        val p = pages ?: return
        if (page !in 0 until p.doc.pageCount) return
        viewModelScope.launch(editor) {
            val list = runCatching { e.formFields(page) }.getOrDefault(emptyList())
            withContext(Dispatchers.Main) {
                if (edit === e) {
                    onFields?.invoke(page, list)
                    scripts.read(list)
                }
            }
        }
    }

    /** A check box turned over, a radio button on: read as it is now (taps faster than the redraw count from there). */
    fun toggleField(f: Field, done: (Change?) -> Unit = {}) = change({ e ->
        val now = e.formFields(f.page).firstOrNull { it.widget == f.widget } ?: f
        when {
            f.kind == Edit.FIELD_RADIO && now.checked -> null
            else -> e.setFieldBool(f.widget, f.kind == Edit.FIELD_RADIO || !now.checked)
        }
    }, done = done)

    /** A text field's words put in: through the document's scripts while they run (which may refuse them), else as typed. */
    fun commitFieldText(f: Field, text: String) {
        scripts.commit(f, text, 1) { taken -> if (taken == null) setFieldText(f, text) }
    }

    // ---- Document scripts (Scripts.kt) ----

    /** The document's scripts (its PDF JavaScript): nothing made or run for a document without them. */
    var scripts by mutableStateOf(DocumentScripts(this))
        private set

    /**
     * Runs [f] on the session's thread, in order with every change and save; [done] on the main thread (null: no session,
     * it failed, or the document changed meanwhile). A result [done] never gets (the document changed, or the model was
     * cleared on its way) goes to [drop], to free what it holds.
     */
    internal fun <T> onSession(f: (Edit) -> T, drop: (T) -> Unit = {}, done: (T?) -> Unit) {
        val e = edit ?: return done(null)
        viewModelScope.launch(editor) {
            val r = runCatching { f(e) }.onFailure { Log.w(TAG, "scripts: ${it.message}") }.getOrNull()
            var taken = false
            try {
                withContext(Dispatchers.Main) {
                    taken = edit === e
                    done(if (taken) r else null)
                }
            } finally {
                if (!taken && r != null) drop(r)
            }
        }
    }

    /** What the scripts changed (one step to undo, made already): [edited], the document as edited now, drawn as a change's is. */
    internal fun showScripted(c: Change, edited: Document?) {
        _edits.value = c.state
        reduceStale()
        val p = pages
        if (edited != null && p != null) {
            p.swap(edited, c.dirty)
            _hasMedia.value = edited.hasMedia()
            playback.onDocumentChanged(c.dirty.map { it.page })
            rereadLayers()
            onChanged?.invoke()
        } else {
            edited?.close()
        }
    }

    /** The document's Will Close scripts, then its VM gone: ahead of the session's end on its thread (the screen may be going). */
    internal fun endScripts() {
        val e = edit ?: return
        editScope.launch { runCatching { e.scriptsEnd() } }
    }

    /** The name a script's dialog goes by when it gives none. */
    internal fun title(): String = name ?: getApplication<Application>().getString(R.string.document)

    /** A scripted document's print job, written to the cache (no form, actions or scripts left): [done] hears the file, or null. */
    fun printCopy(done: (File?) -> Unit) {
        val e = edit ?: return done(null)
        viewModelScope.launch(editor) {
            val dir = File(getApplication<Application>().cacheDir, "print").apply { mkdirs() }
            val file = File(dir, "${java.util.UUID.randomUUID()}.pdf")
            val ok = runCatching { e.printCopy(file.path) == 0 }.getOrDefault(false)
            if (!ok) file.delete()
            withContext(Dispatchers.Main) { done(file.takeIf { ok }) }
        }
    }

    /** A read-only document's print job as a PDF copy, written to the cache: [done] hears the file, or null. */
    fun printPdfCopy(done: (File?) -> Unit) {
        val d = doc ?: return done(null)
        if (d.isPdf || !d.canConvertToPdf) return done(null)
        viewModelScope.launch(Dispatchers.IO) {
            val dir = File(getApplication<Application>().cacheDir, "print").apply { mkdirs() }
            val file = File(dir, "${java.util.UUID.randomUUID()}.pdf")
            val cancel = Cancel()
            val ok = runCatching {
                ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_WRITE_ONLY or ParcelFileDescriptor.MODE_CREATE or ParcelFileDescriptor.MODE_TRUNCATE).use { pfd ->
                    d.export(Native.EXPORT_PDF, pfd.fd, cancel, LongArray(9)) == STATUS_OK
                }
            }.getOrDefault(false)
            cancel.close()
            if (!ok) file.delete()
            withContext(Dispatchers.Main) { done(file.takeIf { ok }) }
        }
    }

    fun setFieldText(f: Field, text: String) = change({ it.setFieldText(f.id, text) })

    fun setFieldChoice(f: Field, indices: IntArray) = change({ it.setFieldChoice(f.id, indices) })

    private val _signatures = MutableStateFlow<List<Signature>?>(null)
    /** The signatures kept on this device (null until first read). */
    val signatures: StateFlow<List<Signature>?> = _signatures
    private val library by lazy { SignatureLibrary(File(getApplication<Application>().filesDir, "signatures")) }

    fun loadSignatures() {
        if (_signatures.value != null) return
        viewModelScope.launch(Dispatchers.IO) { _signatures.value = library.load() }
    }

    /** Scanned pages just added: [count] of them, the first at page index [at]. */
    class Added(val count: Int, val at: Int)

    private val _added = MutableStateFlow<Added?>(null)
    /** The pages just scanned in (the pill over the pages, a few seconds; the view goes to the first), or null. */
    val added: StateFlow<Added?> = _added

    /**
     * Adds the pages of scan draft [id] after the page they were scanned for, each in its mode with
     * its words, as one step to undo; the draft goes once they're in (if they can't go in, it stays,
     * to resume from Home).
     */
    fun addScans(id: String) {
        // The reader made anew (let go while the scanner was up): the pages go in once its session is.
        if (edit == null) {
            waitingScans = id
            return
        }
        val dir = ScanDrafts(getApplication<Application>().filesDir).dir(id)
        var scan: Scan? = null
        var made: Added? = null
        change({ e ->
            Scan.open(dir.path)?.let { s ->
                scan = s
                val at = (ScanTarget.parse(s.target)?.after ?: page) + 1
                made = Added(s.pageCount, at)
                e.insertScan(s, at)
            }
        }) { c ->
            val s = scan
            val a = made
            // The draft stays until the document is saved (reader.h): until then it's what has the pages for certain.
            viewModelScope.launch(Dispatchers.IO) { s?.close() }
            if (c != null && c.ok && a != null) {
                inserted += id
                _added.value = a
                viewModelScope.launch {
                    delay(ADDED_MS)
                    if (_added.value === a) _added.value = null
                }
            } else {
                Log.w(TAG, "scan " + id + ": its pages weren't added: " + Native.lastError())
            }
        }
    }

    /**
     * Scan draft [id]'s pages, handed over with [doc] (a scan for it resumed from Home, which waits for no result):
     * added as [addScans] adds them, once [doc] is the document here, if the draft is one of the app's and for [doc].
     */
    fun addResumedScans(id: String, doc: Uri) {
        // A draft's id is its start time in base 36 (ScanDrafts.create): nothing else names a folder of the app's.
        if (id.isEmpty() || !id.all { it in '0'..'9' || it in 'a'..'z' }) return
        val dir = ScanDrafts(getApplication<Application>().filesDir).dir(id)
        viewModelScope.launch(Dispatchers.IO) {
            val forDoc = dir.isDirectory && Scan.open(dir.path)?.use { ScanTarget.parse(it.target)?.uri } == doc.toString()
            if (forDoc) withContext(Dispatchers.Main) { if (uri == doc) addScans(id) }
        }
    }

    /** A draft handed back before the edit session began (addScans). */
    private var waitingScans: String? = null

    /** Drafts whose pages went into the document, kept until it's saved (then they go). */
    private val inserted = mutableListOf<String>()

    /** After a save: the drafts inserted before it go (their pages are in the file now). */
    private fun savedScans() {
        if (inserted.isEmpty()) return
        val ids = inserted.toList()
        inserted.clear()
        val drafts = ScanDrafts(getApplication<Application>().filesDir)
        viewModelScope.launch(Dispatchers.IO) { ids.forEach { id -> Scan.open(drafts.dir(id).path)?.discard() } }
    }

    /** The pill's Undo: the pages just added go (the one step they were). */
    fun undoScans() {
        _added.value = null
        undo()
    }

    /** Keeps [s] for next time, then places it. */
    fun keepSignature(s: Signature, page: Int, rect: FloatArray?, at: FloatArray?) {
        _signatures.value = (_signatures.value.orEmpty()) + s
        viewModelScope.launch(Dispatchers.IO) { runCatching { library.add(s) }.onFailure { Log.w(TAG, "can't keep the signature: ${it.message}") } }
        sign(s, page, rect, at)
    }

    fun forgetSignature(s: Signature) {
        _signatures.value = _signatures.value.orEmpty().filter { it.id != s.id }
        viewModelScope.launch(Dispatchers.IO) { library.remove(s.id) }
    }

    // The typed signatures' face (the desktop's), read once.
    private var signatureFont: ByteBuffer? = null

    private fun font(): ByteBuffer = signatureFont ?: getApplication<Application>().assets.open(SIGNATURE_FONT).use { it.readBytes() }.let { b ->
        ByteBuffer.allocateDirect(b.size).put(b).also { it.flip(); signatureFont = it }
    }

    /**
     * Places [s] on [page]: in [rect] (a signature field's), else as high as a line (the desktop's
     * size: 36 points high, at most 220 wide, its aspect kept) centred on [at] (the middle of what
     * shows of the page; else the page's), within the page; then picks it.
     */
    fun sign(s: Signature, page: Int, rect: FloatArray?, at: FloatArray?) {
        val size = pages?.doc?.pageSizes?.getOrNull(page) ?: return
        val x = ((at?.get(0) ?: (size.width / 2)) - SIGN_W / 2).coerceIn(0f, max(0f, size.width - SIGN_W))
        val y = ((at?.get(1) ?: (size.height / 2)) - SIGN_H / 2).coerceIn(0f, max(0f, size.height - SIGN_H))
        val box = rect ?: floatArrayOf(x, y, x + SIGN_W, y + SIGN_H)
        var made: Annot? = null
        change({ e ->
            val ink = Style(Color.red(s.color) / 255f, Color.green(s.color) / 255f, Color.blue(s.color) / 255f, 1f, Signature.STROKE)
            when (s.kind) {
                Signature.DRAW -> {
                    val n = s.strokes.sumOf { it.size / 2 }
                    val points = FloatArray(n * 3)
                    var k = 0
                    for (st in s.strokes) for (j in 0 until st.size / 2) {
                        points[k++] = st[j * 2]
                        points[k++] = st[j * 2 + 1]
                        points[k++] = 1f
                    }
                    e.addSignatureInk(page, box, points, IntArray(s.strokes.size) { s.strokes[it].size / 2 }, ink)
                }
                Signature.TYPE -> e.addSignatureText(page, box, s.text, font(), ink)
                else -> {
                    val b = s.image ?: return@change null
                    e.addSignatureImage(page, box, ByteBuffer.allocateDirect(b.size).put(b).also { it.flip() })
                }
            }.also { c -> if (c.ok) made = e.annots(page).lastOrNull { it.kind == Edit.SIGNATURE } }
        }) { c -> if (c != null && c.ok) _annot.value = made }
    }

    private companion object {
        /** The typed signatures' face: the desktop's (apps/desktop/assets), packed in by the build. */
        const val SIGNATURE_FONT = "DancingScript.ttf"

        /** A signature placed in the middle of a page: 36 points high, at most 220 wide (the desktop's). */
        const val SIGN_W = 220f
        const val SIGN_H = 36f

        /** The recent list's thumbnail width (HomeActivity's row). */
        const val THUMB_DP = 44

        /** The Pages sheet's thumbnails: the grid's narrowest cell (ReaderScreen's Thumbnails). */
        const val THUMB_GRID_DP = 104

        /** How long the pill after scanned pages were added stays. */
        const val ADDED_MS = 6000L
        const val DIM = "dim"
        const val SHOW_NOTES = "show-notes"
        const val STATUS_OK = 0 // READER_STATUS_OK
        const val STATUS_IO = 2 // READER_STATUS_IO
        const val STATUS_CANCELLED = 6 // READER_STATUS_CANCELLED

        /** The cache's folder for exported files on their way to the share sheet (shared by the scans provider). */
        const val EXPORTS = "exports"

        /** The cache's folder for reduced copies, a folder for each sheet, until it closes. */
        const val REDUCED = "reduced"

        /** The cache's folder for a reduced copy on its way to the share sheet, until the next (shared by the scans provider). */
        const val REDUCED_SHARED = "reduced-shared"

        /** The original, kept in the cache while a reduced copy is written in its place (put back if that fails). */
        const val REDUCE_ORIGINAL = "reduce-original.pdf"

        /** Native.export's report: where its count of tables is. */
        const val REPORT_TABLES = 1

        /** An export's outcome that isn't the core's: Excel found no tables (its file not kept). */
        const val NO_TABLES = -1
        const val STATUS_INVALID = 3 // READER_STATUS_INVALID_PDF
        const val STATUS_TRUNCATED = 12 // READER_STATUS_TRUNCATED
        const val STATUS_DRM_PROTECTED = 16 // READER_STATUS_DRM_PROTECTED
        const val STATUS_INVALID_DOCUMENT = 17 // READER_STATUS_INVALID_DOCUMENT
        const val STATUS_FORMAT_DISABLED = 18 // READER_STATUS_FORMAT_DISABLED
        const val FIT_PAGE = "fit_page"

        /** A full-screen document's notice closed (the key's prefix; the document's URI hashed after it). */
        const val PRESENT_CLOSED = "present-closed-"

        /** Link jumps Back remembers. */
        const val HISTORY = 64
        const val STORAGE = "com.android.externalstorage.documents"

        /** The downloads list's documents provider. */
        const val DOWNLOADS = "com.android.providers.downloads.documents"
        const val TAG = "reader"
        /** Pages a search call covers: enough to keep the core busy, few enough to show hits as they come. */
        const val CHUNK = 8
    }
}

/** The provider's name for the file; once its grant has gone, the name the recent list kept. */
internal fun displayName(app: Application, recents: Recents, uri: Uri): String {
    val fallback = app.getString(R.string.document)
    val raw = runCatching {
        app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
            if (c.moveToFirst()) c.getString(0) else null
        }
    }.getOrNull() ?: recents.find(uri)?.name ?: uri.lastPathSegment
    // T10-001: strip Unicode bidi/format controls and separators from provider DISPLAY_NAMEs at
    // ingress so attacker-controlled names cannot spoof extensions in save/export suggestions.
    return FileNames.sanitizeSuggested(raw, fallback)
}
