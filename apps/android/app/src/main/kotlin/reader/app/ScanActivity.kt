package reader.app

import android.Manifest
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.HapticFeedbackConstants
import androidx.activity.ComponentActivity
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.core.content.ContextCompat
import androidx.core.content.FileProvider
import androidx.core.net.toUri
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.io.File
import java.time.LocalDate
import java.time.LocalTime
import java.time.format.DateTimeFormatter
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import reader.app.ui.LocalTokens
import reader.app.ui.ReaderTheme
import reader.engine.Document

/**
 * The camera scanner: pages photographed into a draft, reviewed, then added after a page of an
 * open document (the reader adds them, as one step to undo) or saved as a new document in Scans.
 * Closing keeps the draft, to resume from Home.
 */
class ScanActivity : ComponentActivity() {
    private val model: ScanModel by viewModels()
    private lateinit var camera: ScanSource
    private val detector = CoreDetector()

    override fun onCreate(savedInstanceState: Bundle?) {
        Feedback.warm(this)
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        // The preview is the screen: no status bar over it, as the system camera (a swipe shows it).
        WindowCompat.getInsetsController(window, window.decorView).apply {
            systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            hide(WindowInsetsCompat.Type.statusBars())
        }
        val target = intent.getStringExtra(EXTRA_URI)?.let { ScanTarget(it, intent.getStringExtra(EXTRA_NAME).orEmpty(), intent.getIntExtra(EXTRA_AFTER, 0)) }
        // Recreated (the process was let go in the background, or activities aren't kept): the draft it had.
        model.begin(target, savedInstanceState?.getString(STATE_DRAFT) ?: intent.getStringExtra(EXTRA_RESUME))
        // A debug build reads photos pushed to its scan-feed folder instead, when there are any (ScanFeed).
        camera = ScanFeed.source(this, detector, model::saw) ?: ScanCamera(this, this, { detector }, model::saw)
        setContent { ReaderTheme { Scan(model, camera, ::finish) { added(it) } } }
    }

    /**
     * The pages are for a document: back to the reader, which adds and shows them. Resumed from Home, nothing waits for
     * the result: the reader opens that document and is handed the draft (its pages stayed a draft on Home before).
     */
    private fun added(result: Intent) {
        val doc = model.target.value?.uri
        if (callingActivity == null && doc != null) {
            startActivity(Intent(this, ReaderActivity::class.java).setData(doc.toUri()).putExtras(result))
        } else {
            setResult(RESULT_OK, result)
        }
        finish()
    }

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        model.draftId?.let { outState.putString(STATE_DRAFT, it) }
    }

    // The core's caches, the scan session's text recognition engine among them (about 60 MB), let go under memory pressure.
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        Document.trim(all = level >= TRIM_MEMORY_RUNNING_CRITICAL)
    }

    override fun onDestroy() {
        super.onDestroy()
        camera.close()
    }

    companion object {
        const val EXTRA_URI = "scan.uri"
        const val EXTRA_NAME = "scan.name"
        const val EXTRA_AFTER = "scan.after"
        const val EXTRA_RESUME = "scan.resume"
        private const val STATE_DRAFT = "scan.draft"

        /** The draft whose pages the reader is to add (a result). */
        const val RESULT_DRAFT = "scan.draft"

        /** Scanning into a new document in Scans. */
        fun intent(c: Context): Intent = Intent(c, ScanActivity::class.java)

        /** Scanning pages to add after page [after] (0-based) of the document at [uri]. */
        fun intent(c: Context, uri: Uri, name: String, after: Int): Intent =
            intent(c).putExtra(EXTRA_URI, uri.toString()).putExtra(EXTRA_NAME, name).putExtra(EXTRA_AFTER, after)

        /** Going on with a scan closed before its pages were added. */
        fun resume(c: Context, id: String): Intent = intent(c).putExtra(EXTRA_RESUME, id)
    }
}

