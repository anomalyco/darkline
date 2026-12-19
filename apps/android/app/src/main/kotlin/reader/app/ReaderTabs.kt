package reader.app

import android.app.Application
import android.net.Uri
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.core.content.edit
import androidx.core.net.toUri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.ViewModelStore
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.drop
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import java.io.File
import org.json.JSONArray
import reader.engine.Edit
import reader.engine.GoToRTarget
import reader.engine.Tabs

/**
 * A tablet reader's documents, a tab each (a device 600 dp and wider; a phone reads one at a time). The core's tab
 * model ([Tabs]) decides what shows, loads, asks, saves, releases, pauses and trims; this carries it out on each
 * tab's own [ReaderModel], the phone's document object, held in a ViewModelStore of its own so a tab released
 * (closed, or left for Home) clears its model alone. A hidden tab keeps its document, edit session, tiles and
 * place, so showing it again draws its page at once. Kept across a rotation; the list is saved on each Persist
 * and comes back after the process is gone.
 */
class ReaderTabs(app: Application) : AndroidViewModel(app) {
    private class Held(val store: ViewModelStore, val model: ReaderModel, val watch: Job)

    private val prefs = Prefs.prefs(app, Prefs.TABS)
    // Read on the main thread: the strip's first frame needs it, and the file is a few hundred bytes.
    private val tabs = Tabs(prefs.getString(Prefs.TABS, null))
    private val held = HashMap<Long, Held>()
    private val recents by lazy { Recents(app) }
    private val factory = ViewModelProvider.AndroidViewModelFactory.getInstance(app)

    /** What the strip shows; null until there's a tab (an empty strip: the last one closed). */
    var strip by mutableStateOf(tabs.view()?.takeIf { it.tabs.isNotEmpty() })
        private set

    /** The tab on screen. */
    var shown by mutableStateOf<Long?>(null)
        private set

    /** The edited tab whose close is asked about (Save, Don't Save, Cancel). */
    var asking by mutableStateOf<Long?>(null)
        private set

    // A /GoToR link's place, for the tab its file opens in.
    private var remote: GoToRTarget? = null

    // The tabs hidden lately, the newest first. The first few keep their screen's tiles (going back and forth
    // between a few documents is the common case); the rest keep only the previews of the pages they showed, so
    // they too show their page at once, sharp a moment later. Every hidden tab keeping a screen (16 MB at
    // 2560 × 1600) would be 500 MB at 30 tabs.
    private val behind = ArrayDeque<Long>()
    private val screenBytes = app.resources.displayMetrics.let { it.widthPixels * it.heightPixels * 4 * 2 }

    fun model(id: Long?): ReaderModel? = id?.let { held[it]?.model }

    val active: ReaderModel? get() = model(strip?.active ?: shown)

    private var begun = false

    /**
     * The reader made: after the process was gone ([restore]), the tabs as they were, the active one loaded and the
     * rest as they're shown; else (or with none left) [uris]' first in a tab beside them. False: nothing to show.
     * Made again with this model alive (a configuration change), it's all there already. [scans]: a scan draft handed
     * over with the document (ReaderModel.addResumedScans).
     */
    fun begin(restore: Boolean, uris: List<Uri>, scans: String? = null): Boolean {
        if (begun) return true
        begun = true
        if (restore) {
            send(Tabs.Event.Start)
            if (!strip?.tabs.isNullOrEmpty()) return true
            strip = null
        }
        open(uris.firstOrNull() ?: return false, rest = uris.drop(1), scans = scans)
        return true
    }

    /**
     * Opens [uri] in a new tab after the active one, or shows the tab it's open in; [link]: a /GoToR link's place in
     * it; [rest]: the other files of a share, into the recent list as a phone's go; [scans]: a scan draft for it, its
     * pages added once it's open.
     */
    fun open(uri: Uri, link: GoToRTarget? = null, rest: List<Uri> = emptyList(), scans: String? = null, group: Long? = null) {
        viewModelScope.launch {
            // The provider's name, a call to another process, off the main thread.
            val title = withContext(Dispatchers.IO) { displayName(getApplication(), recents, uri) }
            keepCamera()
            remote = link
            send(Tabs.Event.Open(uri.toString(), title))
            remote = null
            if (group != null) strip?.active?.let { send(Tabs.Event.SetGroup(it, group)) }
            active?.queue(rest)
            scans?.let { active?.addResumedScans(it, uri) }
        }
    }

