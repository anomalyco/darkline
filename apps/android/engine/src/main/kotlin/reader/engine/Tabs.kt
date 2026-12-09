package reader.engine

import java.io.Closeable
import org.json.JSONObject
import reader.ffi.Native

/**
 * One tablet window's tabs: the core's tablet tab model (reader_tabs_*). Send an event, carry out its effects in
 * order, redraw the strip when the reply has a view, and save [saved] after a [Effect.Persist]. Used from one
 * thread at a time (the main thread).
 */
class Tabs(saved: String? = null) : Closeable {
    private var handle = Native.tabsNew(saved)

    /** [offset]: how far down the page, 0..1; [zoom]: 1 = fit. */
    data class Camera(val page: Int, val offset: Float, val zoom: Float) {
        internal fun json() = JSONObject().put("page", page).put("offset", offset.toDouble()).put("zoom", zoom.toDouble())

        internal companion object {
            fun of(o: JSONObject) = Camera(o.getInt("page"), o.getDouble("offset").toFloat(), o.getDouble("zoom").toFloat())
        }
    }

    enum class Choice(internal val json: String) { SAVE("save"), DONT_SAVE("dont_save"), CANCEL("cancel") }

    sealed class Event(private val type: String) {
        object Start : Event("start")
        class Open(val doc: String, val title: String, val camera: Camera? = null) : Event("open")
        class Select(val id: Long) : Event("select")
        /** +1 next, -1 previous, wrapping. */
        class Step(val by: Int) : Event("step")
        /** 0-based; 8 and up: the last tab. */
        class Nth(val n: Int) : Event("nth")
        class Close(val id: Long) : Event("close")
        class CloseOthers(val id: Long) : Event("close_others")
        class Answer(val choice: Choice) : Event("answer")
        class Saved(val id: Long, val ok: Boolean) : Event("saved")
        class Move(val id: Long, val to: Int) : Event("move")
        /** The tab and its live session move to another window: nothing is released; the other window opens it with its camera, then [Edited]. */
        class Detach(val id: Long) : Event("detach")
        /** The tab's document moved to another reference (Rename, Save As). */
        class Renamed(val id: Long, val doc: String, val title: String) : Event("renamed")
        object Reopen : Event("reopen")
        class CameraMoved(val id: Long, val camera: Camera) : Event("camera")
        class Edited(val id: Long, val edited: Boolean) : Event("edited")
        class Loaded(val id: Long) : Event("loaded")
        /** The document can't be opened and has no journal. */
        class Gone(val id: Long) : Event("gone")
        class Playing(val id: Long, val playing: Boolean) : Event("playing")
        class Mute(val id: Long, val muted: Boolean) : Event("mute")
        /** A clip started in another window (its reply's [Reply.others] says so already: rarely sent). */
        object Silence : Event("silence")
        object Background : Event("background")
        object Memory : Event("memory")
        object Leave : Event("leave")

        internal fun json(): String {
            val o = JSONObject().put("type", type)
            when (this) {
                is Open -> o.put("doc", doc).put("title", title).also { camera?.let { c -> o.put("camera", c.json()) } }
                is Select -> o.put("id", id)
                is Step -> o.put("by", by)
                is Nth -> o.put("n", n.coerceAtLeast(0))
                is Close -> o.put("id", id)
                is CloseOthers -> o.put("id", id)
                is Answer -> o.put("choice", choice.json)
                is Saved -> o.put("id", id).put("ok", ok)
                is Move -> o.put("id", id).put("to", to.coerceAtLeast(0))
                is Detach -> o.put("id", id)
                is Renamed -> o.put("id", id).put("doc", doc).put("title", title)
                is CameraMoved -> o.put("id", id).put("camera", camera.json())
                is Edited -> o.put("id", id).put("edited", edited)
                is Loaded -> o.put("id", id)
                is Gone -> o.put("id", id)
                is Playing -> o.put("id", id).put("playing", playing)
                is Mute -> o.put("id", id).put("muted", muted)
                Start, Reopen, Silence, Background, Memory, Leave -> {}
            }
            return o.toString()
        }
    }

    sealed class Effect {
        /** Open the document and its edit session at [camera], recovering its journal. */
        class Load(val id: Long, val doc: String, val camera: Camera) : Effect()
        class Show(val id: Long) : Effect()
        /** Off screen: its videos pause, its sounds keep playing. */
        class Hide(val id: Long) : Effect()
        /** Save / Don't Save / Cancel; answer with [Event.Answer]. */
        class Ask(val id: Long) : Effect()
        /** Write the file, then send [Event.Saved]. The only effect that writes it. */
        class Save(val id: Long) : Effect()
        /** Drop the unsaved edits and the journal. */
        class Discard(val id: Long) : Effect()
        /** End the edit session (the journal keeps unsaved edits) and close the document. */
        class Release(val id: Long) : Effect()
        class Pause(val id: Long) : Effect()
        class Mute(val id: Long, val muted: Boolean) : Effect()
        /** Drop render caches, never the edit session. */
        class Trim(val id: Long) : Effect()
        object Persist : Effect()