@OptIn(ExperimentalLayoutApi::class)
@Composable
private fun Scan(model: ScanModel, camera: ScanSource, close: () -> Unit, added: (Intent) -> Unit) {
    val context = androidx.compose.ui.platform.LocalContext.current
    val view = LocalView.current
    val pages by model.pages.collectAsStateWithLifecycle()
    val target by model.target.collectAsStateWithLifecycle()
    var allowed by remember { mutableStateOf(ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) }
    var asked by rememberSaveable { mutableStateOf(false) }
    var started by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    var review by rememberSaveable { mutableStateOf(false) }
    var crop by rememberSaveable { mutableStateOf<Int?>(null) }
    var brush by rememberSaveable { mutableStateOf<Int?>(null) }
    var error by remember { mutableStateOf<String?>(null) }

    // Asked as the scanner opens; denied, the preview says so and offers the app's settings.
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed = it }
    LaunchedEffect(Unit) {
        if (!allowed && !asked) {
            asked = true
            ask.launch(Manifest.permission.CAMERA)
        }
    }
    // Back from the settings with it turned on: the camera starts.
    LifecycleResumeEffect(Unit) {
        allowed = ContextCompat.checkSelfPermission(context, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED
        onPauseOrDispose {}
    }
    LaunchedEffect(allowed) {
        if (allowed && !started) {
            started = true
            camera.start { failed = true }
            withContext(Dispatchers.IO) { Feedback.prepare(context) }
        }
    }
    // The camera stays warm under the review and the corners; it only stops looking for pages.
    camera.looking = !review && crop == null

    val notSaved = pluralStringResource(R.plurals.scan_not_saved, pages.size.coerceAtLeast(1), pages.size)
    // A photo that couldn't be kept (a full disk): said until a page is.
    var notKept by remember { mutableStateOf(false) }
    LaunchedEffect(pages.size) { notKept = false }
    val scope = rememberCoroutineScope()
    var saving by remember { mutableStateOf(false) }
    val untitled = stringResource(R.string.scan_untitled, LocalDate.now().toString(), LocalTime.now().format(DateTimeFormatter.ofPattern("HH.mm")))
    // The pages go where they're for, once the last page's words are read: into the open document
    // (the reader adds them, one step to undo), or a new document in Scans, opened at once.
    // A new document's name, asked as Save as PDF is pressed (today's, which Save takes as it is), and one already taken.
    var naming by rememberSaveable { mutableStateOf(false) }
    var taken by rememberSaveable { mutableStateOf<String?>(null) }
    val write: (String, Boolean) -> Unit = { name, replace ->
        error = null
        saving = true
        scope.launch {
            model.read()
            val t = target
            if (t != null) {
                model.handOver()?.let { added(Intent().putExtra(ScanActivity.RESULT_DRAFT, it)) } ?: run { error = notSaved }
            } else {
                val file = withContext(Dispatchers.IO) { unused(File(context.filesDir, SCANS), name) }
                // Replace: the scan of that name goes once the new one is written (writePdf).
                val uri = model.writePdf(file, name, replace)
                if (uri != null) {
                    context.startActivity(Intent(context, ReaderActivity::class.java).setData(uri))
                    close()
                } else {
                    error = notSaved
                }
            }
            saving = false
        }
    }
    val save: () -> Unit = { if (target != null) write(untitled, false) else naming = true }
    if (naming) {
        NameDialog(stringResource(R.string.save_as_pdf), untitled, stringResource(R.string.save), null, onDismiss = { naming = false }) { name ->
            naming = false
            scope.launch {
                if (withContext(Dispatchers.IO) { Scans.find(context, FileNames.pdf(name)) } != null) taken = name else write(name, false)
            }
        }
    }
    taken?.let { name ->
        AlertDialog(
            onDismissRequest = { taken = null },
            containerColor = LocalTokens.current.bgBase,
            title = { Text(stringResource(R.string.name_taken_title, FileNames.pdf(name)), color = LocalTokens.current.text, maxLines = 3, overflow = TextOverflow.MiddleEllipsis) },
            text = {
                Column(Modifier.verticalScroll(rememberScrollState())) {
                    Text(stringResource(R.string.name_taken_about), color = LocalTokens.current.textMuted)
                }
            },
            confirmButton = {
                FlowRow {
                    TextButton(onClick = { taken = null; scope.launch { write(withContext(Dispatchers.IO) { Scans.unused(context, name) }, false) } }) { Text(stringResource(R.string.keep_both)) }
                    TextButton(onClick = { taken = null; write(name, true) }) { Text(stringResource(R.string.replace)) }
                }
            },
            dismissButton = { TextButton(onClick = { taken = null }) { Text(stringResource(R.string.cancel)) } },
        )
    }
    // The shutter confirms its press; Auto, the page once it's in (with its sound).
    val take = { auto: Boolean ->
        if (!auto) Feedback.haptic(view, if (Build.VERSION.SDK_INT >= 30) HapticFeedbackConstants.CONFIRM else HapticFeedbackConstants.VIRTUAL_KEY)
        val quad = model.seen.value.quad
        val reviewAfter = model.retaking != null
        model.taking()
        camera.take({ bytes, rotation ->
            model.keep(bytes, rotation, quad, attachBurst = camera::attachBurst, kept = { if (auto) Feedback.pageAdded(view) }) {
                Feedback.haptic(view, if (Build.VERSION.SDK_INT >= 30) HapticFeedbackConstants.REJECT else HapticFeedbackConstants.LONG_PRESS)
                notKept = true
            }
            // A retake goes back to the review, on the page taken again.
            if (reviewAfter) review = true
        }, model::tookNothing)
    }
    val ui = CameraUi(camera, allowed, failed) {
        context.startActivity(Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS, Uri.fromParts("package", context.packageName, null)))
    }
    val title = target?.let { stringResource(R.string.scan_after_page, it.after + 1, it.name) } ?: stringResource(R.string.scan_new_pdf)

    var torch by remember { mutableStateOf(false) }
    // The pill's notices over the guidance: a page that couldn't be kept (the error pill, until one is or it's closed), else the
    // page just taken with Undo, for 4 s, its time draining along the pill's foot.
    val justAdded by model.added.collectAsStateWithLifecycle()
    val addedTime = justAdded?.let { key(it) { rememberCountdown(ADDED_MS, model::dismissAdded) } }
    val addedAt = justAdded?.let { pages.indexOf(it) }?.takeIf { it >= 0 }
    val notice = when {
        notKept -> Notice(stringResource(R.string.page_not_kept), null, {}, onClose = { notKept = false })
        addedAt != null -> Notice(stringResource(R.string.scan_page_added, addedAt + 1), stringResource(R.string.undo), model::undoAdded, addedTime)
        else -> null
    }

    // Under the review and the corners: the torch off (the analyzer is let go too: camera.looking).
    LaunchedEffect(review, crop) {
        if ((review || crop != null) && torch) {
            torch = false
            camera.torch(false)
        }
    }

    BackHandler(enabled = brush != null || crop != null || review) {
        when {
            brush != null -> brush = null
            crop != null -> crop = null
            else -> review = false
        }
    }
    Box(Modifier.fillMaxSize()) {
        CameraDark {
            CameraScreen(
                model, ui, title, notice, torch,
                onTorch = {
                    torch = it
                    ui.camera?.torch(it)
                },
                onClose = close, onTake = take, onReview = { if (pages.isNotEmpty()) review = true },
            )
        }
        if (review && pages.isNotEmpty() && crop == null && brush == null) {
            val primary = target?.let { pluralStringResource(R.plurals.add_pages, pages.size, pages.size, it.name) } ?: stringResource(R.string.save_as_pdf)
            ReviewSheet(
                model, primary, error,
                onKeepScanning = { review = false },
                onCrop = { crop = it },
                onBrush = { brush = it },
                onRetake = {
                    model.retaking = it
                    review = false
                },
                saving = saving,
                onPrimary = { if (!saving) save() },
                onDismiss = { review = false },
            )
        }
        crop?.let { i -> CameraDark { CornerEditor(model, i) { crop = null } } }
        brush?.let { i -> CameraDark { MarginBrushEditor(model, i) { brush = null } } }
        // Text recognition's models coming (the first scan that needs them): how much, over everything.
        val ocr by OcrFetch.percent.collectAsStateWithLifecycle()
        ocr?.let { Pill(stringResource(R.string.getting_ocr, it), Modifier.align(Alignment.TopCenter).windowInsetsPadding(WindowInsets.safeDrawing).padding(top = 56.dp)) }
    }
    // The last page deleted: back to the camera (a review of nothing doesn't exist).
    LaunchedEffect(pages.isEmpty()) { if (pages.isEmpty()) review = false }
}

