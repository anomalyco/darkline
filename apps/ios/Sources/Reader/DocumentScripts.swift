import AudioToolbox
import Foundation
import ReaderFFI
import UIKit

/// Document scripts (a PDF's JavaScript) in the reader: the thin adapter between the core's wire
/// (`DocumentEdit.fire`: one event in, its outcome out, nothing called back) and what the reader
/// shows, as the desktop's apps/desktop/src/js.rs. The core runs the scripts and applies their
/// change as one step to undo; this turns their requests into the reader's own: a dialog, a page,
/// a focused field, the print panel, a link or a reset asked about first. Nothing here reads a
/// script.
///
/// Scripts run by default (Settings ▸ General ▸ Run document scripts): the engine is confined, so a
/// scripted form just works and shows nothing extra. A document without scripts costs nothing:
/// `present` comes from the catalog's probe once the first page is in and from the fields' flags as
/// pages' fields are read, every call checks it first, and the core makes its VM with the first
/// event. Off, or stopped for the document, a neutral notice under the top bar offers Turn on.
///
/// A script's question pauses its event: the dialog shows it, and the answer fires the same event
/// again with every answer so far until it completes, the document touched once. A value check's
/// alerts (typing, committing) are said under the field instead (DESIGN.md: errors). Undo and redo
/// run nothing: their step holds what the scripts made.
@MainActor
@Observable
final class DocumentScripts {
    /// Settings' switch (the desktop and Android keep the same key): on unless switched off.
    static let key = "scripts"
    /// Settings ▸ Sounds ▸ Script beeps: only while sounds are on, then on until switched off.
    static let beepKey = "sound-beep"

    static var enabled: Bool { UserDefaults.standard.object(forKey: key) == nil || UserDefaults.standard.bool(forKey: key) }

    /// Dialogs a document's scripts may open within `burstWindow` seconds; one more pauses them, so a
    /// script asking in a loop can never hold the reader. A dialog open `dwell` seconds was read,
    /// not tapped through: the count starts again.
    private static let burst = 3
    private static let burstWindow: TimeInterval = 5
    private static let dwell: TimeInterval = 2
    /// The most of a script's message or title a dialog shows (a hostile one can be megabytes).
    private static let maxWords = 2000
    private static let maxTitle = 120
    /// The most of a link's host a dialog's title shows, its `…` included (a hostile name can be megabytes).
    private static let maxHost = 120

    /// What running an event did.
    enum Ran {
        /// The scripts don't run here (off, stopped, none, failed).
        case off
        /// It ran to its end: whether a value check accepted, and the text it left.
        case done(accepted: Bool, text: String?)
    }

    /// A question a script waits on, and how to go on once it's answered.
    struct Prompt: Identifiable {
        let id = UUID()
        /// The event to replay with the answer (none: an accepted value check's words, only shown).
        let event: ScriptEvent?
        let answers: [UInt32: ScriptAnswer]
        let question: ScriptOutcome.Prompt
        /// The dialog's title and accessible name, naming the document (never the script's title).
        let header: String
        /// The script's own title, if it gave one: shown muted in the body, never as the header.
        let subtitle: String?
        let message: String
        let since = Date()
        let done: (@MainActor (Ran) -> Void)?
        var response: Bool { question.kind == "response" }
    }

    /// A form submit a person clicked, serialized and ready to confirm.
    struct SubmitConfirmation: Sendable, Equatable {
        struct Field: Sendable, Equatable {
            let name: String
            let value: String
        }

        let url: String
        let displayURL: String
        let host: String
        /// "html", "fdf", "xfdf" or "pdf".
        let format: String
        let wholeDocument: Bool
        let fields: [Field]
        /// The action's Table 237 flags: send re-prepares with the same set.
        let flags: UInt32
        /// The action's own URL and field names, as prepared: send prepares the same request from
        /// them. Never the names shown: with the Include flag clear the action's names are the
        /// fields left out, so the names shown would send every other field instead.
        let requestURL: String
        let filter: [String]
    }