        internal companion object {
            fun of(o: JSONObject): Effect? {
                val id = o.optLong("id")
                return when (o.getString("type")) {
                    "load" -> Load(id, o.getString("doc"), Camera.of(o.getJSONObject("camera")))
                    "show" -> Show(id)
                    "hide" -> Hide(id)
                    "ask" -> Ask(id)
                    "save" -> Save(id)
                    "discard" -> Discard(id)
                    "release" -> Release(id)
                    "pause" -> Pause(id)
                    "mute" -> Mute(id, o.getBoolean("muted"))
                    "trim" -> Trim(id)
                    "persist" -> Persist
                    else -> null
                }
            }
        }
    }

    enum class Audio { PLAYING, MUTED }

    /** A tab as the strip shows it; [audio] null: no speaker. */
    class Row(val id: Long, val title: String, val edited: Boolean, val audio: Audio?)

    /** What the strip shows; [closed]: Recently Closed's count. */
    class View(val tabs: List<Row>, val active: Long?, val closed: Int)

    /** [view] is null when nothing the strip shows changed. */
    class Reply(val effects: List<Effect>, val view: View?, val others: List<Other> = emptyList())

    /** Another window a clip starting here paused (one clip heard in the app): hand it [effects] and [view]. */
    class Other(val window: Long, val effects: List<Effect>, val view: View?)

    /** This window's id, as other windows' replies name it in [Reply.others]. */
    val window: Long get() = Native.tabsWindow(handle)

    /** One event's effects and, when it changed, the strip. An event the core refuses does nothing. */
    fun step(event: Event): Reply {
        val json = Native.tabsStep(handle, event.json()) ?: return Reply(emptyList(), null)
        val o = JSONObject(json)
        val (effects, view) = parse(o)
        val others = o.optJSONArray("others")?.let { a ->
            (0 until a.length()).map { i -> a.getJSONObject(i).let { x -> parse(x).let { (fx, v) -> Other(x.getLong("window"), fx, v) } } }
        } ?: emptyList()
        return Reply(effects, view, others)
    }

    private fun parse(o: JSONObject): Pair<List<Effect>, View?> {
        val fx = o.getJSONArray("effects")
        val effects = (0 until fx.length()).mapNotNull { Effect.of(fx.getJSONObject(it)) }
        val view = o.optJSONObject("view")?.let { v ->
            val rows = v.getJSONArray("tabs")
            View(
                (0 until rows.length()).map { i ->
                    val r = rows.getJSONObject(i)
                    val audio = when (r.optString("audio")) {
                        "playing" -> Audio.PLAYING
                        "muted" -> Audio.MUTED
                        else -> null
                    }
                    Row(r.getLong("id"), r.getString("title"), r.getBoolean("edited"), audio)
                },
                if (v.isNull("active")) null else v.getLong("active"),
                v.getInt("closed"),
            )
        }
        return effects to view
    }

    /** The tabs to save (preferences), after a [Effect.Persist]. */
    fun saved(): String? = Native.tabsSaved(handle)

    /**
     * The strip of a list just restored, before any step: a reply has a view only when the strip changed, and opening
     * the tab that was active changes nothing. Nothing plays yet.
     */
    fun view(): View? {
        val o = saved()?.let(::JSONObject) ?: return null
        val list = o.optJSONArray("tabs") ?: return null
        val rows = (0 until list.length()).map { i ->
            val t = list.getJSONObject(i)
            Row(t.getLong("id"), t.getString("title"), t.getBoolean("edited"), null)
        }
        return View(rows, if (o.isNull("active")) null else o.getLong("active"), o.optJSONArray("closed")?.length() ?: 0)
    }

    /** A tab on Recently Closed: what [Event.Open] takes to bring it back. */
    class ClosedTab(val doc: String, val title: String, val camera: Camera)

    /** Recently Closed, newest first, from the saved form (the strip's [View] only counts them). */
    fun closed(): List<ClosedTab> {
        val list = saved()?.let { JSONObject(it).optJSONArray("closed") } ?: return emptyList()
        return (list.length() - 1 downTo 0).map { i ->
            val t = list.getJSONObject(i).getJSONObject("tab")
            ClosedTab(t.getString("doc"), t.getString("title"), Camera.of(t.getJSONObject("camera")))
        }
    }

    override fun close() {
        if (handle != 0L) Native.tabsFree(handle)
        handle = 0L
    }
}