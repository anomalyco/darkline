package reader.app

import android.app.Application
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import java.net.IDN
import java.util.concurrent.atomic.AtomicLong
import org.json.JSONArray
import org.json.JSONObject
import reader.engine.Change
import reader.engine.Document
import reader.engine.Edit
import reader.engine.Field
import reader.engine.SubmitConfirmation
import reader.engine.SubmitTarget

/**
 * Document scripts (a PDF's JavaScript) in the reader: the thin adapter between the core's wire ([Edit.fire]: one event
 * in as reader.js_event/1, its outcome out as reader.js/1, nothing called back) and what the reader shows, as the
 * desktop's apps/desktop/src/js.rs and iOS's DocumentScripts. The core runs the scripts and applies their change as one
 * step to undo; this turns their requests into the reader's own: a dialog, a page, a focused field, the print dialog, a
 * link or a reset asked about first. Nothing here reads a script.
 *
 * Scripts run by default (Settings ▸ General ▸ Run document scripts): the engine is confined, so a scripted form just
 * works and shows nothing extra. A document without scripts costs nothing: [present] comes from the catalog's probe as
 * the session begins and from the fields' flags as pages' fields are read, every call checks it first, and the core makes
 * its VM with the first event. Off, or stopped for the document, a neutral notice under the top bar offers Turn on.
 *
 * A script's question pauses its event: the dialog shows it, and the answer fires the same event again with every answer
 * so far until it completes, the document touched once. A value check's alerts (typing, committing) are said under the
 * field instead (DESIGN.md: errors). Undo and redo run nothing: their step holds what the scripts made.
 */
class DocumentScripts internal constructor(private val model: ReaderModel) {
    /** What running an event did: the scripts don't run here, or it ran to its end (a value check's verdict and text). */
    sealed interface Ran {
        data object Off : Ran
        class Done(val accepted: Boolean, val text: String?) : Ran
    }

    /** A question a script waits on: an alert (its [buttons], nType 0–3) or a response ([password]: masked). */
    class Question(val id: Int, val kind: String, val buttons: Int, val title: String?, val message: String, val default: String, val password: Boolean)

    /** A question shown, and how to go on once it's answered ([event] null: an accepted value check's words, only shown). */
    class Prompt(
        val event: JSONObject?,
        val answers: Map<Int, Any>,
        val question: Question,
        /** The dialog's title and accessible name, naming the document (never the script's title). */
        val header: String,
        /** The script's own title, if it gave one: shown muted in the body, never as the header. */
        val subtitle: String?,
        val message: String,
        val done: ((Ran) -> Unit)?,
    ) {
        val since = SystemClock.elapsedRealtime()
        val response get() = question.kind == "response"
    }

    /**
     * A link to open or a reset to make, asked first. [id] names the request the dialog showed: an answer that arrives
     * after another request replaced it is ignored, so a stale tap never opens a link the person isn't looking at.
     */
    sealed class Ask {
        abstract val id: Long

        /**
         * `host` is the punycode name the dialog shows (the core's `display_host`), never the link's native-script form.
         * [leakedFields] are the form's fields whose text the address carries in its query or fragment, which opening it would share with [host].
         */
        data class Link(val uri: String, val host: String, val leakedFields: List<String>) : Ask() {
            override val id = nextAskId()
        }

        data class Reset(val fields: List<String>, val exclude: Boolean) : Ask() {
            override val id = nextAskId()
        }

        /** A form submit a person clicked, serialized and ready to confirm. */
        data class Submit(val prepared: SubmitConfirmation) : Ask() {
            override val id = nextAskId()
        }

        private companion object {
            /** Every request's own name, from one counter: a new instance never shares one. */
            val ids = AtomicLong()

            fun nextAskId() = ids.incrementAndGet()
        }
    }