    /// A link to open or a reset to make, asked first. `id` names the request the alert showed: an
    /// answer that arrives after another request replaced it is ignored.
    struct Ask: Identifiable {
        enum Kind {
            /// `host` is the punycode name the dialog shows (the core's `display_host`), never the
            /// link's native-script form. `leakedFields` are the form's fields whose text the address
            /// carries in its query or fragment, which opening it would share with `host`.
            case link(uri: String, host: String, leakedFields: [String])
            case reset(fields: [String], exclude: Bool)
            case submit(SubmitConfirmation)
        }

        let id = UUID()
        let kind: Kind
    }

    /// A request that was refused, said in a pill until it's closed.
    enum Said: Equatable {
        case link
        /// A submit no click asked for, with the host to name.
        case submitAuto(String)
        /// A plain http submit, with the host to name.
        case submitHttp(String)
        /// A submit to a local or private address, with the host to name.
        case submitPrivate(String)
        /// A submit to anything but http(s), or a malformed address.
        case submitScheme
        /// A submit in flight, with the host to name.
        case submitSending(String)
        /// The server accepted the form.
        case submitSent(String, UInt16)
        /// The server answered with an error status.
        case submitFailed(String, UInt16)
        /// No connection was made.
        case submitNetwork(String)
        /// The destination resolves to a local or private address.
        case submitPrivateFailed(String)
        case launch
    }

    /// A value a field's scripts refused: the field's name and what's said under it.
    struct FieldError: Equatable {
        let field: String
        let words: String
    }

    private struct Fired: Sendable {
        let outcome: ScriptOutcome
        let change: DocumentEdit.Change?
        /// A value check's alerts, answered there and said under the field.
        let alerts: [String]
        let answers: [UInt32: ScriptAnswer]
        let poisoned: Bool
    }

    private struct BeginFailed: Error {}

    @ObservationIgnored private weak var session: ReaderSession?
    /// The document has scripts.
    private(set) var present = false
    /// Turned on for this document (the notice's Turn on while Settings has them off).
    private var on = false
    /// Stopped for this document: a dialog's Stop scripts, or too many dialogs.
    private var stopped = false
    /// Too many dialogs: the pill with Resume shows.
    private(set) var paused = false
    /// A script ran past its time or memory, and the document's scripts ended.
    private(set) var failed = false
    /// The notice was closed.
    var dismissed = false
    /// The core's session was given its scripts.
    @ObservationIgnored private var begun = false
    /// The document's open scripts ran.
    @ObservationIgnored private var opened = false
    /// The page the scripts last saw open.
    @ObservationIgnored private var page: Int?
    private(set) var prompt: Prompt?
    /// The request the confirmation shows, and the ones behind it in the order the scripts asked: a
    /// script can ask twice in one event, and neither may replace the other unseen.
    private(set) var ask: Ask?
    @ObservationIgnored private var askQueue: [Ask] = []
    /// A timer that came due while a dialog or a confirmation showed: it fires when they close.
    @ObservationIgnored private var heldTimer: ScriptOutcome.Timer?
    var said: Said?
    private(set) var fieldError: FieldError?
    /// What's typed in answer to `app.response`.
    var typed = ""
    /// When the last few seconds' dialogs showed (`burst`).
    @ObservationIgnored private var shown: [Date] = []
    @ObservationIgnored private var timer: DispatchWorkItem?
    @ObservationIgnored private var lastBeep: CFTimeInterval = -.infinity

    init(session: ReaderSession) {
        self.session = session
    }

    /// The document's scripts run now.
    var runs: Bool { present && !stopped && !failed && (on || Self.enabled) && session?.editing != nil }

    /// The notice under the top bar: a document with scripts whose scripts don't run (nil while they
    /// do, once closed, or while the paused pill says it).
    var notice: String? {
        guard present, !dismissed, !paused, session?.editing != nil, !runs else { return nil }
        return failed ? Strings.scriptsFailedNotice : stopped ? Strings.scriptsStoppedNotice : Strings.scriptsOffNotice
    }