    fun select(id: Long) = moving(Tabs.Event.Select(id))

    fun step(by: Int) = moving(Tabs.Event.Step(by))

    fun nth(n: Int) = moving(Tabs.Event.Nth(n))

    fun reopen() = moving(Tabs.Event.Reopen)

    /** A tab on Recently Closed other than the newest: opened again at its camera. */
    fun reopen(t: Tabs.ClosedTab) = moving(Tabs.Event.Open(t.doc, t.title, t.camera))

    fun closed(): List<Tabs.ClosedTab> = tabs.closed()

    fun close(id: Long) = moving(Tabs.Event.Close(id))

    fun closeOthers(id: Long) = moving(Tabs.Event.CloseOthers(id))

    fun move(id: Long, to: Int) = send(Tabs.Event.Move(id, to))

    fun mute(id: Long, muted: Boolean) = send(Tabs.Event.Mute(id, muted))

    fun newGroup(id: Long, name: String, color: Int) = send(Tabs.Event.NewGroup(id, name, color))

    fun setGroup(id: Long, group: Long?) = send(Tabs.Event.SetGroup(id, group))

    fun editGroup(group: Long, name: String, color: Int, collapsed: Boolean) = send(Tabs.Event.EditGroup(group, name, color, collapsed))

    fun ungroup(group: Long) = send(Tabs.Event.Ungroup(group))

    fun closeGroup(group: Long) = send(Tabs.Event.CloseGroup(group))

    fun moveGroup(group: Long, to: Int) = send(Tabs.Event.MoveGroup(group, to))

    fun layout(vertical: Boolean, width: Float, pinned: Boolean) = send(Tabs.Event.Layout(vertical, width.coerceIn(180f, 420f), pinned))

    fun toggleVertical() = strip?.layout?.let { layout(!it.vertical, it.width, it.pinned) }

    fun togglePin() = strip?.layout?.let { layout(it.vertical, it.width, !it.pinned) }

    fun answer(choice: Tabs.Choice) {
        asking = null
        send(Tabs.Event.Answer(choice))
    }

    /**
     * Back, and the bar's arrow: with one tab it closes (asking if it's edited) and the reader goes, as a phone's
     * does; with more, Home, the tabs kept for the next document opened.
     */
    fun back(home: () -> Unit) {
        val s = strip ?: return home()
        if (s.tabs.size >= 2) leave(home) else s.active?.let(::close) ?: home()
    }

    /** To Home with the tabs kept: every document released unsaved (the journal keeps its edits), the list saved. */
    fun leave(home: () -> Unit) {
        keepCamera()
        send(Tabs.Event.Leave)
        home()
    }

    /** The reader covered or out of sight: what plays pauses, and where each tab stands is saved. */
    fun background() {
        keepCamera()
        send(Tabs.Event.Background)
    }

    /** Memory short: the background tabs' render caches go. */
    fun memory() = send(Tabs.Event.Memory)

    // Where the tab showing stands, before an event that may hide, close or release it; and the words typed in its
    // form field put in first (hiding the tab disposes its screen, and the field's editor with what it held).
    private fun keepCamera() {
        val id = shown ?: return
        val m = model(id) ?: return
        m.onLeave?.invoke()
        m.camera()?.let { send(Tabs.Event.CameraMoved(id, it)) }
    }

    private fun moving(e: Tabs.Event) {
        keepCamera()
        send(e)
    }

    private fun send(e: Tabs.Event) {
        val reply = tabs.step(e)
        for (fx in reply.effects) perform(fx, e)
        reply.view?.let { strip = it }
    }