    /** A request that was refused, said in a pill until it's closed. */
    sealed interface Said {
        data object Link : Said
        /** A submit no click asked for, with the host to name. */
        data class SubmitAuto(val host: String) : Said
        /** A plain http submit, with the host to name. */
        data class SubmitHttp(val host: String) : Said
        /** A submit to a local or private address, with the host to name. */
        data class SubmitPrivate(val host: String) : Said
        /** A submit to anything but http(s), or a malformed address. */
        data object SubmitScheme : Said
        /** A submit in flight, with the host to name. */
        data class SubmitSending(val host: String) : Said
        /** The server accepted the form. */
        data class SubmitSent(val host: String, val status: Int) : Said
        /** The server answered with an error status. */
        data class SubmitFailed(val host: String, val status: Int) : Said
        /** No connection was made. */
        data class SubmitNetwork(val host: String) : Said
        /** The destination resolves to a local or private address. */
        data class SubmitPrivateFailed(val host: String) : Said
        data object Launch : Said
    }

    /** A failed send says its words in the danger colour; a refusal and a receipt stay neutral. */
    val pillFailed: Boolean
        get() = said is Said.SubmitFailed || said is Said.SubmitNetwork || said is Said.SubmitPrivateFailed

    /** A value a field's scripts refused: the field's name and what's said under it. */
    class FieldError(val field: String, val words: String)

    private class Fired(val outcome: JSONObject?, val change: Change?, val edited: Document?, val alerts: List<String>, val answers: Map<Int, Any>, val poisoned: Boolean, val beginFailed: Boolean)

    /** The document has scripts. */
    var present by mutableStateOf(false)
        private set
    /** Turned on for this document (the notice's Turn on while Settings has them off). */
    private var on by mutableStateOf(false)
    /** Stopped for this document: a dialog's Stop scripts, or too many dialogs. */
    private var stopped by mutableStateOf(false)
    /** Too many dialogs: the pill with Resume shows. */
    var paused by mutableStateOf(false)
        private set
    /** A script ran past its time or memory, and the document's scripts ended. */
    var failed by mutableStateOf(false)
        private set
    /** The notice was closed. */
    var dismissed by mutableStateOf(false)
    var prompt by mutableStateOf<Prompt?>(null)
        private set
    /** The confirmation showing, and the ones behind it (the scripts may ask twice in one event). */
    private val asks = AskQueue()
    val ask: Ask? get() = asks.ask
    var said by mutableStateOf<Said?>(null)
    var fieldError by mutableStateOf<FieldError?>(null)
        private set
    /** What's typed in answer to app.response. */
    var answer by mutableStateOf("")
    /** Settings' switch, read as the session begins and as the reader comes back to the front ([refresh]). */
    private var enabled by mutableStateOf(true)
    private var session by mutableStateOf(false)

    /** The core's session was given its scripts; the document's open scripts ran; the page they last saw open. */
    private var begun = false
    private var opened = false
    private var page: Int? = null
    /** When the last few seconds' dialogs showed ([BURST]). */
    private val shown = ArrayList<Long>()
    private val main = Handler(Looper.getMainLooper())
    private var timer: Runnable? = null

    /** The screen's: a page shown (a script's GoTo, [top] points down it), a field typed in (SetFocus), the print dialog. */
    var onGoTo: ((Int, Float?) -> Unit)? = null
    var onFocusField: ((String) -> Unit)? = null
    var onPrint: (() -> Unit)? = null

    private val app get() = model.getApplication<Application>()

    /** The document's scripts run now. */
    val runs get() = present && session && !stopped && !failed && (on || enabled)

    /** The notice under the top bar's words: a document with scripts whose scripts don't run (null while they do, once closed, or while the paused pill says it). */
    val notice: Int?
        get() = when {
            !present || dismissed || paused || !session || runs -> null
            failed -> R.string.scripts_failed_notice
            stopped -> R.string.scripts_stopped_notice
            else -> R.string.scripts_off_notice
        }

    /** Settings' switch read again (the reader back in front: Settings may have changed it). */
    fun refresh() {
        enabled = Prefs.prefs(app, Prefs.APP).getBoolean(Prefs.SCRIPTS, true)
        openIfNeeded()
    }

    // ---- The document's lifecycle ----

    /** The session began (once the document shows): whether its catalog carries scripts ([hints], READER_JS_*), and its open scripts if so. */
    internal fun begun(hints: Int) {
        session = true
        enabled = Prefs.prefs(app, Prefs.APP).getBoolean(Prefs.SCRIPTS, true)
        if (hints and Edit.JS_CATALOG != 0) present = true
        openIfNeeded()
    }

