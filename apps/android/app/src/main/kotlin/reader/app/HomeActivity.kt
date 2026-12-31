package reader.app

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.BitmapFactory
import android.net.Uri
import android.os.Bundle
import android.provider.MediaStore
import android.provider.Settings
import android.text.format.DateUtils
import android.view.HapticFeedbackConstants
import android.view.KeyEvent
import android.view.accessibility.AccessibilityManager
import androidx.activity.ComponentActivity
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.foundation.BorderStroke
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.isImeVisible
import androidx.compose.foundation.layout.navigationBars
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBars
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.graphics.luminance
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.platform.LocalResources
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.platform.LocalWindowInfo
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.CollectionInfo
import androidx.compose.ui.semantics.CollectionItemInfo
import androidx.compose.ui.semantics.CustomAccessibilityAction
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.collectionInfo
import androidx.compose.ui.semantics.collectionItemInfo
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.customActions
import androidx.compose.ui.semantics.heading
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.paneTitle
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import androidx.core.content.FileProvider
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.lifecycle.compose.LifecycleResumeEffect
import java.io.File
import kotlin.math.roundToInt
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.LocalTokens
import reader.app.ui.MainButton
import reader.app.ui.Menu
import reader.app.ui.NeutralButton
import reader.app.ui.ReaderTheme
import reader.app.ui.tabularDigits

/**
 * Home: what was read lately and where it stopped, a scan in progress, the Scans folder, and Open
 * and Scan (direction A, "Quiet": Rune's look, the one main action in the contrast fill). With
 * nothing yet, it says so and offers Open a PDF, Scan a document and Try a sample.
 */
class HomeActivity : ComponentActivity() {
    // Ctrl+F (a keyboard): All PDFs, its search box focused.
    override fun onKeyShortcut(keyCode: Int, event: KeyEvent): Boolean {
        if (keyCode == KeyEvent.KEYCODE_F && event.isCtrlPressed) {
            findShortcut.intValue++
            return true
        }
        return super.onKeyShortcut(keyCode, event)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        Feedback.warm(this)
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        setContent { ReaderTheme { Home() } }
    }
}

/** Ctrl+F pressed (how many times): All PDFs and its search. */
private val findShortcut = mutableIntStateOf(0)

/** What Home shows once read (off the main thread). */
private class Shown(
    val recents: List<Recent>,
    val drafts: List<Pair<ScanDraft, ImageBitmap?>>,
    val scans: List<ScanEntry>,
    /** Whether to offer making the app the one that opens PDFs: not when it already is, or the line was closed. */
    val offerDefault: Boolean,
)