    /// The pill's words: paused (with Resume), or a request refused.
    var pill: String? {
        if paused { return Strings.scriptsPaused }
        switch said {
        case .link: return Strings.scriptLinkRefused
        case let .submitAuto(host): return Strings.actionSubmitAutoRefused(host)
        case let .submitHttp(host): return Strings.actionSubmitHttpRefused(host)
        case let .submitPrivate(host): return Strings.actionSubmitPrivateRefused(host)
        case .submitScheme: return Strings.actionSubmitSchemeRefused
        case let .submitSending(host): return Strings.submitSending(host)
        case let .submitSent(host, status): return Strings.submitSent(host, Int(status))
        case let .submitFailed(host, status): return Strings.submitHttpError(host, Int(status))
        case let .submitNetwork(host): return Strings.submitNetworkError(host)
        case let .submitPrivateFailed(host): return Strings.submitPrivateError(host)
        case .launch: return Strings.scriptLaunchRefused
        case nil: return nil
        }
    }

    /// A send that failed says its words in the danger colour; a refusal and a receipt stay neutral.
    var pillFailed: Bool {
        switch said {
        case .submitFailed, .submitNetwork, .submitPrivateFailed: true
        default: false
        }
    }

    // MARK: The document's lifecycle

    /// The first page is in: whether the catalog carries scripts (a few dictionary lookups), and its
    /// open scripts if so.
    func firstPageIn(_ document: PdfDocument) {
        if let d = document as? FfiDocument, d.scriptHints & ScriptProbe.catalog != 0 { present = true }
        openIfNeeded()
    }

    /// A page's fields were read: a field with an action or a script of its own means scripts.
    func read(_ fields: [DocumentEdit.Field]) {
        guard !present, fields.contains(where: \.scripted) else { return }
        present = true
        openIfNeeded()
    }

    /// The page in view changed: the one left closes, the one shown opens.
    func pageChanged(_ now: Int) {
        guard runs else { return }
        guard opened else { return openIfNeeded() }
        guard let was = page, was != now, prompt == nil else { return }
        page = now
        run(.pageClose(was)) { [weak self] r in
            if case .done = r { self?.run(.pageOpen(now)) }
        }
    }

    private func openIfNeeded() {
        guard runs, !opened, let session, session.firstPageIn, prompt == nil else { return }
        opened = true
        // `open` runs page 0's `/AA /O`; record page 0 so opening directly on a later page
        // still fires that page's `page_open` once `open` finishes.
        page = 0
        let start = session.currentPage
        run(.open) { [weak self] r in
            if case .done = r, start != 0 {
                self?.pageChanged(start)
            }
        }
    }

    /// Before a save (`WS`): its change goes into the save, on the edits' queue ahead of it.
    func willSave() { if runs { run(.willSave) } }

    /// After a save (`DS`).
    func didSave() { if runs { run(.didSave) } }

    /// Before a print (`WP`): `then` prints once its change is in (or the scripts don't run).
    func willPrint(then: @escaping @MainActor () -> Void) {
        guard runs else { return then() }
        run(.willPrint) { _ in then() }
    }

    /// The print panel closed (`DP`).
    func didPrint() { if runs { run(.didPrint) } }

    /// Closing (`WC`): the scripts run a last time, ahead of the save on leaving, then the VM goes.
    func closing() {
        cancelTimer()
        clearAsks()
        guard begun, let editing = session?.editing else { return }
        begun = false
        editing.run({ $0.endScripts() }) { _ in }
    }

    // MARK: Fields

    /// A field took the keyboard (`Fo`) or let go of it (`Bl`).
    func focused(_ f: DocumentEdit.Field) { if runs, f.scripted { run(.focus(f.name)) } }
    func blurred(_ f: DocumentEdit.Field) { if runs, f.scripted { run(.blur(f.name)) } }