    /** A page's fields were read: a field with an action or a script of its own means scripts. */
    internal fun read(fields: List<Field>) {
        if (present || fields.none { it.scripted }) return
        present = true
        openIfNeeded()
    }

    /** The page in view changed: the one left closes, the one shown opens. */
    fun pageChanged(now: Int) {
        if (!runs) return
        if (!opened) return openIfNeeded()
        val was = page ?: return
        if (was == now || prompt != null) return
        page = now
        run(event("page_close").put("page", was)) { r -> if (r is Ran.Done) run(event("page_open").put("page", now)) }
    }

    private fun openIfNeeded() {
        if (!runs || opened || prompt != null) return
        opened = true
        // `open` runs page 0's `/AA /O`; record page 0 so opening directly on a later page
        // still fires that page's `page_open` once `open` finishes.
        page = 0
        val start = model.page
        run(event("open")) { r ->
            if (r is Ran.Done && start != 0) pageChanged(start)
        }
    }

    /** Before a save (WS): its change goes into the save, on the session's thread ahead of it. */
    fun willSave() {
        if (runs) run(event("doc_will_save"))
    }

    /** After a save (DS). */
    fun didSave() {
        if (runs) run(event("doc_did_save"))
    }

    /** Before a print (WP): [then] prints once its change is in (or the scripts don't run). */
    fun willPrint(then: () -> Unit) {
        if (!runs) return then()
        run(event("doc_will_print")) { then() }
    }

    /** The print dialog closed (DP). */
    fun didPrint() {
        if (runs) run(event("doc_did_print"))
    }

    /** Closing (WC): the scripts run a last time, ahead of the session's end; then the VM goes. */
    internal fun closing() {
        cancelTimer()
        asks.clear()
        if (!begun) return
        begun = false
        model.endScripts()
    }

    // ---- Fields ----

    /** A field took the keyboard (Fo) or let go of it (Bl). */
    fun focused(f: Field) {
        if (runs && f.scripted) run(event("focus").put("name", f.name))
    }

    fun blurred(f: Field) {
        if (runs && f.scripted) run(event("blur").put("name", f.name))
    }

    /** Typing in [f] turned [before] into [now], through its keystroke script if it has one: [put] hears the text it leaves when that isn't what was typed (a keystroke refused goes back). */
    fun keystroke(f: Field, before: String, now: String, put: (String) -> Unit) {
        if (!runs || !f.keystrokeScript) return
        val a = before.codePoints().toArray()
        val b = now.codePoints().toArray()
        var pre = 0
        while (pre < a.size && pre < b.size && a[pre] == b[pre]) pre++
        var suf = 0
        while (suf < a.size - pre && suf < b.size - pre && a[a.size - 1 - suf] == b[b.size - 1 - suf]) suf++
        val change = String(b, pre, b.size - suf - pre)
        val e = event("keystroke").put("name", f.name).put("value", before).put("change", change).put("sel_start", pre).put("sel_end", a.size - suf).put("commit", false)
        run(e) { r ->
            if (r !is Ran.Done) return@run
            val shown = if (r.accepted) r.text ?: now else before
            if (shown != now) put(shown)
        }
    }

    /**
     * Commits [text] to text field [f] ([key]: 0 none, 1 a tap away, 2 Return, 3 the next field) through its scripts:
     * [done] hears whether it was taken (refused, the error's under the field), or null when the scripts don't run here
     * (the caller writes it itself).
     */
    fun commit(f: Field, text: String, key: Int, done: (Boolean?) -> Unit) {
        if (!runs) return done(null)
        run(event("keystroke").put("name", f.name).put("value", text).put("commit", true).put("commit_key", key)) { r ->
            done(if (r is Ran.Done) r.accepted else null)
        }
    }

    /** A check box flipped through the scripts; false when they don't run here (the caller does it). */
    fun toggle(f: Field): Boolean {
        if (!runs) return false
        run(event("toggle").put("name", f.name))
        return true
    }

    /** A choice's options picked through the scripts; false when they don't run here. */
    fun choose(f: Field, indices: IntArray): Boolean {
        if (!runs) return false
        run(event("choose").put("name", f.name).put("picked", JSONArray(indices.toList())))
        return true
    }