    private fun perform(fx: Tabs.Effect, cause: Tabs.Event) {
        when (fx) {
            is Tabs.Effect.Load -> {
                val store = ViewModelStore()
                val m = ViewModelProvider(store, factory)[ReaderModel::class.java]
                held[fx.id] = Held(store, m, watch(fx.id, m))
                // Renamed, or a copy saved and read on from: the tab is that document now (what it restores, and
                // what opening it again finds).
                m.onMoved = { u, title -> send(Tabs.Event.Renamed(fx.id, u.toString(), title)) }
                // A document just opened reads on where it stopped (the recent list's place), not at a new tab's top.
                val fresh = cause is Tabs.Event.Open && cause.camera == null && fx.camera == Tabs.Camera(0, 0f, 1f)
                m.open(fx.doc.toUri(), fx.camera.takeUnless { fresh }, remote.takeIf { fresh })
            }
            is Tabs.Effect.Show -> {
                shown = fx.id
                behind.remove(fx.id)
                // Its file may have changed while it was hidden: asked as it shows.
                model(fx.id)?.checkFit()
            }
            is Tabs.Effect.Hide -> model(fx.id)?.let { m ->
                m.savePosition()
                m.camera()?.let { send(Tabs.Event.CameraMoved(fx.id, it)) }
                m.playback.hidden()
                m.hideCaches(screenBytes)
                behind.remove(fx.id)
                behind.addFirst(fx.id)
                while (behind.size > SCREENS_KEPT) model(behind.removeLast())?.hideCaches(0)
            }
            is Tabs.Effect.Ask -> asking = fx.id
            // A file changed or gone under the edits refuses: the tab stays, edited, and shows its prompt (or Save As).
            is Tabs.Effect.Save -> model(fx.id)?.save(refused = {
                send(Tabs.Event.Saved(fx.id, false))
                select(fx.id)
            }) { ok -> send(Tabs.Event.Saved(fx.id, ok)) } ?: send(Tabs.Event.Saved(fx.id, false))
            is Tabs.Effect.Discard -> model(fx.id)?.dropEdits()
            is Tabs.Effect.Release -> held.remove(fx.id)?.let { h ->
                behind.remove(fx.id)
                h.model.savePosition()
                h.watch.cancel()
                h.store.clear()
                if (shown == fx.id) shown = null
                if (asking == fx.id) asking = null
            }
            is Tabs.Effect.Pause -> model(fx.id)?.playback?.pause()
            is Tabs.Effect.Mute -> model(fx.id)?.playback?.mute(fx.muted)
            is Tabs.Effect.Trim -> model(fx.id)?.hideCaches(0)
            // apply(): written off the main thread, and always before the activity's onStop returns.
            Tabs.Effect.Persist -> prefs.edit { putString(Prefs.TABS, tabs.saved()) }
        }
    }

    /** What the tab's model reports back to the tab model: its edits, its clip playing, its mute, a file that's gone. */
    private fun watch(id: Long, m: ReaderModel): Job = viewModelScope.launch {
        launch { m.edits.collect { s -> if (s != null) send(Tabs.Event.Edited(id, s.unsaved)) } }
        launch { snapshotFlow { m.playback.playing }.collect { send(Tabs.Event.Playing(id, it)) } }
        // Its own mute (the bar's, with one tab); the tab model's comes back here as the same value.
        launch { snapshotFlow { m.playback.muted }.drop(1).collect { send(Tabs.Event.Mute(id, it)) } }
        // A file gone with other tabs open drops its tab, unless edits are journaled for it (they open from the
        // journal's base instead: never dropped); the only tab keeps the phone's screen, which offers to choose
        // the file again.
        launch {
            m.state.collect { s ->
                if (s is ReaderModel.State.Failed && s.failure == ReaderModel.Failure.Gone && (strip?.tabs?.size ?: 0) > 1 && !journaled(m.uri.toString())) {
                    send(Tabs.Event.Gone(id))
                }
            }
        }
    }

    /** Whether a journal holds unsaved edits for [doc] (the edit session's key: the document's URI). */
    private suspend fun journaled(doc: String): Boolean = withContext(Dispatchers.IO) {
        val list = JSONArray(Edit.journals(File(getApplication<Application>().filesDir, "journals").path))
        (0 until list.length()).any { i -> list.getJSONObject(i).let { it.optString("key") == doc && it.optInt("edits") > 0 } }
    }

    override fun onCleared() {
        held.values.forEach { it.store.clear() }
        held.clear()
        tabs.close()
    }

    private companion object {
        const val SCREENS_KEPT = 3
    }
}