@Composable
private fun Home() {
    val context = LocalContext.current
    val t = LocalTokens.current
    val recents = remember { Recents(context.applicationContext) }
    val drafts = remember { ScanDrafts(context.filesDir) }
    val scope = rememberCoroutineScope()
    var shown by remember { mutableStateOf<Shown?>(null) }
    var thumbs by remember { mutableStateOf<Map<Uri, ImageBitmap>>(emptyMap()) }

    // Read again whenever Home shows: reading a document moves it to the top, a scan adds one.
    LifecycleResumeEffect(Unit) {
        val job = scope.launch {
            val l = withContext(Recents.IO) { recents.list() }
            val s = withContext(Dispatchers.IO) {
                val d = drafts.list().map { d -> d to runCatching { drafts.look(d, DRAFT_THUMB)?.asImageBitmap() }.getOrNull() }
                val scans = Scans.list(context)
                val closed = Prefs.prefs(context, Prefs.APP).getBoolean(Prefs.DEFAULT_OFFER_CLOSED, false)
                Shown(l, d, scans, !closed && PdfReader.now(context) != PdfReader.This)
            }
            shown = s
            thumbs = withContext(Dispatchers.IO) {
                l.mapNotNull { r -> recents.thumbnail(r.uri).takeIf { it.exists() }?.let { f -> BitmapFactory.decodeFile(f.path)?.let { r.uri to it.asImageBitmap() } } }.toMap()
            }
        }
        onPauseOrDispose { job.cancel() }
    }

    fun read(uri: Uri) {
        val intent = Intent(context, ReaderActivity::class.java).setData(uri)
        // Passing on a grant we no longer hold (another app's, gone with its activity) throws; the
        // reader then opens the copy it kept.
        val held = context.checkCallingOrSelfUriPermission(uri, Intent.FLAG_GRANT_READ_URI_PERMISSION) == PackageManager.PERMISSION_GRANTED
        if (held) intent.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(intent)
    }

    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        if (uri != null) {
            // Kept across restarts, so the recent list can open it again.
            keepAccess(context.contentResolver, uri)
            read(uri)
        }
    }
    val open = { pick.launch(FileNames.openDocumentMimeTypes()) }
    val scan = { context.startActivity(ScanActivity.intent(context)) }
    val settings = { context.startActivity(Intent(context, SettingsActivity::class.java)) }
    val sample: () -> Unit = { scope.launch { read(withContext(Dispatchers.IO) { sampleCopy(context) }) } }

    // Recents (0), Scans (1) or All PDFs (2), each filtered by the search above them (by name, in memory); Ctrl+F focuses it.
    var tab by rememberSaveable { mutableIntStateOf(0) }
    var query by rememberSaveable { mutableStateOf("") }
    val searchFocus = remember { FocusRequester() }
    val find = findShortcut.intValue
    LaunchedEffect(find) { if (find > 0) runCatching { searchFocus.requestFocus() } }
    val q = query.trim()
    fun matches(name: String) = q.isEmpty() || name.contains(q, ignoreCase = true)

    var swiped by remember { mutableStateOf<Uri?>(null) }
    // The recent just removed and where it was, while its pill can put it back.
    var removed by remember { mutableStateOf<Pair<Recent, Int>?>(null) }
    val undo = {
        removed?.let { (r, i) ->
            removed = null
            shown = shown?.let { s -> Shown(s.recents.toMutableList().apply { add(i.coerceIn(0, size), r) }, s.drafts, s.scans, s.offerDefault) }
            scope.launch(Dispatchers.IO) { recents.restore(r, i) }
        }
        Unit
    }
    // Its pill gone (its time up): the recent's look and copy go too, unless it was put back.
    val gone = {
        removed?.let { (r, _) -> scope.launch(Dispatchers.IO) { recents.forgetHidden(r.uri) } }
        removed = null
    }
    // The scan deleted: out of every list at once, its file deleted only once its pill runs out or another removal
    // replaces the pill (Undo: as it was; the app killed meanwhile: nothing deleted). Where Android asks first (another
    // install's file), it asks once; refused, the scan's back.
    var deleted by remember { mutableStateOf<ScanEntry?>(null) }
    fun refreshScans() = scope.launch {
        val l = withContext(Dispatchers.IO) { Scans.list(context) }
        shown = shown?.let { s -> Shown(s.recents, s.drafts, l, s.offerDefault) }
    }
    fun deletedFile(uri: Uri) = scope.launch {
        withContext(Dispatchers.IO) { recents.remove(uri) }
        val l = withContext(Dispatchers.IO) { Scans.list(context) }
        shown = shown?.let { s -> Shown(s.recents.filterNot { sameFile(it.uri, uri) }, s.drafts, l, s.offerDefault) }
    }
    var asking by remember { mutableStateOf<Uri?>(null) }
    val consent = rememberLauncherForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) { result ->
        val u = asking
        asking = null
        if (u != null) if (result.resultCode == Activity.RESULT_OK) deletedFile(u) else refreshScans()
    }
    val commitDelete = {
        deleted?.let { f ->
            deleted = null
            scope.launch {
                when (val done = withContext(Dispatchers.IO) { deleteScan(context, f.uri) }) {
                    is ScanDeleted.Done -> deletedFile(f.uri)
                    is ScanDeleted.Ask -> {
                        asking = f.uri
                        consent.launch(IntentSenderRequest.Builder(done.sender).build())
                    }
                    ScanDeleted.Failed -> refreshScans()
                }
            }
        }
        Unit
    }
    val deleteScanRow = { f: ScanEntry ->
        swiped = null
        // Another pill's removal is final now: one pill at a time.
        commitDelete()
        gone()
        deleted = f
    }
    fun hidden(uri: Uri) = deleted?.let { sameFile(it.uri, uri) } == true

    // The recent whose Remove a swipe uncovered (one at a time), and the one being renamed (its name said wrong, or it can't be).
    var renaming by remember { mutableStateOf<Recent?>(null) }
    var renameError by remember { mutableStateOf<String?>(null) }
    var cantRename by remember { mutableStateOf<Recent?>(null) }
    val resources = LocalResources.current
    renaming?.let { r ->
        NameDialog(stringResource(R.string.rename_title), r.name, stringResource(R.string.rename_title), renameError, onDismiss = { renaming = null; renameError = null }) { to ->
            scope.launch {
                when (val done = withContext(Dispatchers.IO) { renameFile(context, r.uri, to).also { if (it is Renamed.Done) recents.rename(r.uri, it.uri, it.name) } }) {
                    is Renamed.Done -> {
                        renaming = null
                        renameError = null
                        shown = shown?.let { s -> Shown(s.recents.map { if (it.uri == r.uri) it.copy(uri = done.uri, name = done.name) else it }, s.drafts, withContext(Dispatchers.IO) { Scans.list(context) }, s.offerDefault) }
                        if (done.uri != r.uri) thumbs[r.uri]?.let { thumbs = thumbs + (done.uri to it) }
                    }
                    Renamed.Taken -> renameError = resources.getString(R.string.name_taken, FileNames.pdf(to))
                    Renamed.Cant -> {
                        renaming = null
                        cantRename = r
                    }
                }
            }
        }
    }
    // Save a copy, where the file can't be renamed: the picker suggests its name; the copy is a recent of its own.
    val copyTo = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/pdf")) { target ->
        val from = cantRename
        cantRename = null
        if (target != null && from != null) scope.launch(Dispatchers.IO) {
            val ok = runCatching { context.contentResolver.openInputStream(from.uri)?.use { input -> context.contentResolver.openOutputStream(target, "wt")?.use { input.copyTo(it) } } != null }.getOrDefault(false)
            if (ok) {
                keepAccess(context.contentResolver, target)
                withContext(Dispatchers.Main) { read(target) }
            }
        }
    }

    /** [uri] to hand to another app while the app may read it; else null (nothing to share). */
    fun shareable(uri: Uri): Uri? = uri.takeIf { u ->
        context.checkCallingOrSelfUriPermission(u, Intent.FLAG_GRANT_READ_URI_PERMISSION) == PackageManager.PERMISSION_GRANTED ||
            (u.authority == MediaStore.AUTHORITY && shown?.scans?.any { it.uri == u } == true)
    }

    fun share(uri: Uri) {
        val send = Intent(Intent.ACTION_SEND).setType("application/pdf").putExtra(Intent.EXTRA_STREAM, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        context.startActivity(Intent.createChooser(send, null))
    }
    // Save a copy offered where the file can be read to copy; else nothing to choose: the error pill over the list says so.
    cantRename?.let { r -> shareable(r.uri)?.let { CantRenameDialog(onCopy = { copyTo.launch(FileNames.pdf(FileNames.sanitizeSuggested(r.name, resources.getString(R.string.document)))) }) { cantRename = null } } }

    val s = shown
    val any = s != null && (s.recents.isNotEmpty() || s.drafts.isNotEmpty() || s.scans.isNotEmpty())
    // A tablet (or a phone on its side, 600 dp and wider): a readable column, Open and Scan in the top bar.
    val wide = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.width.toDp() } >= 600.dp
    // Large text puts the bottom bar's buttons one above the other: the list keeps clear of it.
    val stacked = LocalDensity.current.fontScale > 1.3f
    val clear = if (wide) 24.dp else if (stacked) 200.dp else 96.dp
    Box(Modifier.fillMaxSize().background(t.bgBase)) {
        val name = stringResource(R.string.app_name)
        // Wide, the search, the tabs and the lists in one column, their left edges lined up (the lists alone were
        // centred under a search and tabs across the whole window).
        Column(Modifier.align(Alignment.TopCenter).then(if (wide) Modifier.widthIn(max = COLUMN) else Modifier).fillMaxSize().windowInsetsPadding(WindowInsets.statusBars).semantics { paneTitle = name }) {
            // The search where the title was, Settings beside it; the app's name stays the screen's
            // (its window title, and the pane's for TalkBack), unshown.
            Row(Modifier.fillMaxWidth().heightIn(min = 64.dp).padding(start = 16.dp, end = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                SearchField(query, searchFocus, Modifier.weight(1f).padding(end = 4.dp)) { query = it }
                if (wide && any) {
                    // As tall as the search beside them (an outlined field's 56).
                    NeutralButton(stringResource(R.string.scan_document), scan, Modifier.heightIn(min = 56.dp), icon = R.drawable.ic_scan)
                    Spacer(Modifier.width(8.dp))
                    MainButton(stringResource(R.string.open_a_pdf), open, Modifier.heightIn(min = 56.dp), icon = R.drawable.ic_plus)
                    Spacer(Modifier.width(4.dp))
                }
                IconButton(onClick = settings) { Icon(painterResource(R.drawable.ic_settings), stringResource(R.string.settings), Modifier.size(22.dp), tint = t.icon) }
            }
            Tabs(tab) { tab = it }
            when {
                tab == 2 -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    Box(Modifier.widthIn(max = COLUMN)) { AllPdfsTab(clear, query, deleted?.uri) { read(it) } }
                }
                s == null -> Unit
                tab == 1 -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    // The scans (newest first), as recents' rows: Rename, Share and Delete (a swipe uncovers it too).
                    val scans = s.scans.filter { matches(it.name) && !hidden(it.uri) }
                    when {
                        s.scans.none { !hidden(it.uri) } -> EmptyBlock(Modifier.fillMaxHeight().padding(bottom = if (any) clear else 0.dp)) {
                            Text(stringResource(R.string.scans_empty), style = MaterialTheme.typography.bodyLarge, color = t.text, textAlign = TextAlign.Center)
                            // Scan a document is in the bar below (or the top bar) once there's anything; with nothing, here.
                            if (!any) {
                                Spacer(Modifier.height(24.dp))
                                NeutralButton(stringResource(R.string.scan_document), scan, Modifier.fillMaxWidth(), icon = R.drawable.ic_scan)
                            }
                        }
                        scans.isEmpty() -> NoMatch(q)
                        else -> LazyColumn(Modifier.widthIn(max = COLUMN).fillMaxSize(), contentPadding = PaddingValues(bottom = clear)) {
                            items(scans, key = { "file:" + it.uri }) { f ->
                                val r = s.recents.firstOrNull { it.uri == f.uri } ?: Recent(f.uri, f.name, 0, 0, f.modified)
                                Row(r, thumbs[f.uri], swiped == f.uri, onSwiped = { swiped = if (it) f.uri else null }, onOpen = { if (swiped != null) swiped = null else read(f.uri) }, onShare = shareable(f.uri)?.let { u -> { share(u) } }, onRename = {
                                    renameError = null
                                    renaming = r
                                }, onRemove = { deleteScanRow(f) }, deletes = true)
                            }
                        }
                    }
                    if (s.scans.isNotEmpty()) AnnounceCount(query, scans.size)
                }
                !any -> FirstRun(s.offerDefault, open, scan, sample, onSetUp = settings, onCloseOffer = {
                    shown = Shown(s.recents, s.drafts, s.scans, false)
                    scope.launch(Dispatchers.IO) { Prefs.prefs(context, Prefs.APP).edit { putBoolean(Prefs.DEFAULT_OFFER_CLOSED, true) } }
                })
                else -> Box(Modifier.fillMaxSize(), contentAlignment = Alignment.TopCenter) {
                    val shownRecents = s.recents.filter { matches(it.name) && !hidden(it.uri) }
                    // A draft that wasn't there (a scan closed before its pages went anywhere): the list
                    // goes to the top, its card in full view. Left where it was, the list keeps its first
                    // row in place and the new card above it comes in half hidden or out of sight.
                    val list = rememberLazyListState()
                    val ids = s.drafts.map { it.first.id }.toSet()
                    var known by remember { mutableStateOf(ids) }
                    LaunchedEffect(ids) {
                        if ((ids - known).isNotEmpty()) list.scrollToItem(0)
                        known = ids
                    }
                    // Scrolling closes a recent's uncovered Remove.
                    LaunchedEffect(list.isScrollInProgress) { if (list.isScrollInProgress) swiped = null }
                    LazyColumn(Modifier.widthIn(max = COLUMN).fillMaxSize(), state = list, contentPadding = PaddingValues(bottom = clear)) {
                        // A scan in progress has no name to match: shown while nothing is searched.
                        if (q.isEmpty()) items(s.drafts, key = { "scan:" + it.first.id }) { (d, thumb) ->
                            ResumeCard(d, thumb, wide, onResume = { context.startActivity(ScanActivity.resume(context, d.id)) }, onDiscard = {
                                shown = Shown(s.recents, s.drafts.filterNot { it.first.id == d.id }, s.scans, s.offerDefault)
                                scope.launch(Dispatchers.IO) { drafts.delete(d) }
                            })
                        }
                        if (shownRecents.isNotEmpty()) item(key = "recent") { Header(stringResource(R.string.recent)) }
                        if (q.isNotEmpty() && shownRecents.isEmpty()) item(key = "none") { NoMatch(q) }
                        items(shownRecents, key = { it.uri.toString() }) { r ->
                            // A tap while a Remove is uncovered closes it (as the tap that would read a document).
                            Row(r, thumbs[r.uri], swiped == r.uri, onSwiped = { swiped = if (it) r.uri else null }, onOpen = { if (swiped != null) swiped = null else read(r.uri) }, onShare = shareable(r.uri)?.let { u -> { share(u) } }, onRename = {
                                renameError = null
                                renaming = r
                            }, onRemove = {
                                swiped = null
                                // A scan's deletion pending is final now: one pill at a time.
                                commitDelete()
                                // Out of the list at once; its thumbnail and copy stay while the pill's Undo can bring it back.
                                removed?.let { gone -> scope.launch(Dispatchers.IO) { recents.forgetHidden(gone.first.uri) } }
                                removed = r to s.recents.indexOf(r)
                                shown = Shown(s.recents - r, s.drafts, s.scans, s.offerDefault)
                                scope.launch(Dispatchers.IO) { recents.hide(r.uri) }
                            })
                        }
                    }
                    AnnounceCount(query, shownRecents.size)
                }
            }
        }
        // Over the list, above the bar.
        removed?.let { (r, _) ->
            // Long enough to read and reach (longer when an accessibility service asks for it).
            val wait = remember(r) { context.getSystemService(AccessibilityManager::class.java)?.getRecommendedTimeoutMillis(PILL_MS, AccessibilityManager.FLAG_CONTENT_TEXT or AccessibilityManager.FLAG_CONTENT_CONTROLS) ?: PILL_MS }
            key(r) { RemovedPill(Modifier.align(Alignment.BottomCenter).windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = clear - 8.dp), stringResource(R.string.removed_recent), wait, undo, gone) }
        }
        deleted?.let { f ->
            val wait = remember(f) { context.getSystemService(AccessibilityManager::class.java)?.getRecommendedTimeoutMillis(PILL_MS, AccessibilityManager.FLAG_CONTENT_TEXT or AccessibilityManager.FLAG_CONTENT_CONTROLS) ?: PILL_MS }
            key(f.uri) { RemovedPill(Modifier.align(Alignment.BottomCenter).windowInsetsPadding(WindowInsets.navigationBars).padding(bottom = clear - 8.dp), stringResource(R.string.scan_deleted), wait, onUndo = { deleted = null }, onGone = commitDelete) }
        }
        cantRename?.takeIf { shareable(it.uri) == null }?.let {
            ErrorPill(
                stringResource(R.string.cant_rename), null, {}, onClose = { cantRename = null },
                Modifier.align(Alignment.BottomCenter).windowInsetsPadding(WindowInsets.navigationBars).padding(start = 16.dp, end = 16.dp, bottom = clear - 8.dp),
            )
        }
        // Open and Scan within the thumb's reach, once there are documents (a phone).
        if (any && !wide) {
            Column(Modifier.align(Alignment.BottomCenter).fillMaxWidth().background(t.bgBase)) {
                Box(Modifier.fillMaxWidth().height(1.dp).background(t.borderMuted))
                // Side by side; one above the other once large text wouldn't fit them so.
                val bar = Modifier.fillMaxWidth().windowInsetsPadding(WindowInsets.navigationBars).padding(horizontal = 16.dp, vertical = 12.dp)
                if (stacked) {
                    Column(bar, verticalArrangement = Arrangement.spacedBy(8.dp)) {
                        MainButton(stringResource(R.string.open_a_pdf), open, Modifier.fillMaxWidth(), icon = R.drawable.ic_plus)
                        NeutralButton(stringResource(R.string.scan_document), scan, Modifier.fillMaxWidth(), icon = R.drawable.ic_scan)
                    }
                } else {
                    Row(bar, horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                        MainButton(stringResource(R.string.open_a_pdf), open, Modifier.weight(1f), icon = R.drawable.ic_plus)
                        NeutralButton(stringResource(R.string.scan_document), scan, Modifier.weight(1f), icon = R.drawable.ic_scan)
                    }
                }
            }
        }
    }
}