    /** The calculations again, after a change made without the scripts (a radio button chosen). */
    fun calculate() {
        if (runs) run(event("calculate"))
    }

    /** A push button tapped: its down, its action, its up. */
    fun click(f: Field) {
        if (runs) run(event("click").put("name", f.name))
    }

    /** The error under field [name], if its scripts refused what was typed. */
    fun error(name: String?) = fieldError?.takeIf { it.field == name }?.words

    /** The field's text changed, or it was put back, or undo moved the document: its error goes. */
    fun clearError() {
        fieldError = null
    }

    // ---- Turning them on and off ----

    /** The notice's Turn on and the pill's Resume: this document's scripts run (its open scripts too, if they haven't), whatever stopped them. */
    fun turnOn() {
        if (failed) opened = false
        on = true
        stopped = false
        paused = false
        failed = false
        dismissed = false
        shown.clear()
        openIfNeeded()
    }

    /** A dialog's Stop scripts: the document's scripts stop until they're turned on again; the question goes unanswered. */
    fun stop() {
        val p = prompt
        stopped = true
        prompt = null
        asks.clear()
        dismissed = false
        cancelTimer()
        p?.done?.invoke(Ran.Off)
    }

    /** The pill's Close: paused, they stay so (the notice offers Turn on); else the refusal goes. */
    fun closePill() {
        if (paused) paused = false else said = null
    }

    /** The dialog's answer: a button (0 the one that goes on, 1 the other) or the words typed; the event replays with it. */
    fun answerWith(a: Any) {
        val p = prompt ?: return
        prompt = null
        answer = ""
        if (SystemClock.elapsedRealtime() - p.since >= DWELL_MS) shown.clear()
        val event = p.event
        if (event == null) {
            p.done?.invoke(Ran.Done(true, null))
            // Nothing replays to arm the timers again: one that came due behind the dialog runs now.
            return fireHeld()
        }
        run(event, p.answers + (p.question.id to a), p.done)
    }

    /**
     * The confirmation's verb: the link opened, or the fields cleared (one step to undo). [a] is the request the dialog
     * showed: one answered after another request replaced it does nothing, so a stale tap opens nothing. [open] opens a link.
     */
    fun confirm(a: Ask, open: (String) -> Unit) {
        if (!asks.answer(a)) return
        when (a) {
            is Ask.Link -> if (linkAllowed(a.uri)) open(a.uri)
            is Ask.Reset -> run(event("reset").put("fields", JSONArray(a.fields)).put("exclude", a.exclude))
            is Ask.Submit -> Unit
        }
        fireHeld()
    }

    /** The dialog's Cancel: the request showing goes, and the one behind it shows. */
    fun cancelAsk(a: Ask) {
        if (!asks.answer(a)) return
        fireHeld()
    }

    /** A timer that came due while a dialog or a confirmation showed runs now that none does. */
    private fun fireHeld() {
        if (!runs || prompt != null) return
        val id = asks.takeHeld() ?: return
        run(event("timer").put("id", id))
    }

    // ---- Running ----

    private fun event(kind: String) = JSONObject().put("schema", "reader.js_event/1").put("kind", kind)

    private fun answersJson(answers: Map<Int, Any>): String? {
        if (answers.isEmpty()) return null
        val a = JSONObject()
        for ((id, v) in answers) a.put(id.toString(), v)
        return JSONObject().put("schema", "reader.js_answers/1").put("answers", a).toString()
    }

    /**
     * Runs [event] with the answers given so far, on the session's thread (in order with every edit and save), and shows
     * what it did: its change, its requests, its question in a dialog.
     */
    private fun run(event: JSONObject, answers: Map<Int, Any> = emptyMap(), done: ((Ran) -> Unit)? = null) {
        if (!runs) return done?.invoke(Ran.Off) ?: Unit
        val begin = !begun
        begun = true
        val checks = event.optString("kind") == "keystroke"
        model.onSession({ e -> fire(e, event, answers, checks, begin) }, drop = { it.edited?.close() }) { f ->
            when {
                f == null -> done?.invoke(Ran.Off)
                f.beginFailed -> {
                    Log.w(TAG, "document scripts didn't start: ${reader.ffi.Native.lastError()}")
                    failed = true
                    begun = false
                    done?.invoke(Ran.Off)
                }
                else -> ran(f, event, done)
            }
        }
    }