    /// Typing in `f` turned `before` into `now`, through its keystroke script if it has one: `put`
    /// hears the text it leaves when that isn't what was typed (a keystroke refused goes back).
    func keystroke(_ f: DocumentEdit.Field, before: String, now: String, put: @escaping @MainActor (String) -> Void) {
        guard runs, f.keystrokeScript else { return }
        let (a, b) = (Array(before), Array(now))
        let pre = zip(a, b).prefix { $0 == $1 }.count
        let suf = zip(a[pre...].reversed(), b[pre...].reversed()).prefix { $0 == $1 }.count
        let change = String(b[pre..<(b.count - suf)])
        run(.keystroke(field: f.name, text: before, change: change, start: pre, end: a.count - suf)) { r in
            guard case let .done(accepted, text) = r else { return }
            let shown = accepted ? text ?? now : before
            if shown != now { put(shown) }
        }
    }

    /// Commits `text` to text field `f` (`key`: 0 none, 1 a tap away, 2 Return, 3 the next field)
    /// through its scripts: `done` hears whether it was taken (refused, the error's under the field),
    /// or nil when the scripts don't run here (the caller writes it itself).
    func commit(_ f: DocumentEdit.Field, text: String, key: Int, done: @escaping @MainActor (Bool?) -> Void) {
        guard runs else { return done(nil) }
        run(.commit(field: f.name, text: text, key: key)) { r in
            switch r {
            case .off: done(nil)
            case let .done(accepted, _): done(accepted)
            }
        }
    }

    /// A check box flipped through the scripts; false when they don't run here (the caller does it).
    func toggle(_ f: DocumentEdit.Field) -> Bool {
        guard runs else { return false }
        run(.toggle(f.name))
        return true
    }

    /// A choice's options picked through the scripts; false when they don't run here.
    func choose(_ f: DocumentEdit.Field, _ indices: [Int]) -> Bool {
        guard runs else { return false }
        run(.choose(f.name, indices))
        return true
    }

    /// The calculations again, after a change made without the scripts (a radio button chosen).
    func calculate() { if runs { run(.calculate) } }

    /// A push button tapped: its down, its action, its up.
    func click(_ f: DocumentEdit.Field) { if runs { run(.click(f.name)) } }

    /// The error under field `name`, if its scripts refused what was typed.
    func error(for name: String) -> String? { fieldError.flatMap { $0.field == name ? $0.words : nil } }

    /// The field's text changed, or it was put back, or undo moved the document: its error goes.
    func clearError() {
        guard fieldError != nil else { return }
        fieldError = nil
        session?.surface?.fieldErrorChanged()
    }

    // MARK: Turning them on and off

    /// The notice's Turn on and the pill's Resume: this document's scripts run (its open scripts
    /// too, if they haven't), whatever stopped them.
    func turnOn() {
        if failed { opened = false }
        on = true
        stopped = false
        paused = false
        failed = false
        dismissed = false
        shown = []
        openIfNeeded()
    }

    /// A dialog's Stop scripts: the document's scripts stop until they're turned on again; the
    /// question goes unanswered.
    func stop() {
        let p = prompt
        stopped = true
        prompt = nil
        clearAsks()
        dismissed = false
        cancelTimer()
        p?.done?(.off)
    }

    /// The paused pill's Close: they stay paused; the notice offers Turn on.
    func closePill() {
        if paused { paused = false } else { said = nil }
    }

    /// The dialog's answer: a button (0 the one that goes on) or the words typed; the event replays
    /// with it.
    func answer(_ a: ScriptAnswer) {
        guard let p = prompt else { return }
        prompt = nil
        typed = ""
        if Date().timeIntervalSince(p.since) >= Self.dwell { shown = [] }
        guard let event = p.event else {
            p.done?(.done(accepted: true, text: nil))
            // Nothing replays to arm the timers again: one that came due behind the dialog runs now.
            return fireHeldTimer()
        }
        var answers = p.answers
        answers[p.question.id] = a
        run(event, answers: answers, done: p.done)
    }

    /// The confirmation's verb: the link opened, or the fields cleared (one step to undo). `target` is
    /// the request the alert showed: one answered after another request replaced it does nothing, so
    /// a stale tap never opens a link the person isn't looking at.
    func confirm(_ target: Ask) {
        guard ask?.id == target.id else { return }
        advanceAsk()
        switch target.kind {
        case let .link(uri, _, _): if LinkPolicy.allowed(uri), let url = URL(string: uri) { UIApplication.shared.open(url) }
        case let .reset(fields, exclude): run(.reset(fields: fields, exclude: exclude))
        case .submit: break
        }
    }