/**
 * Nothing to read yet: what goes here, then Open a PDF (the contrast fill), Scan a document and Try
 * a sample, centred in the space above the offer ([EmptyBlock]). Below, until it's done or closed,
 * the line offering to open PDFs from other apps (Android can't make the app the default by
 * itself: Set up leads to the steps), set off by a hairline as the bar of Open and Scan is.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun FirstRun(offerDefault: Boolean, open: () -> Unit, scan: () -> Unit, sample: () -> Unit, onSetUp: () -> Unit, onCloseOffer: () -> Unit) {
    val t = LocalTokens.current
    val context = LocalContext.current
    // Only here, with nothing at all to list (the first start, every recent removed): the app's stroke over the words and
    // the maker's wordmark at the foot, both the text's ink dimmed (the desktop's), never the theme colour. A short window
    // (a phone on its side) has a smaller stroke and no wordmark, as the keyboard up has none: nothing crowds the buttons.
    val dark = t.bgBase.luminance() < 0.5f
    val tall = with(LocalDensity.current) { LocalWindowInfo.current.containerSize.height.toDp() } >= 560.dp
    val maker = stringResource(R.string.maker)
    val makerUrl = stringResource(R.string.maker_url)
    Column(Modifier.fillMaxSize()) {
        EmptyBlock(Modifier.weight(1f)) {
            Icon(
                painterResource(R.drawable.ic_brand_stroke), null,
                Modifier.widthIn(max = if (tall) 240.dp else 160.dp).fillMaxWidth().aspectRatio(270f / 36f),
                tint = t.text.copy(alpha = if (dark) 0.08f else 0.07f),
            )
            Spacer(Modifier.height(28.dp))
            Text(stringResource(R.string.nothing_to_read), Modifier.semantics { heading() }, style = MaterialTheme.typography.titleLarge, color = t.text, textAlign = TextAlign.Center)
            Spacer(Modifier.height(8.dp))
            Text(stringResource(R.string.nothing_to_read_body_scan), style = MaterialTheme.typography.bodyLarge, color = t.textMuted, textAlign = TextAlign.Center)
            Spacer(Modifier.height(24.dp))
            Column(Modifier.fillMaxWidth(), verticalArrangement = Arrangement.spacedBy(8.dp)) {
                MainButton(stringResource(R.string.open_a_pdf), open, Modifier.fillMaxWidth(), icon = R.drawable.ic_plus)
                NeutralButton(stringResource(R.string.scan_document), scan, Modifier.fillMaxWidth(), icon = R.drawable.ic_scan)
                NeutralButton(stringResource(R.string.try_sample), sample, Modifier.fillMaxWidth(), icon = R.drawable.ic_document)
            }
        }
        // Its foot 20 above the offer's row, else above the navigation bar; a 48 dp target around it.
        if (tall && !WindowInsets.isImeVisible) {
            Box(
                Modifier.align(Alignment.CenterHorizontally).then(if (offerDefault) Modifier else Modifier.windowInsetsPadding(WindowInsets.navigationBars)).padding(bottom = 10.dp)
                    .clip(MaterialTheme.shapes.small).clickable(role = Role.Button) {
                        runCatching { context.startActivity(Intent(Intent.ACTION_VIEW, makerUrl.toUri()).addCategory(Intent.CATEGORY_BROWSABLE)) }
                    }
                    .semantics { contentDescription = maker }.padding(horizontal = 8.dp, vertical = 10.dp),
            ) {
                Icon(painterResource(R.drawable.ic_anomaly_wordmark), null, Modifier.size(64.dp, 28.dp), tint = t.text.copy(alpha = if (dark) 0.22f else 0.26f))
            }
        }
        if (offerDefault) {
            Box(Modifier.fillMaxWidth().height(1.dp).background(t.borderMuted))
            Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                Row(Modifier.widthIn(max = COLUMN).fillMaxWidth().windowInsetsPadding(WindowInsets.navigationBars).padding(start = 24.dp, end = 8.dp, top = 8.dp, bottom = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Text(stringResource(R.string.default_offer, stringResource(R.string.app_name)), Modifier.weight(1f).padding(end = 8.dp), style = MaterialTheme.typography.bodyMedium, color = t.textMuted)
                    TextButton(onClick = onSetUp, modifier = Modifier.heightIn(min = 48.dp)) { Text(stringResource(R.string.set_up), style = MaterialTheme.typography.labelLarge, color = t.text) }
                    IconButton(onClick = onCloseOffer) { Icon(painterResource(R.drawable.ic_close), stringResource(R.string.close), Modifier.size(18.dp), tint = t.icon) }
                }
            }
        }
    }
}

/**
 * An empty tab's words and buttons: one column, [EMPTY] wide at most, centred across and down in
 * the space it's given (scrolling when that's too short, a phone on its side), its words centred.
 */