    private fun fire(e: Edit, event: JSONObject, start: Map<Int, Any>, checks: Boolean, begin: Boolean): Fired {
        if (begin && e.scriptsBegin(true) != 0) return Fired(null, null, null, emptyList(), start, poisoned = false, beginFailed = true)
        val answers = HashMap(start)
        val alerts = ArrayList<String>()
        val text = event.toString()
        while (true) {
            val (json, change) = e.fire(text, answersJson(answers))
            val o = json?.let { runCatching { JSONObject(it) }.getOrNull() }
            val poisoned = e.scriptState() and Edit.JS_POISONED != 0
            val pending = o?.optJSONArray("pending")
            if (o == null || poisoned || o.optBoolean("complete") || !checks || pending == null || pending.length() == 0 || alerts.size >= 16) {
                return Fired(o, change, change?.let { e.document() }, alerts, answers, poisoned, beginFailed = false)
            }
            // A value check's alerts are said under the field: answered here, the event run again.
            for (i in 0 until pending.length()) {
                val q = pending.getJSONObject(i)
                if (q.optString("kind") == "alert") {
                    alerts += q.optString("message")
                    answers[q.getInt("id")] = 0
                } else {
                    answers[q.getInt("id")] = 1
                }
            }
        }
    }

    private fun ran(f: Fired, event: JSONObject, done: ((Ran) -> Unit)?) {
        val o = f.outcome
        if (o == null) {
            Log.w(TAG, "document scripts: ${reader.ffi.Native.lastError()}")
            f.edited?.close()
            return done?.invoke(Ran.Off) ?: Unit
        }
        if (f.poisoned) {
            // Past its time or memory: this document's scripts end, its values as they are; Turn on makes a new VM.
            Log.w(TAG, "document scripts stopped")
            failed = true
            dismissed = false
            prompt = null
            asks.clear()
            cancelTimer()
            begun = false
            model.onSession({ e -> e.scriptsBegin(false) }) {}
            f.edited?.close()
            return done?.invoke(Ran.Off) ?: Unit
        }
        // What the core says went wrong running it (a key refused for a script that couldn't run, say): once an event.
        o.optJSONArray("diagnostics")?.takeIf { it.length() > 0 }?.let { Log.w(TAG, "document scripts: ${event.optString("kind")}: ${(0 until it.length()).joinToString("; ") { i -> it.optString(i) }}") }
        if (!o.optBoolean("complete")) {
            // Unfinished with nothing to ask: a script failed, and nothing changed.
            val q = o.optJSONArray("pending")?.optJSONObject(0)
            if (q == null || !mayAsk()) return done?.invoke(Ran.Off) ?: Unit
            show(question(q), event, f.answers, done)
            return
        }
        f.change?.let { model.showScripted(it, f.edited) }
        val accepted = if (o.has("accepted")) o.optBoolean("accepted") else true
        val kind = event.optString("kind")
        val name = event.optString("name")
        if (kind == "keystroke" && event.optBoolean("commit")) {
            if (!accepted) {
                fieldError = FieldError(name, f.alerts.firstOrNull()?.let { cut(it, MAX_WORDS) } ?: app.getString(R.string.field_invalid))
            } else {
                fieldError = null
                // A check that accepted and still said something: shown, nothing to replay.
                f.alerts.firstOrNull()?.let { m -> if (mayAsk()) show(Question(0, "alert", 0, null, m, "", false), null, emptyMap(), null) }
            }
        } else if (kind == "keystroke" && !accepted) {
            // A keystroke refused without a word goes back quietly.
            f.alerts.firstOrNull()?.let { fieldError = FieldError(name, cut(it, MAX_WORDS)) }
        }
        act(o.optJSONArray("effects"), o.optBoolean("user_initiated"))
        val t = o.optJSONArray("timers")?.optJSONObject(0)
        if (t != null) arm(t.getInt("id"), t.getLong("at")) else cancelTimer()
        done?.invoke(Ran.Done(accepted, if (o.has("text")) o.optString("text") else null))
    }