    /// The alert's Cancel: the request showing goes, and the next shows after it.
    func cancelAsk(_ target: Ask) {
        guard ask?.id == target.id else { return }
        advanceAsk()
    }

    /// A request asked first shows now, or waits behind the one showing or about to: it never
    /// replaces one.
    private func enqueueAsk(_ a: Ask) {
        if ask == nil, askQueue.isEmpty { ask = a } else { askQueue.append(a) }
    }

    /// The showing request is answered or cancelled: it goes, and the one behind it shows once this
    /// alert has gone (SwiftUI dismisses it after the button's action, and one alert shows at a time).
    private func advanceAsk() {
        ask = nil
        Task { @MainActor in
            if self.ask == nil, !self.askQueue.isEmpty { self.ask = self.askQueue.removeFirst() }
            self.fireHeldTimer()
        }
    }

    /// The scripts stopped, paused or failed: nothing they asked for shows.
    private func clearAsks() {
        ask = nil
        askQueue.removeAll()
    }

    // MARK: Running

    /// Runs `event` with the answers given so far, on the edits' queue (in order with every edit and
    /// save), and shows what it did: its change, its requests, its question in a dialog.
    private func run(_ event: ScriptEvent, answers: [UInt32: ScriptAnswer] = [:], done: (@MainActor (Ran) -> Void)? = nil) {
        guard runs, let session, let editing = session.editing else { done?(.off); return }
        let begin = !begun
        begun = true
        editing.run({ e -> Fired in
            if begin {
                do { try e.beginScripts(true) } catch { throw BeginFailed() }
            }
            var answers = answers, alerts: [String] = []
            while true {
                let (o, c) = try e.fire(event, answers: answers)
                let poisoned = e.scriptState & UInt32(READER_JS_POISONED) != 0
                if poisoned || o.complete || !event.checks || o.pending.isEmpty || alerts.count >= 16 {
                    return Fired(outcome: o, change: c, alerts: alerts, answers: answers, poisoned: poisoned)
                }
                // A value check's alerts are said under the field: answered here, the event run again.
                for p in o.pending {
                    if p.kind == "alert" {
                        alerts.append(p.message ?? "")
                        answers[p.id] = .button(0)
                    } else {
                        answers[p.id] = .button(1)
                    }
                }
            }
        }) { [weak self] r in
            guard let self else { return }
            switch r {
            case let .success(f):
                self.ran(f, event, done)
            case let .failure(e):
                DebugLog.write("document scripts: \(e)")
                if e is BeginFailed {
                    self.failed = true
                    self.begun = false
                }
                done?(.off)
            }
        }
    }