/** Over the camera, under its top bar: text recognition's models coming. The guidance pill's look; complete on its first frame. */
@Composable
private fun Pill(text: String, modifier: Modifier) {
    val shape = RoundedCornerShape(18.dp)
    Box(modifier.padding(horizontal = 24.dp).heightIn(min = 36.dp).clip(shape).background(Color.Black.copy(alpha = 0.5f)).border(0.5.dp, Color.White.copy(alpha = 0.14f), shape).semantics { liveRegion = LiveRegionMode.Polite }, contentAlignment = Alignment.Center) {
        Text(text, Modifier.padding(horizontal = 16.dp, vertical = 8.dp), color = Color.White, style = MaterialTheme.typography.labelLarge.copy(fontFeatureSettings = "tnum"), textAlign = TextAlign.Center)
    }
}

/** How long "Page N added · Undo" stays. */
private const val ADDED_MS = 4000

/** [name].pdf in [dir], or with " 2", " 3"... once it's taken. */
private fun unused(dir: File, name: String): File {
    dir.mkdirs()
    var f = File(dir, "$name.pdf")
    var n = 2
    while (f.exists()) f = File(dir, "$name ${n++}.pdf")
    return f
}

/** The app's own folder for scans made with no document open. */
internal const val SCANS = "Scans"

/** Its provider's authority, after the package name (the manifest's). */
internal const val SCANS_AUTHORITY = ".scans"