    private fun question(q: JSONObject) = Question(
        q.getInt("id"), q.optString("kind"), q.optInt("buttons", 0), q.optString("title").takeIf { !q.isNull("title") },
        q.optString(if (q.optString("kind") == "response") "question" else "message"), q.optString("default"), q.optBoolean("password"),
    )

    private fun show(q: Question, event: JSONObject?, answers: Map<Int, Any>, done: ((Ran) -> Unit)?) {
        val file = model.title()
        val header = if (q.kind == "response") app.getString(R.string.script_response_title, file) else app.getString(R.string.script_alert_title, file)
        val subtitle = q.title?.takeIf { it.isNotBlank() }?.let { cut(it, MAX_TITLE) }
        answer = if (q.kind == "response") cut(q.default, MAX_WORDS) else ""
        prompt = Prompt(event, answers, q, header, subtitle, cut(q.message, MAX_WORDS), done)
    }

    /**
     * A dialog the scripts open (a question, a link or a reset to confirm, a print): true when it may show. One more than
     * [BURST] within [BURST_MS], none read for long, pauses the document's scripts instead, with a pill to resume them.
     */
    private fun mayAsk(): Boolean {
        val now = SystemClock.elapsedRealtime()
        shown.removeAll { now - it >= BURST_MS }
        shown += now
        if (shown.size <= BURST) return true
        Log.w(TAG, "a document's scripts opened ${shown.size} dialogs in ${BURST_MS / 1000} s: paused")
        paused = true
        stopped = true
        val p = prompt
        prompt = null
        asks.clear()
        shown.clear()
        cancelTimer()
        p?.done?.invoke(Ran.Off)
        return false
    }

    /**
     * The requests a script made, as the reader's own. Nothing a document asks for happens silently: a link and a reset
     * are asked first, a print opens the print dialog, and what's refused is said.
     */
    /**
     * A submit a person clicked (a script's submitForm, a non-script SubmitForm link or button): refused quietly if the
     * destination may never be sent to, else serialized off the main thread and confirmed with the whole destination
     * and every field. A script no click asked for is refused the same quiet way.
     */
    fun requestSubmit(target: SubmitTarget, userInitiated: Boolean) {
        val (fields, flags) = target.fields to target.flags
        model.onSession({ e -> e.submitPrepare(target.url, fields, flags, userInitiated) }) { json ->
            if (json == null) said = Said.SubmitScheme else handlePrepared(json, flags)
        }
    }

    private fun handlePrepared(json: JSONObject, flags: Int) {
        if (json.optString("decision") == "refused") {
            val host = json.optString("host")
            said = when (json.optString("reason")) {
                "http" -> Said.SubmitHttp(host)
                "private" -> Said.SubmitPrivate(host)
                "auto" -> Said.SubmitAuto(host)
                else -> Said.SubmitScheme
            }
            return
        }
        val array = json.optJSONArray("fields")
        val fields = List(array?.length() ?: 0) { i ->
            val f = array!!.optJSONObject(i)
            SubmitConfirmation.Field(f.optString("name"), f.optString("value"))
        }
        val prepared = SubmitConfirmation(
            url = json.optString("url"),
            displayUrl = json.optString("display_url"),
            host = json.optString("host"),
            format = json.optString("format"),
            wholeDocument = json.optBoolean("whole_document"),
            fields = fields,
            flags = flags,
        )
        if (mayAsk()) asks.add(Ask.Submit(prepared))
    }

    /** Send form: serialized already; the network runs on the session's thread and the outcome replaces the sending pill. */
    fun send(a: Ask) {
        if (!asks.answer(a)) return
        val prepared = (a as? Ask.Submit)?.prepared ?: return
        said = Said.SubmitSending(prepared.host)
        val fields = prepared.fields.map { it.name }
        model.onSession({ e -> e.submitSend(prepared.url, fields, prepared.flags) }) { json ->
            val host = json?.optString("host")?.takeIf { it.isNotEmpty() } ?: prepared.host
            val status = json?.optInt("status") ?: 0
            said = when (json?.optString("outcome")) {
                "sent" -> Said.SubmitSent(host, status)
                "http_error" -> Said.SubmitFailed(host, status)
                "unencrypted" -> Said.SubmitHttp(host)
                "private" -> Said.SubmitPrivateFailed(host)
                else -> Said.SubmitNetwork(host)
            }
        }
        fireHeld()
    }

