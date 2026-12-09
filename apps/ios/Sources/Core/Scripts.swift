import Foundation
import ReaderFFI

// Document scripts' wire (crates/ffi/src/edit/js.rs): one event in as `reader.js_event/1` JSON,
// its outcome out as `reader.js/1`, nothing called back. A question a script asks pauses the event;
// the same event is fired again with the answers given so far (`reader.js_answers/1`), and the core
// replays it from its start, so the document is touched once, when the event completes.

/// One event of a document's scripts.
enum ScriptEvent: Sendable {
    case open
    case pageOpen(Int)
    case pageClose(Int)
    case focus(String)
    case blur(String)
    /// Typing in a text field (willCommit false): the text before, what replaces the selection, and
    /// where the selection was (characters).
    case keystroke(field: String, text: String, change: String, start: Int, end: Int)
    /// A text field's value committed (its keystroke, validation, calculations and format): `key` 0
    /// none, 1 a tap away, 2 Return, 3 the next field.
    case commit(field: String, text: String, key: Int)
    /// A check box flipped or a radio group's button chosen.
    case toggle(String)
    /// The document's calculations, after a change made without the scripts.
    case calculate
    /// A choice's options picked, by index.
    case choose(String, [Int])
    /// A push button tapped.
    case click(String)
    case willSave, didSave, willPrint, didPrint
    case timer(UInt32)
    /// A ResetForm's fields back to their defaults (every one but them with `exclude`, all with none).
    case reset(fields: [String], exclude: Bool)

    /// A value being checked: its alerts are said under the field, not in a dialog.
    var checks: Bool {
        switch self {
        case .keystroke, .commit: true
        default: false
        }
    }

    var json: String {
        var o: [String: Any] = ["schema": "reader.js_event/1"]
        switch self {
        case .open: o["kind"] = "open"
        case let .pageOpen(p): o["kind"] = "page_open"; o["page"] = p
        case let .pageClose(p): o["kind"] = "page_close"; o["page"] = p
        case let .focus(f): o["kind"] = "focus"; o["name"] = f
        case let .blur(f): o["kind"] = "blur"; o["name"] = f
        case let .keystroke(f, text, change, start, end):
            o["kind"] = "keystroke"; o["name"] = f; o["value"] = text; o["change"] = change
            o["sel_start"] = start; o["sel_end"] = end; o["commit"] = false
        case let .commit(f, text, key):
            o["kind"] = "keystroke"; o["name"] = f; o["value"] = text; o["commit"] = true; o["commit_key"] = key
        case let .toggle(f): o["kind"] = "toggle"; o["name"] = f
        case .calculate: o["kind"] = "calculate"
        case let .choose(f, picked): o["kind"] = "choose"; o["name"] = f; o["picked"] = picked
        case let .click(f): o["kind"] = "click"; o["name"] = f
        case .willSave: o["kind"] = "doc_will_save"
        case .didSave: o["kind"] = "doc_did_save"
        case .willPrint: o["kind"] = "doc_will_print"
        case .didPrint: o["kind"] = "doc_did_print"
        case let .timer(id): o["kind"] = "timer"; o["id"] = id
        case let .reset(fields, exclude): o["kind"] = "reset"; o["fields"] = fields; o["exclude"] = exclude
        }
        return String(decoding: (try? JSONSerialization.data(withJSONObject: o)) ?? Data(), as: UTF8.self)
    }
}

/// An answer to a script's question: an alert's button (0 the one that goes on, 1 the other), or
/// what was typed for `app.response`.
enum ScriptAnswer: Sendable {
    case button(Int)
    case text(String)

    /// `reader.js_answers/1` for `answers`, by prompt id; nil for none.
    static func json(_ answers: [UInt32: ScriptAnswer]) -> String? {
        guard !answers.isEmpty else { return nil }
        var a: [String: Any] = [:]
        for (id, answer) in answers {
            switch answer {
            case let .button(i): a[String(id)] = i
            case let .text(t): a[String(id)] = t
            }
        }
        let o: [String: Any] = ["schema": "reader.js_answers/1", "answers": a]
        return (try? JSONSerialization.data(withJSONObject: o)).map { String(decoding: $0, as: UTF8.self) }
    }
}

/// What an event did (`reader.js/1`).
struct ScriptOutcome: Decodable, Sendable {
    /// A question a script waits on: an alert (its `buttons`, nType 0–3) or a response.
    struct Prompt: Decodable, Sendable {
        let id: UInt32
        let kind: String
        let buttons: Int?
        let title: String?
        let message: String?
        let question: String?
        let `default`: String?
        let password: Bool?
    }

    /// Something a script asked the app to do; nothing happens without the app.
    struct Effect: Decodable, Sendable {
        let kind: String
        let page: Int?
        let top: Double?
        let uri: String?
        /// The `open_uri` target's host the way the resolver sees it (punycode); nil from a core
        /// older than the field.
        let displayHost: String?
        /// The form's fields whose text the `open_uri` target's query or fragment carries, which
        /// opening it would share with its host (empty or absent when none).
        let leakedFields: [String]?
        let url: String?
        /// A submit's Table 237 flags and its refusal ("http", "private", "scheme"; nil: a public
        /// https host), as the core classifies it.
        let flags: UInt32?
        let refused: String?
        let field: String?
        let message: String?
        let fields: [String]?
        let exclude: Bool?
        /// A `set_ocg_state`'s steps, each `{"on"|"off"|"toggle": [layer names]}`, and whether
        /// radio-button groups keep one on (`preserve`).
        let changes: [[String: [String]]]?
        let preserve: Bool?

        enum CodingKeys: String, CodingKey {
            case kind, page, top, uri, url, flags, refused, field, message, fields, exclude, changes, preserve
            case displayHost = "display_host"
            case leakedFields = "leaked_fields"
        }
    }

    struct Timer: Decodable, Sendable {
        let id: UInt32
        /// When it's due, epoch milliseconds.
        let at: Int64
    }

    let complete: Bool
    /// The event began with a direct person click (a push button, a link's or widget's script, a
    /// mouse down or up), so a submit it asks for is not the document's automatic one.
    let userInitiated: Bool
    let pending: [Prompt]
    let effects: [Effect]
    let diagnostics: [String]
    let dirtyPages: [Int]
    let timers: [Timer]?
    /// A keystroke's or commit's: whether it stands, and the text it leaves.
    let accepted: Bool?
    let text: String?

    enum CodingKeys: String, CodingKey {
        case complete, pending, effects, diagnostics, timers, accepted, text
        case userInitiated = "user_initiated"
        case dirtyPages = "dirty_pages"
    }
}

/// `reader_document_javascript`'s bits that mean the catalog itself carries scripts (reader-core's
/// `has_any_js_hint`: named scripts, a script as the open action, the document's own actions). A
/// field's scripts aren't in the catalog: its flags say (`DocumentEdit.Field.scripted`).
enum ScriptProbe {
    static let catalog = UInt32(READER_JS_HAS_NAMES | READER_JS_HAS_OPEN_ACTION_JS | READER_JS_HAS_DOC_ACTIONS)
}