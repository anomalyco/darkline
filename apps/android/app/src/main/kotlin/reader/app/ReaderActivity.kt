package reader.app

import android.annotation.SuppressLint
import android.content.ActivityNotFoundException
import android.content.ComponentName
import android.content.ComponentCallbacks2
import android.content.Intent
import android.content.res.Resources
import android.net.Uri
import java.io.File
import android.os.Bundle
import android.os.Process
import android.os.SystemClock
import android.view.KeyEvent
import android.view.KeyboardShortcutGroup
import android.view.KeyboardShortcutInfo
import android.view.Menu
import android.view.WindowManager
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.viewModels
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.core.content.IntentCompat
import androidx.core.net.toUri
import kotlin.concurrent.thread
import reader.app.ui.ReaderTheme
import reader.engine.Document

/**
 * A document, or on a tablet the documents open in its tabs. Opened from the recent list, or by another app (VIEW or
 * SEND of a PDF).
 */
class ReaderActivity : ComponentActivity() {
    // A tablet reads in tabs: the device, not the window (600 dp at its narrowest), so tabs don't come and go as a
    // window is resized. A phone reads one document, as it always has.
    private val tabbed = Resources.getSystem().configuration.smallestScreenWidthDp >= 600
    private val phone: ReaderModel by viewModels()
    private val tabs: ReaderTabs by viewModels()
    private val model: ReaderModel? get() = if (tabbed) tabs.active else phone
    // + and Ctrl+T: a document in a new tab, kept across restarts as a pick is. Open in group sends it to that group.
    private var intoGroup: Long? = null
    private val pickTab = registerForActivityResult(ActivityResultContracts.OpenDocument()) { uri ->
        uri?.let {
            keepAccess(contentResolver, it)
            val group = intoGroup
            intoGroup = null
            tabs.open(it, group = group)
        }
    }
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
        if (tabbed) {
            keepScreenOn()
            return tabbed(savedInstanceState, uris)
        }
        if (uris.isEmpty()) {
            finish()
            return
        }
        // Made again after the process was let go: the document it showed, which a Save As or a rename may have
        // moved from the intent's (the platform keeps the intent it was started with, not one set since).
        val shown = savedInstanceState?.getString(STATE_URI)?.toUri()?.takeIf(::openable)
        phone.open(shown ?: uris.first())
        // The rest of a share went to the recent list the first time.
        if (savedInstanceState == null) {
            phone.queue(uris.drop(1))
            scanned(intent)?.let { phone.addResumedScans(it, uris.first()) }
        }
        needsHome = computeNeedsHome()
        keepScreenOn()
        setContent {
            ReaderTheme {
                ReaderScreen(
                    model = phone,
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
     * The tablet's reader: the tabs left last time (after the process was gone, as they were), or the document handed
     * over in a new tab beside them. Back closes the only tab, or goes Home keeping them.
     */
    private fun tabbed(saved: Bundle?, uris: List<Uri>) {
        if (!tabs.begin(restore = saved != null, uris, scans = if (saved == null) scanned(intent) else null)) return finish()
        setContent {
            ReaderTheme {
                TabbedReader(tabs, onNew = ::pickNew, onOpenInGroup = ::pickInto, onEmpty = ::leaveToHome) { m, strip, rail ->
                    ReaderScreen(
                        model = m,
                        onBack = { tabs.back(::leaveToHome) },
                        onSharp = ::fullyDrawn,
                        onUri = ::openLink,
                        onOpen = { open(it) },
                        onOpenRemote = ::openRemote,
                        onShare = ::share,
                        window = window,
                        keys = keys,
                        interceptBack = true,
                        strip = strip,
                        rail = rail,
                        tabLayout = tabs.strip?.takeIf { it.tabs.size >= 2 }?.layout,
                        onToggleVertical = { tabs.toggleVertical() },
                        onTogglePin = { tabs.togglePin() },
                        onClose = { tabs.back(::leaveToHome) },
                    )
                }
            }
        }
    }

    private fun pickNew() {
        intoGroup = null
        pickTab.launch(FileNames.OPEN_PDF_MIME_TYPES)
    }

    private fun pickInto(group: Long) {
        intoGroup = group
        pickTab.launch(FileNames.OPEN_PDF_MIME_TYPES)
    }

    /** Settings ▸ Keep the screen on: read beside the opening, the flag set once it's known. */
    private fun keepScreenOn() = thread(name = "keep screen on") {
        if (Prefs.prefs(this, Prefs.READER).getBoolean(Prefs.KEEP_ON, false)) runOnUiThread { window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
    }

    /**
     * Another document handed to the reader already showing (singleTop: a share into it doesn't stack
     * a second reader): it shows that one instead (a tablet's in a new tab), the rest of a share going to the recent list.
     */
    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        val uris = documents(intent)
        if (uris.isEmpty()) return
        // A tablet's reader made again restores its tabs, not the intent.
        if (tabbed) return tabs.open(uris.first(), rest = uris.drop(1), scans = scanned(intent))
        setIntent(intent)
        phone.switchTo(uris.first())
        phone.queue(uris.drop(1))
        scanned(intent)?.let { phone.addResumedScans(it, uris.first()) }
        needsHome = computeNeedsHome()
    }

    /** The scan draft an intent hands over with its document (a scan for it resumed from Home: ScanActivity.added). */
    private fun scanned(intent: Intent): String? = intent.getStringExtra(ScanActivity.RESULT_DRAFT)

    override fun onSaveInstanceState(outState: Bundle) {
        super.onSaveInstanceState(outState)
        if (!tabbed) phone.uri?.let { outState.putString(STATE_URI, it.toString()) }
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
        if (tabbed) return tabs.open(uri)
        setIntent(Intent(this, ReaderActivity::class.java).setData(uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        phone.reopen(uri)
    }

    /**
     * The file picked for a link to another file: kept across restarts (as a pick is), and read in this reader, which shows it
     * at the place the link names. The intent says the new document, so the reader made again opens it.
     */
    private fun openRemote(uri: Uri) {
        keepAccess(contentResolver, uri)
        // A tablet opens it in a tab beside this one, at the link's place (this one's if it's the document showing).
        tabs.active?.takeIf { tabbed && it.uri != uri }?.let { return tabs.open(uri, it.takeRemote()) }
        setIntent(Intent(this, ReaderActivity::class.java).setData(uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION))
        model?.openRemote(uri)
    }

    private fun share() {
        val uri = model?.uri ?: return
        val send = Intent(Intent.ACTION_SEND).setType("application/pdf").putExtra(Intent.EXTRA_STREAM, uri).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
        startActivity(Intent.createChooser(send, null))
    }

    // The screen sees keys before the focused view, so Ctrl+F works wherever focus is and the arrows
    // read rather than move Compose's focus. This overrides the platform's public
    // Activity.dispatchKeyEvent; androidx's own override, which super reaches, is what lint flags.
    // A tablet's tab keys come first: Ctrl+Page Down is the next tab, not the next screen.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean = (tabbed && tabKey(event)) || keys.handler?.invoke(event) == true || super.dispatchKeyEvent(event)

    /** The tabs' keys, as a browser's: Ctrl+T, W, Shift+T, Tab, Page Up and Down, and 1 to 9. */
    private fun tabKey(e: KeyEvent): Boolean {
        if (e.action != KeyEvent.ACTION_DOWN || !e.isCtrlPressed || e.isAltPressed) return false
        val shift = e.isShiftPressed
        when (e.keyCode) {
            KeyEvent.KEYCODE_T -> if (shift) tabs.reopen() else pickNew()
            KeyEvent.KEYCODE_W -> tabs.strip?.active?.let(tabs::close)
            KeyEvent.KEYCODE_TAB -> tabs.step(if (shift) -1 else 1)
            KeyEvent.KEYCODE_PAGE_DOWN -> tabs.step(1)
            KeyEvent.KEYCODE_PAGE_UP -> tabs.step(-1)
            // Ctrl+1 to 8 the tab at that place, Ctrl+9 the last.
            in KeyEvent.KEYCODE_1..KeyEvent.KEYCODE_9 -> tabs.nth(e.keyCode - KeyEvent.KEYCODE_1)
            else -> return false
        }
        return true
    }

    /** The tabs' keys in the system's keyboard shortcuts list (Meta+/). */
    override fun onProvideKeyboardShortcuts(data: MutableList<KeyboardShortcutGroup>, menu: Menu?, deviceId: Int) {
        super.onProvideKeyboardShortcuts(data, menu, deviceId)
        val ctrl = KeyEvent.META_CTRL_ON
        fun key(label: Int, code: Int, meta: Int = ctrl) = KeyboardShortcutInfo(getString(label), code, meta)
        data += KeyboardShortcutGroup(
            getString(R.string.rotate_view),
            listOf(
                key(R.string.rotate_view_right, KeyEvent.KEYCODE_DPAD_RIGHT, ctrl or KeyEvent.META_SHIFT_ON),
                key(R.string.rotate_view_left, KeyEvent.KEYCODE_DPAD_LEFT, ctrl or KeyEvent.META_SHIFT_ON),
            ),
        )
        if (!tabbed) return
        val keys = mutableListOf(
            key(R.string.new_tab, KeyEvent.KEYCODE_T),
            key(R.string.close_tab, KeyEvent.KEYCODE_W),
            key(R.string.reopen_closed_tab, KeyEvent.KEYCODE_T, ctrl or KeyEvent.META_SHIFT_ON),
            key(R.string.show_next_tab, KeyEvent.KEYCODE_TAB),
            key(R.string.show_previous_tab, KeyEvent.KEYCODE_TAB, ctrl or KeyEvent.META_SHIFT_ON),
            key(R.string.show_next_tab, KeyEvent.KEYCODE_PAGE_DOWN),
            key(R.string.show_previous_tab, KeyEvent.KEYCODE_PAGE_UP),
        )
        for (n in 1..8) keys += KeyboardShortcutInfo(getString(R.string.show_tab_n, n.toString()), KeyEvent.KEYCODE_0 + n, ctrl)
        keys += key(R.string.show_last_tab, KeyEvent.KEYCODE_9)
        data += KeyboardShortcutGroup(getString(R.string.tabs), keys)
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        model?.trim(level)
        // A tablet's background tabs let their tiles go (their documents and edits stay).
        if (tabbed && level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW) tabs.memory()
    }

    override fun onPause() {
        super.onPause()
        val m = model
        // The words typed in a field go in before anything is saved.
        m?.onLeave?.invoke()
        // Where reading is, and how many pages, before Home (resumed next) reads its list.
        m?.savePosition()
        // A clip playing pauses with the reader covered (a call, another app), giving focus back; a tablet's
        // other tabs too, and each tab's place is saved.
        m?.playback?.onPause()
        if (tabbed) tabs.background()
    }

    override fun onStop() {
        super.onStop()
        // Out of sight: the player and its stream go, the clip's place kept for Play.
        model?.playback?.onStop()
    }

    private companion object {
        /** A phone's document as it is now (renamed, or saved as a copy and read on from), for the reader made again. */
        const val STATE_URI = "reader.uri"
    }
}