    private fun act(effects: JSONArray?, userInitiated: Boolean) {
        effects ?: return
        for (i in 0 until effects.length()) {
            // Stopped since (a dialog's Stop scripts, a pause): the rest is dropped.
            if (!runs) return
            val e = effects.optJSONObject(i) ?: continue
            when (e.optString("kind")) {
                "goto" -> onGoTo?.invoke(e.optInt("page"), if (e.isNull("top") || !e.has("top")) null else e.optDouble("top").toFloat())
                "open_uri" -> {
                    val uri = e.optString("uri")
                    if (linkAllowed(uri)) {
                        // The dialog must show the host the way the resolver sees it (punycode), never the native-script form a homograph uses.
                        if (mayAsk()) asks.add(Ask.Link(uri, dialogHost(e, uri), leakedFields(e)))
                    } else {
                        said = Said.Link
                    }
                }
                "beep" -> Feedback.beep(app)
                "print" -> if (mayAsk()) onPrint?.invoke()
                "reset_form" -> if (mayAsk()) {
                    val fields = e.optJSONArray("fields")
                    asks.add(Ask.Reset(List(fields?.length() ?: 0) { fields!!.optString(it) }, e.optBoolean("exclude")))
                }
                "submit_form" -> {
                    val fields = e.optJSONArray("fields")
                    requestSubmit(
                        SubmitTarget(
                            url = e.optString("url"),
                            fields = List(fields?.length() ?: 0) { fields!!.optString(it) },
                            flags = e.optInt("flags"),
                            host = dialogHost(e, e.optString("url")),
                            refusal = e.optString("refused").takeIf { it.isNotEmpty() && it != "null" },
                        ),
                        userInitiated,
                    )
                }
                "launch" -> said = Said.Launch
                "focus" -> onFocusField?.invoke(e.optString("field"))
                "log" -> Log.d(TAG, "document script: ${e.optString("message")}")
                // A layer change the scripts asked for (a button on the page runs setOCGState): applied as a
                // link's is, its layers named as the script names them (the core resolves them).
                "set_ocg_state" -> model.applySetOcgState(
                    JSONObject().put("changes", e.optJSONArray("changes") ?: JSONArray()).put("preserve_rb", e.optBoolean("preserve", true)).toString(),
                )
                // A field's error is said under it (above).
                else -> {}
            }
        }
    }

    /**
     * The next timer the scripts armed: fired when it's due (epoch ms), while their document is open. One that comes
     * due while a dialog or a confirmation shows waits (its effects would show unseen behind it, or replace what's
     * asked): it runs once they close.
     */
    private fun arm(id: Int, at: Long) {
        cancelTimer()
        val r = Runnable {
            timer = null
            if (!runs) return@Runnable
            if (prompt != null || asks.hold(id)) return@Runnable
            run(event("timer").put("id", id))
        }
        timer = r
        main.postDelayed(r, (at - System.currentTimeMillis()).coerceAtLeast(0))
    }

    private fun cancelTimer() {
        timer?.let(main::removeCallbacks)
        timer = null
        asks.dropHeld()
    }