    private func ran(_ f: Fired, _ event: ScriptEvent, _ done: (@MainActor (Ran) -> Void)?) {
        let o = f.outcome
        if f.poisoned {
            // Past its time or memory: this document's scripts end, its values as they are; Turn on
            // makes a new VM.
            DebugLog.write("document scripts stopped: \(o.diagnostics.last ?? "")")
            failed = true
            dismissed = false
            prompt = nil
            clearAsks()
            cancelTimer()
            begun = false
            session?.editing?.run({ try? $0.beginScripts(false) }) { _ in }
            done?(.off)
            return
        }
        // What the core says went wrong running it (a key refused for a script that couldn't run, say): once an
        // event, its kind alone (a keystroke's case carries the field's text).
        if !o.diagnostics.isEmpty { DebugLog.write("document scripts: \(String(describing: event).prefix { $0 != "(" }): \(o.diagnostics.joined(separator: "; "))") }
        if !o.complete {
            // Unfinished with nothing to ask: a script failed, and nothing changed.
            guard let q = o.pending.first, mayAsk() else { done?(.off); return }
            show(q, event: event, answers: f.answers, done: done)
            return
        }
        if let c = f.change { session?.showScripted(c) }
        let accepted = o.accepted ?? true
        switch event {
        case let .commit(field, _, _):
            if !accepted {
                fieldError = FieldError(field: field, words: f.alerts.first.map { Self.cut($0, Self.maxWords) } ?? Strings.fieldInvalid)
                session?.surface?.fieldErrorChanged()
            } else {
                clearError()
                // A check that accepted and still said something: shown, nothing to replay.
                if let m = f.alerts.first, mayAsk() {
                    show(ScriptOutcome.Prompt(id: 0, kind: "alert", buttons: 0, title: nil, message: m, question: nil, default: nil, password: nil), event: nil, answers: [:], done: nil)
                }
            }
        case let .keystroke(field, _, _, _, _):
            // A keystroke refused without a word goes back quietly.
            if !accepted, let m = f.alerts.first {
                fieldError = FieldError(field: field, words: Self.cut(m, Self.maxWords))
                session?.surface?.fieldErrorChanged()
            }
        default:
            break
        }
        act(o.effects, userInitiated: o.userInitiated)
        if let t = o.timers?.first { arm(t) } else { cancelTimer() }
        done?(.done(accepted: accepted, text: o.text))
    }

    private func show(_ q: ScriptOutcome.Prompt, event: ScriptEvent?, answers: [UInt32: ScriptAnswer], done: (@MainActor (Ran) -> Void)?) {
        let words = q.kind == "response" ? q.question ?? "" : q.message ?? ""
        let file = session?.title ?? ""
        let header = q.kind == "response" ? Strings.scriptResponseTitle(file) : Strings.scriptAlertTitle(file)
        let subtitle = q.title.flatMap { $0.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : Self.cut($0, Self.maxTitle) }
        typed = q.kind == "response" ? Self.cut(q.default ?? "", Self.maxWords) : ""
        prompt = Prompt(event: event, answers: answers, question: q, header: header, subtitle: subtitle, message: Self.cut(words, Self.maxWords), done: done)
    }

    /// A dialog the scripts open (a question, a link or a reset to confirm, a print): true when it
    /// may show. One more than `burst` within `burstWindow`, none read for long, pauses the
    /// document's scripts instead, with a pill to resume them.
    private func mayAsk() -> Bool {
        let now = Date()
        shown = shown.filter { now.timeIntervalSince($0) < Self.burstWindow } + [now]
        guard shown.count > Self.burst else { return true }
        DebugLog.write("a document's scripts opened \(shown.count) dialogs in \(Int(Self.burstWindow)) s: paused")
        paused = true
        stopped = true
        let p = prompt
        prompt = nil
        clearAsks()
        shown = []
        cancelTimer()
        p?.done?(.off)
        return false
    }

    /// The requests a script made, as the reader's own. Nothing a document asks for happens
    /// silently: a link and a reset are asked first, a print opens the print panel, and what's
    /// refused is said.
    /// A submit a person clicked (a script's submitForm, a non-script SubmitForm link or
    /// button): refused quietly if the destination may never be sent to, else serialized off the
    /// main thread and confirmed with the whole destination and every field. A script no click
    /// asked for is refused the same quiet way.
    func requestSubmit(_ action: SubmitAction, userInitiated: Bool) {
        guard let editing = session?.editing else { return }
        let (url, fields, flags) = (action.url, action.fields, action.flags)
        editing.run { e in try e.submitPrepare(url: url, fields: fields, flags: flags, userInitiated: userInitiated) } done: { [weak self] result in
            switch result {
            case let .success(data): self?.handlePrepared(data, url: url, filter: fields, flags: flags)
            case .failure: self?.said = .submitScheme
            }
        }
    }

    /// A prepared submit to confirm, from the core's JSON (nil: refused, or not a submit's).
    nonisolated private static func confirmation(_ data: Data, url: String, filter: [String], flags: UInt32) -> SubmitConfirmation? {
        guard let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any], json["decision"] as? String == "confirm" else { return nil }
        let raw = json["fields"] as? [[String: Any]] ?? []
        return SubmitConfirmation(
            url: json["url"] as? String ?? "",
            displayURL: json["display_url"] as? String ?? "",
            host: json["host"] as? String ?? "",
            format: json["format"] as? String ?? "html",
            wholeDocument: json["whole_document"] as? Bool ?? false,
            fields: raw.map { SubmitConfirmation.Field(name: $0["name"] as? String ?? "", value: $0["value"] as? String ?? "") },
            flags: flags,
            requestURL: url,
            filter: filter
        )
    }