@Composable
internal fun EmptyBlock(modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    BoxWithConstraints(modifier.fillMaxWidth()) {
        Column(
            Modifier.fillMaxWidth().heightIn(min = maxHeight).verticalScroll(rememberScrollState()).padding(horizontal = 24.dp, vertical = 24.dp),
            verticalArrangement = Arrangement.Center,
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Column(Modifier.widthIn(max = EMPTY).fillMaxWidth(), horizontalAlignment = Alignment.CenterHorizontally, content = content)
        }
    }
}

/** An empty tab's column: its words' and its buttons' width. */
private val EMPTY = 320.dp

/** A list's section title ("Recent"). */
@Composable
private fun Header(text: String) {
    val t = LocalTokens.current
    Text(text, Modifier.fillMaxWidth().semantics { heading() }.padding(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 4.dp), style = MaterialTheme.typography.labelLarge, color = t.textMuted)
}

/**
 * A scan not saved yet: on top until it's saved or discarded. Its first page, how many pages,
 * Resume, and Discard in its menu. Resume sits beside the words on a tablet and under them on a
 * phone, where beside them it would squeeze them onto more lines.
 */
@Composable
private fun ResumeCard(d: ScanDraft, thumb: ImageBitmap?, wide: Boolean, onResume: () -> Unit, onDiscard: () -> Unit) {
    val t = LocalTokens.current
    var menu by remember { mutableStateOf(false) }
    val more: @Composable () -> Unit = {
        Box {
            IconButton(onClick = { menu = true }) { Icon(painterResource(R.drawable.ic_more), stringResource(R.string.more), Modifier.size(22.dp), tint = t.icon) }
            Menu(menu, onDismissRequest = { menu = false }) {
                DropdownMenuItem(text = { Text(stringResource(R.string.discard), color = t.danger) }, onClick = {
                    menu = false
                    onDiscard()
                })
            }
        }
    }
    Surface(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 8.dp), shape = MaterialTheme.shapes.small, color = t.layer01, border = BorderStroke(1.dp, t.border)) {
        Column(Modifier.clickable(role = Role.Button, onClick = onResume).padding(start = 12.dp, top = 12.dp, bottom = 12.dp, end = 4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            Box(Modifier.size(width = 36.dp, height = 48.dp).background(Color.White).border(1.dp, t.border), contentAlignment = Alignment.Center) {
                if (thumb != null) Image(thumb, null, Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
            }
            Column(Modifier.weight(1f).padding(horizontal = 12.dp)) {
                Text(stringResource(R.string.unfinished_scan), style = MaterialTheme.typography.titleSmall, color = t.text, maxLines = 1)
                val what = d.target?.let { pluralStringResource(R.plurals.scan_for, d.pages, d.pages, it.name) } ?: pluralStringResource(R.plurals.page_count, d.pages, d.pages)
                val now = System.currentTimeMillis()
                val ago = if (now - d.created < DateUtils.MINUTE_IN_MILLIS) stringResource(R.string.just_now) else DateUtils.getRelativeTimeSpanString(d.created, now, DateUtils.MINUTE_IN_MILLIS).toString()
                Text(tabularDigits("$what · $ago"), style = MaterialTheme.typography.bodyMedium, color = t.textMuted, maxLines = 3, overflow = TextOverflow.Ellipsis)
            }
            if (wide) NeutralButton(stringResource(R.string.resume_scan), onResume)
            more()
        }
        if (!wide) {
            Spacer(Modifier.height(8.dp))
            NeutralButton(stringResource(R.string.resume_scan), onResume, Modifier.padding(start = 48.dp, end = 8.dp))
        }
        }
    }
}