    companion object {
        private const val TAG = "Scripts"
        /** Dialogs a document's scripts may open within [BURST_MS]; one more pauses them. One open [DWELL_MS] was read: the count starts again. */
        private const val BURST = 3
        private const val BURST_MS = 5000L
        private const val DWELL_MS = 2000L
        /** The most of a script's message or title a dialog shows (a hostile one can be megabytes). */
        private const val MAX_WORDS = 2000
        private const val MAX_TITLE = 120
        /** The most of a link's host a dialog's title shows, its `…` included (a hostile name can be megabytes). */
        private const val MAX_HOST = 120

        private fun cut(s: String, n: Int) = if (s.codePointCount(0, s.length) > n) s.substring(0, s.offsetByCodePoints(0, n)) + "…" else s

        /**
         * The host a link's consent dialog names: the core's `display_host` (punycode, port kept), or the same
         * computed here for a core older than the field. Never the native-script form a homograph uses.
         */
        /** The form's fields whose text the link's query or fragment carries (the core's `leaked_fields`), as names to show. */
        fun leakedFields(e: JSONObject): List<String> {
            val a = e.optJSONArray("leaked_fields") ?: return emptyList()
            return List(a.length()) { a.optString(it) }.filter { it.isNotEmpty() }
        }

        fun dialogHost(e: JSONObject, uri: String): String {
            val given = e.optString("display_host")
            return if (given.isEmpty() || given == "null") host(uri) else given
        }

        /** A link's host, or a mail link's address (the desktop's host_of), as a resolver reads it: an international name in its ASCII (xn--) form, never the look-alike's native script. */
        fun host(link: String): String {
            val web = link.contains("://")
            var rest = if (web) link.substringAfter("://") else link
            if (rest.startsWith("mailto:", ignoreCase = true)) rest = rest.substring(7)
            // A raw '\' ends the authority for a browser too (it reads it as '/').
            val authority = rest.takeWhile { it != '/' && it != '?' && it != '#' && it != '\\' }
            // A web link's user name (…@) isn't its host; a mail address names a host after its '@'.
            val named = if (web) authority.substringAfterLast('@') else authority
            val at = named.lastIndexOf('@')
            val h = if (at >= 0) named.substring(0, at + 1) + asciiHost(named.substring(at + 1)) else asciiHost(named)
            // `cut` adds the ellipsis after the characters it keeps: 119 + `…` makes the 120.
            return cut(h, MAX_HOST - 1)
        }

        /** `host[:port]` with its DNS labels in ASCII; an IPv6 literal has no labels to convert. */
        private fun asciiHost(input: String): String {
            if (input.isEmpty()) return ""
            if (input.startsWith("[")) return input.lowercase()
            var host = input
            var port = ""
            val colon = host.lastIndexOf(':')
            if (colon >= 0 && !host.substring(0, colon).contains(':')) {
                val digits = host.substring(colon + 1)
                if (digits.isNotEmpty() && digits.all { it in '0'..'9' }) {
                    port = ":$digits"
                    host = host.substring(0, colon)
                }
            }
            if (host.contains(':')) return if (port.isEmpty()) host.lowercase() else ""
            val labels = host.split('.').map { label ->
                if (label.all { it.code < 128 }) label.lowercase()
                else runCatching { IDN.toASCII(label.lowercase()) }.getOrNull() ?: return ""
            }
            return labels.joinToString(".") + port
        }
    }
}

/**
 * The confirmations a document's scripts asked for: the one showing, and the ones behind it in the order they were
 * asked. A script can ask twice in one event (two links, a link and a reset), and the second must wait for the first
 * rather than replace it unseen.
 *
 * A timer that comes due while one shows waits here too, so its effects never run behind a dialog (unseen) or replace
 * what's being asked. The head is Compose state, so the reader shows it at once; the rest is plain, so the order, the
 * identity every answer is checked against, and the held timer are tested on the JVM (AskQueueTest).
 */
internal class AskQueue {
    var ask by mutableStateOf<DocumentScripts.Ask?>(null)
        private set

    private val queued = ArrayDeque<DocumentScripts.Ask>()

    /** A timer that came due while a confirmation showed: it runs once the last one goes. */
    private var held: Int? = null

    /** A request asked first: it shows now, or waits behind the ones asked before it (it never replaces one). */
    fun add(a: DocumentScripts.Ask) {
        if (ask == null) ask = a else queued.addLast(a)
    }

    /** [a] was answered or cancelled: false when it isn't the one showing (a stale tap on a replaced request does nothing). */
    fun answer(a: DocumentScripts.Ask): Boolean {
        if (ask !== a) return false
        ask = queued.removeFirstOrNull()
        return true
    }

    /** Not even the one showing: the scripts stopped, paused or failed. */
    fun clear() {
        ask = null
        queued.clear()
        held = null
    }

    /** Holds a timer that came due while a confirmation showed: false when none shows, so it may fire at once. */
    fun hold(id: Int): Boolean {
        if (ask == null) return false
        held = id
        return true
    }

    /** The timer held while a confirmation showed, once none does. */
    fun takeHeld(): Int? {
        if (ask != null) return null
        val id = held ?: return null
        held = null
        return id
    }

    /** The timer goes with the armed one (the scripts' event says none is left, or they stopped). */
    fun dropHeld() {
        held = null
    }
}