    private func handlePrepared(_ data: Data, url: String, filter: [String], flags: UInt32) {
        guard let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let decision = json["decision"] as? String else {
            said = .submitScheme
            return
        }
        if decision == "refused" {
            let host = json["host"] as? String ?? ""
            switch json["reason"] as? String {
            case "http": said = .submitHttp(host)
            case "private": said = .submitPrivate(host)
            case "auto": said = .submitAuto(host)
            default: said = .submitScheme
            }
            return
        }
        guard let confirmation = Self.confirmation(data, url: url, filter: filter, flags: flags) else {
            said = .submitScheme
            return
        }
        if mayAsk() { enqueueAsk(Ask(kind: .submit(confirmation))) }
    }

    /// What Send form found: the request sent (the outcome's JSON), or no longer the one confirmed
    /// (the form changed meanwhile: the new one's, asked again).
    private enum Sending: Sendable {
        case sent(Data)
        case changed(Data)
    }

    /// Send form: the request is serialized already; the network runs off the main thread and the
    /// outcome replaces the sending pill. The response body is never read.
    func send(_ target: Ask) {
        guard ask?.id == target.id, case let .submit(c) = target.kind else { return }
        advanceAsk()
        guard let editing = session?.editing else { return }
        said = .submitSending(c.host)
        // Prepared again from the action as it was (its URL, filter and flags) and sent only if
        // that's still the request the person confirmed, on the edits' queue (nothing changes the
        // form between the two).
        let (url, filter, flags) = (c.requestURL, c.filter, c.flags)
        editing.run { e -> Sending in
            let again = try e.submitPrepare(url: url, fields: filter, flags: flags, userInitiated: true)
            guard Self.confirmation(again, url: url, filter: filter, flags: flags) == c else { return .changed(again) }
            return .sent(try e.submitSend(url: url, fields: filter, flags: flags))
        } done: { [weak self] result in
            switch result {
            case let .success(.sent(data)): self?.handleOutcome(data, host: c.host)
            case let .success(.changed(data)):
                self?.said = nil
                self?.handlePrepared(data, url: url, filter: filter, flags: flags)
            case .failure: self?.said = .submitNetwork(c.host)
            }
        }
    }

    private func handleOutcome(_ data: Data, host: String) {
        guard let json = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
              let outcome = json["outcome"] as? String else {
            said = .submitNetwork(host)
            return
        }
        let status = UInt16(json["status"] as? Int ?? 0)
        let name = json["host"] as? String ?? host
        switch outcome {
        case "sent": said = .submitSent(name, status)
        case "http_error": said = .submitFailed(name, status)
        case "unencrypted": said = .submitHttp(name)
        case "private": said = .submitPrivateFailed(name)
        default: said = .submitNetwork(name)
        }
    }