/**
 * Home's tabs, Recents, Scans and All PDFs: the chosen one in the text's colour over a line, at once (nothing slides);
 * to a screen reader each a tab of three ("Scans, tab, 2 of 3").
 */
@Composable
private fun Tabs(chosen: Int, onChoose: (Int) -> Unit) {
    val t = LocalTokens.current
    val labels = listOf(stringResource(R.string.tab_recents), stringResource(R.string.scans), stringResource(R.string.tab_all_pdfs))
    Column {
        // Each tab as wide as its words; where they can't all fit (German or French at the largest font sizes), they scroll.
        Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 12.dp).selectableGroup().semantics { collectionInfo = CollectionInfo(1, labels.size) }) {
            for ((i, label) in labels.withIndex()) {
                val on = i == chosen
                Column(Modifier.selectable(on, role = Role.Tab) { onChoose(i) }.semantics { collectionItemInfo = CollectionItemInfo(0, 1, i, 1) }.padding(horizontal = 8.dp).width(IntrinsicSize.Max)) {
                    Text(label, Modifier.padding(vertical = 13.dp), style = MaterialTheme.typography.labelLarge, color = if (on) t.text else t.textMuted)
                    Box(Modifier.fillMaxWidth().height(2.dp).background(if (on) t.text else Color.Transparent))
                }
            }
        }
        Box(Modifier.fillMaxWidth().height(1.dp).background(t.borderMuted))
    }
}

