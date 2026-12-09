package reader.app

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.Intent
import android.net.Uri
import java.io.File
import android.os.Bundle
import android.os.Process
import android.os.SystemClock
import android.view.KeyEvent
import android.view.WindowManager
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.IntentCompat
import androidx.core.net.toUri
import kotlin.concurrent.thread
import reader.app.ui.ReaderTheme
import reader.engine.Document

/** A document. Opened from the recent list, or by another app (VIEW or SEND of a PDF). */
class ReaderActivity : ComponentActivity() {
    private val model: ReaderModel by viewModels()
    private var drawn = false
    private val keys = Keys()
    // No Home below in this task: Back goes there instead of to the app that opened the document.
    private var needsHome by mutableStateOf(false)

    override fun onCreate(savedInstanceState: Bundle?) {
        // The core's library loads beside the window's first frame and the file's opening.
        thread(name = "load core") { Document.preload() }
        Feedback.warm(this)
        enableEdgeToEdge()
        super.onCreate(savedInstanceState)
        val uris = documents(intent)
        if (uris.isEmpty()) {
            finish()
            return
        }
        model.open(uris.first())
        model.queue(uris.drop(1))
        needsHome = computeNeedsHome()
        // Settings ▸ Keep the screen on: read beside the opening, the flag set once it's known.
        thread(name = "keep screen on") {
            if (Prefs.prefs(this, Prefs.READER).getBoolean(Prefs.KEEP_ON, false)) runOnUiThread { window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
        }
        setContent {
            ReaderTheme {
                ReaderScreen(
                    model = model,
                    onBack = ::leaveToHome,
                    interceptBack = needsHome,
                    onSharp = ::fullyDrawn,
                    onUri = ::openLink,
                    onOpen = { open(it) },
                    onOpenRemote = ::openRemote,
                    onShare = ::share,
                    window = window,
                    keys = keys,
                )
            }
        }
    }

    /**
     * Another document handed to the reader already showing (singleTop: a share into it doesn't stack
     * a second reader): it shows that one instead, the rest of a share going to the recent list.
     */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        val uris = documents(intent)
        if (uris.isEmpty()) return
        setIntent(intent)
        model.switchTo(uris.first())
        model.queue(uris.drop(1))
        needsHome = computeNeedsHome()
    }

    override fun onResume() {
        super.onResume()
        needsHome = computeNeedsHome()
    }

    private fun homeIntent(): Intent = Intent.makeMainActivity(ComponentName(this, HomeActivity::class.java))

    /** Opened by another app: this reader roots its own task, or sits in the other app's. */
    private fun computeNeedsHome(): Boolean = isTaskRoot || shouldUpRecreateTask(homeIntent())

    /**
     * Back to Home. With Home below, finishing keeps its scroll, tab and search. Else Home starts as the
     * root of the app's own task (a launcher's: Recents and the icon resume Home, not a reader left behind),
     * and the reader leaves the task it was in, the other app's left as it was.
     */
    private fun leaveToHome() {
        if (computeNeedsHome()) startActivity(homeIntent().addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TASK))
        finish()
    }

    /** The PDFs an intent hands over (VIEW's data, SEND's stream, SEND_MULTIPLE's streams or clip data) that may be opened. */
    private fun documents(intent: Intent): List<Uri> = handed(intent).filter(::openable)

    private fun handed(intent: Intent): List<Uri> {
        intent.data?.let { return listOf(it) }
        if (intent.action == Intent.ACTION_SEND_MULTIPLE) {
            val list = IntentCompat.getParcelableArrayListExtra(intent, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            if (list.isNotEmpty()) return list
        }
        IntentCompat.getParcelableExtra(intent, Intent.EXTRA_STREAM, Uri::class.java)?.let { return listOf(it) }
        // Some senders put their files only in the clip data.
        val clip = intent.clipData ?: return emptyList()
        return (0 until clip.itemCount).mapNotNull { clip.getItemAt(it).uri }
    }

    /**
     * A document this activity (exported: any app can start it, by name past the intent filters)
     * opens, and may write: a content URI, or a file path outside the app's own storage. Never one
     * of its private files (the copies, journals and signatures it keeps: a confused deputy), nor
     * /proc; the path as it resolves (links followed).
     */
    private fun openable(uri: Uri): Boolean = when (uri.scheme?.lowercase()) {
        "content" -> true
        "file" -> {
            val path = uri.path?.let { runCatching { File(it).canonicalPath }.getOrNull() }
            val own = listOfNotNull(dataDir, createDeviceProtectedStorageContext().dataDir, filesDir, cacheDir, codeCacheDir, noBackupFilesDir)
                .mapNotNull { runCatching { it.canonicalPath }.getOrNull() }
            path != null && !path.startsWith("/proc/") && own.none { path == it || path.startsWith("$it/") }
        }
        else -> false
    }

    /** The first time every page on screen is sharp: "Fully drawn" in the log, timed from the process's start. */
    private fun fullyDrawn() {
        if (drawn) return
        drawn = true
        reportFullyDrawn()
        // The pages cover the window from here on: its background would be drawn under them for nothing.
        window.setBackgroundDrawable(null)
        Log.i("reader", "first page sharp ${SystemClock.uptimeMillis() - Process.getStartUptimeMillis()} ms after the process started")
    }

    /** A link in the document: the web or mail only (linkAllowed); any other is left alone. */
    private fun openLink(uri: String) {
        if (!linkAllowed(uri)) return
        try {
            startActivity(Intent(Intent.ACTION_VIEW, uri.toUri()).addCategory(Intent.CATEGORY_BROWSABLE))
        } catch (_: ActivityNotFoundException) {
        } catch (_: SecurityException) {
        }
    }

    private fun open(uri: Uri) {
        // Picked here: kept across restarts, so the recent list can open it again (as Home's picks are).
        keepAccess(contentResolver, uri)
        // Read in this reader: starting another (singleTop, it'd be this one again) and finishing closed it.
        // The same file chosen again reads again.
        setIntent(Intent(this, ReaderActivity::class.java).setData(uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        model.reopen(uri)
    }

    /**
     * The file picked for a link to another file: kept across restarts (as a pick is), and read in this reader, which shows it
     * at the place the link names. The intent says the new document, so the reader made again opens it.
     */
    private fun openRemote(uri: Uri) {
        keepAccess(contentResolver, uri)
        setIntent(Intent(this, ReaderActivity::class.java).setData(uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        model.openRemote(uri)
    }

    private fun share() {
        val uri = model.uri ?: return
        val send = Intent(Intent.ACTION_SEND).setType("application/pdf").putExtra(Intent.EXTRA_STREAM, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        startActivity(Intent.createChooser(send, null))
    }

    // The screen sees keys before the focused view, so Ctrl+F works wherever focus is and the arrows
    // read rather than move Compose's focus. This overrides the platform's public
    // Activity.dispatchKeyEvent; androidx's own override, which super reaches, is what lint flags.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean = keys.handler?.invoke(event) == true || super.dispatchKeyEvent(event)

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        model.trim(level)
    }

    override fun onPause() {
        super.onPause()
        // The words typed in a field go in before anything is saved.
        model.onLeave?.invoke()
        // Where reading is, and how many pages, before Home (resumed next) reads its list.
        model.savePosition()
        // A clip playing pauses with the reader covered (a call, another app), giving focus back.
        model.playback.onPause()
    }

    override fun onStop() {
        super.onStop()
        // Edits are saved where the file is when it can be written there; else the journal keeps them.
        model.saveOnLeave()
        // Out of sight: the player and its stream go, the clip's place kept for Play.
        model.playback.onStop()
    }
}
