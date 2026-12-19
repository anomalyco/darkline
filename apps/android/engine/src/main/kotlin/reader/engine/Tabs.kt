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
        /** A group with [name] and colour [color] (0..7), holding tab [id]. */
        class NewGroup(val id: Long, val name: String, val color: Int) : Event("new_group")
        /** Puts tab [id] in group [group], or out of any group (null). */
        class SetGroup(val id: Long, val group: Long?) : Event("set_group")
        class EditGroup(val group: Long, val name: String, val color: Int, val collapsed: Boolean) : Event("edit_group")
        class Ungroup(val group: Long) : Event("ungroup")
        class CloseGroup(val group: Long) : Event("close_group")
        class MoveGroup(val group: Long, val to: Int) : Event("move_group")
        class Layout(val vertical: Boolean, val width: Float, val pinned: Boolean) : Event("layout")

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
                is NewGroup -> o.put("id", id).put("name", name).put("color", color)
                is SetGroup -> {
                    o.put("id", id)
                    if (group == null) o.put("group", JSONObject.NULL) else o.put("group", group)
                }
                is EditGroup -> o.put("group", group).put("name", name).put("color", color).put("collapsed", collapsed)
                is Ungroup -> o.put("group", group)
                is CloseGroup -> o.put("group", group)
                is MoveGroup -> o.put("group", group).put("to", to.coerceAtLeast(0))
                is Layout -> o.put("vertical", vertical).put("width", width.toDouble()).put("pinned", pinned)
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

    /** A tab as the strip shows it; [audio] null: no speaker; [group] its group's id, if any. */
    class Row(val id: Long, val title: String, val edited: Boolean, val audio: Audio?, val group: Long? = null)

    /** A named, coloured group (colour 0..7 in the palette); collapsed hides its tabs in the rail. */
    class Group(val id: Long, val name: String, val color: Int, val collapsed: Boolean)

    /** The tab chrome's layout: vertical rail or top strip, rail width in dp, pinned (expanded) or collapsed. */
    data class Layout(val vertical: Boolean = false, val width: Float = 240f, val pinned: Boolean = true)

    /** What the strip shows; [closed]: Recently Closed's count. */
    class View(val tabs: List<Row>, val active: Long?, val closed: Int, val groups: List<Group> = emptyList(), val layout: Layout = Layout())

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
        return effects to o.optJSONObject("view")?.let(::viewOf)
    }

    private fun viewOf(v: JSONObject): View {
        val rows = v.getJSONArray("tabs")
        val tabs = (0 until rows.length()).map { i ->
            val r = rows.getJSONObject(i)
            val audio = when (r.optString("audio")) {
                "playing" -> Audio.PLAYING
                "muted" -> Audio.MUTED
                else -> null
            }
            val group = if (r.has("group") && !r.isNull("group")) r.getLong("group") else null
            Row(r.getLong("id"), r.getString("title"), r.getBoolean("edited"), audio, group)
        }
        val groups = v.optJSONArray("groups")?.let { a ->
            (0 until a.length()).map { i ->
                val g = a.getJSONObject(i)
                Group(g.getLong("id"), g.optString("name"), g.optInt("color").coerceIn(0, 7), g.optBoolean("collapsed"))
            }
        } ?: emptyList()
        val layout = v.optJSONObject("layout")?.let(::layoutOf) ?: Layout()
        return View(tabs, if (v.isNull("active")) null else v.getLong("active"), v.optInt("closed"), groups, layout)
    }

    private fun layoutOf(o: JSONObject) = Layout(
        vertical = o.optBoolean("vertical", false),
        width = o.optDouble("width", 240.0).toFloat().coerceIn(180f, 420f),
        pinned = o.optBoolean("pinned", true),
    )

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
            val group = if (t.has("group") && !t.isNull("group")) t.getLong("group") else null
            Row(t.getLong("id"), t.getString("title"), t.getBoolean("edited"), null, group)
        }
        val groups = o.optJSONArray("groups")?.let { a ->
            (0 until a.length()).map { i ->
                val g = a.getJSONObject(i)
                Group(g.getLong("id"), g.optString("name"), g.optInt("color").coerceIn(0, 7), g.optBoolean("collapsed"))
            }
        } ?: emptyList()
        val layout = o.optJSONObject("layout")?.let(::layoutOf) ?: Layout()
        return View(rows, if (o.isNull("active")) null else o.getLong("active"), o.optJSONArray("closed")?.length() ?: 0, groups, layout)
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