    private func act(_ effects: [ScriptOutcome.Effect], userInitiated: Bool) {
        for e in effects {
            // Stopped since (a dialog's Stop scripts, a pause): the rest is dropped.
            guard runs, let session else { return }
            switch e.kind {
            case "goto":
                if let p = e.page, p < session.document.pageCount { session.go(to: .page(p, e.top.map { CGPoint(x: 0, y: $0) })) }
            case "open_uri":
                guard let uri = e.uri else { break }
                if LinkPolicy.allowed(uri) {
                    // The dialog must show the host the way the resolver sees it (punycode), never the native-script form a homograph uses.
                    let host = e.displayHost ?? Self.host(uri)
                    if mayAsk() { enqueueAsk(Ask(kind: .link(uri: uri, host: host, leakedFields: e.leakedFields ?? []))) }
                } else {
                    said = .link
                }
            case "beep":
                beep()
            case "print":
                if mayAsk() { session.print() }
            case "reset_form":
                if mayAsk() { enqueueAsk(Ask(kind: .reset(fields: e.fields ?? [], exclude: e.exclude ?? false))) }
            case "submit_form":
                let action = SubmitAction(
                    url: e.url ?? "",
                    fields: e.fields ?? [],
                    flags: e.flags ?? 0,
                    host: e.displayHost ?? Self.host(e.url ?? ""),
                    refusal: SubmitRefusal(wire: e.refused))
                requestSubmit(action, userInitiated: userInitiated)
            case "launch":
                said = .launch
            case "focus":
                if let name = e.field { session.focus(named: name) }
            case "log":
                DebugLog.write("document script: \(e.message ?? "")")
            case "set_ocg_state":
                // Layers switched as a link's action would (the pages and the Layers tab follow).
                guard let changes = e.changes,
                      let data = try? JSONSerialization.data(withJSONObject: ["changes": changes, "preserve_rb": e.preserve ?? true]),
                      let json = String(data: data, encoding: .utf8) else { break }
                session.applySetOcgState(json: json)
            default:
                // A field's error is said under it (above).
                break
            }
        }
    }

    /// `app.beep`: the system's short alert sound, only with sounds and Script beeps on (Settings),
    /// the app in front, a second apart at most.
    private func beep() {
        let d = UserDefaults.standard
        guard Feedback.sounds, d.object(forKey: Self.beepKey) == nil || d.bool(forKey: Self.beepKey),
              UIApplication.shared.applicationState == .active else { return }
        let now = CACurrentMediaTime()
        guard now - lastBeep >= 1 else { return }
        lastBeep = now
        // Tink: the system's own short sound; muted by the Ring/Silent switch.
        AudioServicesPlaySystemSound(1057)
    }

    /// The next timer the scripts armed: fired when it's due, while their document is open. One that
    /// comes due while a dialog or a confirmation shows waits (its effects would show unseen behind
    /// it, or replace what's asked): it runs once they close.
    private func arm(_ t: ScriptOutcome.Timer) {
        cancelTimer()
        let wait = max(0, Double(t.at) / 1000 - Date().timeIntervalSince1970)
        let item = DispatchWorkItem { [weak self] in
            MainActor.assumeIsolated {
                guard let self, self.runs else { return }
                self.timer = nil
                guard self.prompt == nil, self.ask == nil else { return self.heldTimer = t }
                self.run(.timer(t.id))
            }
        }
        timer = item
        DispatchQueue.main.asyncAfter(deadline: .now() + wait, execute: item)
    }

    /// A timer that came due while a dialog or a confirmation showed runs now that none does.
    private func fireHeldTimer() {
        guard let t = heldTimer, runs, prompt == nil, ask == nil else { return }
        heldTimer = nil
        run(.timer(t.id))
    }

    private func cancelTimer() {
        timer?.cancel()
        timer = nil
        heldTimer = nil
    }

    private static func cut(_ s: String, _ n: Int) -> String {
        s.count > n ? String(s.prefix(n)) + "…" : s
    }

    /// A link's host, or a mail link's address (the desktop's `host_of`), as the resolver sees it:
    /// an international name in its ASCII (`xn--`) form, never the look-alike's native script.
    static func host(_ link: String) -> String {
        var rest = Substring(link)
        let web = link.range(of: "://") != nil
        if let r = link.range(of: "://") { rest = link[r.upperBound...] }
        if rest.lowercased().hasPrefix("mailto:") { rest = rest.dropFirst(7) }
        let host = rest.prefix { !"/?#\\".contains($0) }
        // A web link's user name (…@) isn't its host; a mail address is shown whole.
        let named = web ? String(host.split(separator: "@").last ?? host) : String(host)
        // `cut` adds the ellipsis after the characters it keeps: 119 + `…` makes the 120.
        return cut(HostText.ascii(named) ?? "", maxHost - 1)
    }
}