/**
 * Home's search, over every tab: by file name as it's typed (no I/O), ✕ empties it. It lets go of focus as the
 * keyboard closes (or Search is pressed): a focused field's caret blinks, drawing twice a second while nothing else does.
 */
@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun SearchField(query: String, focus: FocusRequester, modifier: Modifier, onQuery: (String) -> Unit) {
    val t = LocalTokens.current
    val label = stringResource(R.string.all_pdfs_search)
    val focusManager = LocalFocusManager.current
    // Only a keyboard that was up and went (a hardware keyboard's Ctrl+F keeps the field focused).
    val ime = WindowInsets.isImeVisible
    var imeWasUp by remember { mutableStateOf(false) }
    LaunchedEffect(ime) {
        if (ime) imeWasUp = true else if (imeWasUp) {
            imeWasUp = false
            focusManager.clearFocus()
        }
    }
    OutlinedTextField(
        value = query,
        onValueChange = onQuery,
        modifier = modifier.fillMaxWidth().focusRequester(focus).semantics { contentDescription = label },
        placeholder = { Text(label, color = t.textMuted) },
        leadingIcon = { Icon(painterResource(R.drawable.ic_search), null, Modifier.size(20.dp), tint = t.icon) },
        trailingIcon = if (query.isEmpty()) null else ({ IconButton(onClick = { onQuery("") }) { Icon(painterResource(R.drawable.ic_close), stringResource(R.string.clear_search), Modifier.size(20.dp), tint = t.icon) } }),
        singleLine = true,
        keyboardOptions = KeyboardOptions(imeAction = ImeAction.Search),
        keyboardActions = KeyboardActions(onSearch = { focusManager.clearFocus() }),
    )
}

/** A tab with nothing matching the search: saying so, with what was typed. */
@Composable
private fun NoMatch(query: String) {
    Text(stringResource(R.string.all_pdfs_no_match, query), Modifier.padding(20.dp), style = MaterialTheme.typography.bodyLarge, color = LocalTokens.current.textMuted)
}

/** A file of the Scans folder as the reader opens it: through the app's own provider. */
private fun scanUri(context: Context, f: File): Uri = FileProvider.getUriForFile(context, context.packageName + SCANS_AUTHORITY, f)

/**
 * The built-in sample (apps/sample/Sample.pdf, in the assets), copied once into the app's files so it
 * opens, keeps its place and edits as any document, and goes from Recent like one. Off the main thread.
 */
private fun sampleCopy(context: Context): Uri {
    val f = File(context.filesDir, "sample/Sample.pdf")
    if (!f.exists()) {
        f.parentFile?.mkdirs()
        val tmp = File(f.path + ".part")
        context.assets.open("Sample.pdf").use { input -> tmp.outputStream().use { input.copyTo(it) } }
        tmp.renameTo(f)
    }
    return scanUri(context, f)
}

/** A draft's first page on Home, at the card's size. */
private const val DRAFT_THUMB = 160

/** The readable column on a tablet. */
private val COLUMN = 680.dp

/**
 * A recent document: a tap reads it. Swiped toward the start (following the finger) it uncovers Remove, which stays
 * once past half its width and removes the recent only when tapped (a swipe never removes it; back, a tap or a
 * scroll covers it again). A long press opens its menu where the finger is (Rename, Share while the file can be read,
 * Remove from recents); a screen reader offers them as actions of the row.
 */
@OptIn(ExperimentalFoundationApi::class)
@Composable
private fun Row(r: Recent, thumb: ImageBitmap?, swiped: Boolean, onSwiped: (Boolean) -> Unit, onOpen: () -> Unit, onShare: (() -> Unit)?, onRename: () -> Unit, onRemove: (() -> Unit)?, deletes: Boolean = false) {
    val t = LocalTokens.current
    val view = LocalView.current
    var menu by remember { mutableStateOf(false) }
    var pressAt by remember { mutableStateOf(Offset.Zero) }
    // A scan's row deletes it (with Undo); a recent's takes it off the list.
    val removeRecent = stringResource(if (deletes) R.string.delete else R.string.remove_recent)
    val share = stringResource(R.string.share)
    val rename = stringResource(R.string.rename)
    // How far the row is moved toward the start (pixels, 0 to Remove's width), and Remove's width.
    var shift by remember { mutableFloatStateOf(0f) }
    var reveal by remember { mutableIntStateOf(0) }
    LaunchedEffect(swiped, reveal) { shift = if (swiped) reveal.toFloat() else 0f }
    // The drag's delta is the screen's (rightward positive) in either direction, so it's mirrored here; the offset isn't
    // (offset mirrors its x in RTL itself).
    val rtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val drag = rememberDraggableState { delta -> shift = (shift + if (rtl) delta else -delta).coerceIn(0f, reveal.toFloat()) }
    Box(Modifier.height(IntrinsicSize.Min)) {
        // Uncovered by the row as the finger moves it: nothing here moves on its own.
        if (onRemove != null) Row(Modifier.matchParentSize(), horizontalArrangement = Arrangement.End) {
            Box(
                Modifier.fillMaxHeight().widthIn(min = 96.dp).onSizeChanged { reveal = it.width }.background(t.dangerBg)
                    .clickable(onClickLabel = removeRecent, onClick = onRemove).clearAndSetSemantics {}.padding(horizontal = 24.dp),
                contentAlignment = Alignment.Center,
            ) {
                Text(stringResource(if (deletes) R.string.delete else R.string.remove), style = MaterialTheme.typography.labelLarge, color = t.danger, maxLines = 1)
            }
        }
        Box(
            Modifier.offset { IntOffset(-shift.roundToInt(), 0) }
                // Without a Remove there's nothing to uncover: the drag still takes a sideways swipe (it's no tap or long press).
                .draggable(drag, Orientation.Horizontal, onDragStopped = {
                    // Past half of Remove's width it stays uncovered, else covered again: at once, as everything settles.
                    val open = shift > reveal / 2f
                    shift = if (open) reveal.toFloat() else 0f
                    onSwiped(open)
                }),
        ) {
            Row(
                Modifier.fillMaxWidth().background(t.bgBase)
                    // Where the finger went down: a long press's menu opens there.
                    .pointerInput(Unit) { awaitEachGesture { pressAt = awaitFirstDown(requireUnconsumed = false).position } }
                    .combinedClickable(role = Role.Button, onClick = onOpen, onLongClickLabel = stringResource(R.string.more), onLongClick = {
                        Feedback.haptic(view, HapticFeedbackConstants.LONG_PRESS)
                        onSwiped(false)
                        menu = true
                    })
                    .semantics {
                        customActions = listOfNotNull(
                            CustomAccessibilityAction(rename) { onRename(); true },
                            onShare?.let { s -> CustomAccessibilityAction(share) { s(); true } },
                            onRemove?.let { CustomAccessibilityAction(removeRecent) { it(); true } },
                        )
                    }
                    .padding(horizontal = 20.dp, vertical = 10.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Box(Modifier.size(width = 44.dp, height = 58.dp).background(Color.White).border(1.dp, t.border), contentAlignment = Alignment.Center) {
                    if (thumb != null) {
                        Image(thumb, null, Modifier.fillMaxSize(), contentScale = ContentScale.Fit)
                    } else {
                        Icon(painterResource(R.drawable.ic_document), null, Modifier.size(20.dp), tint = Color(0xFF808080))
                    }
                    // An encrypted file (its first page isn't kept): a lock on its corner.
                    if (r.locked) {
                        Box(Modifier.align(Alignment.BottomEnd).offset(4.dp, 4.dp).size(20.dp).background(t.bgBase, MaterialTheme.shapes.extraSmall).border(1.dp, t.border, MaterialTheme.shapes.extraSmall), contentAlignment = Alignment.Center) {
                            Icon(painterResource(R.drawable.ic_lock), stringResource(R.string.password_protected), Modifier.size(12.dp), tint = t.icon)
                        }
                    }
                }
                Column(Modifier.weight(1f).padding(start = 16.dp)) {
                    Text(r.name, style = MaterialTheme.typography.bodyLarge, color = t.text, maxLines = 1, overflow = TextOverflow.MiddleEllipsis)
                    val now = System.currentTimeMillis()
                    val ago = if (now - r.opened < DateUtils.MINUTE_IN_MILLIS) stringResource(R.string.just_now) else DateUtils.getRelativeTimeSpanString(r.opened, now, DateUtils.MINUTE_IN_MILLIS)
                    // No page count yet (an encrypted file shared with others, not opened): when, alone.
                    // Two lines at most: the page and when, whole at the largest text in any language.
                    Text(tabularDigits(if (r.pages > 0) stringResource(R.string.recent_meta, r.shown + 1, r.pages) + " · " + ago else ago.toString()), style = MaterialTheme.typography.bodyMedium, color = t.textMuted, maxLines = 2, overflow = TextOverflow.Ellipsis)
                }
            }
            // The menu's anchor: the point the finger pressed.
            Box(Modifier.offset { IntOffset(pressAt.x.roundToInt(), pressAt.y.roundToInt()) }.size(0.dp)) {
                Menu(menu, onDismissRequest = { menu = false }) {
                    DropdownMenuItem(text = { Text(rename) }, onClick = {
                        menu = false
                        onRename()
                    })
                    if (onShare != null) {
                        DropdownMenuItem(text = { Text(share) }, onClick = {
                            menu = false
                            onShare()
                        })
                    }
                    if (onRemove != null) {
                        DropdownMenuItem(text = { Text(removeRecent) }, onClick = {
                            menu = false
                            onRemove()
                        })
                    }
                }
            }
        }
    }
}

/**
 * After a recent was removed or a scan deleted: saying so ([text]), and Undo, over a thin bar that drains for its [millis] (held while it's
 * touched or a screen reader's finger is on it; with animations off, no bar, the same time). Complete on its first
 * frame, as every pill; [onGone] when its time is up.
 */
@Composable
private fun RemovedPill(modifier: Modifier, text: String, millis: Int, onUndo: () -> Unit, onGone: () -> Unit) {
    // Kept 16 from the window's sides, as every pill.
    val t = LocalTokens.current
    val time = rememberCountdown(millis, onGone)
    Pill(
        modifier.padding(horizontal = 16.dp).semantics { liveRegion = LiveRegionMode.Polite }.holding(time),
        // The time left along its foot, clipped to the pill (as wide as its words).
        overlay = { Box(Modifier.matchParentSize().drain(time, t.accent)) },
    ) {
        PillText(text)
        PillButton(stringResource(R.string.undo), onUndo)
    }
}

/** How long the removed pill stays (unless an accessibility service asks for longer). */
private const val PILL_MS = 5000
