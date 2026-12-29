import CoreGraphics
import Foundation
import ReaderFFI

/// An editing session on a document: the core's (reader_edit_*), the desktop's model. Its
/// changes are journaled in the app's own folder as they're made, so a crash or the system
/// closing the app loses none: the next session on the file offers them back. Every call reads or
/// writes the file, so callers make them off the main thread, one at a time.
final class DocumentEdit: @unchecked Sendable {
    struct State: Equatable, Sendable {
        var revision: UInt64 = 0
        var canUndo = false
        var canRedo = false
        var unsaved = false
        /// Pages were added, removed, turned or reordered: the pages are laid out again.
        var pagesMoved = false
        /// The save just made appended to a signed file whose text was changed: the old text is still
        /// in it, which is said.
        var keptText = false
        /// The unsaved edits are in the journal; false while its last write failed (a full disk, a
        /// folder that can't be written): they'd go with a crash until a write succeeds.
        var journaled = true
    }

    /// What a change redrew: part of a page (page points), or all of it.
    struct Dirty: Sendable {
        let page: Int
        let whole: Bool
        let rect: CGRect
    }

    /// A change made: the session's state, what it redrew, and the document as edited now.
    struct Change: @unchecked Sendable {
        let state: State
        let dirty: [Dirty]
        let document: PdfDocument
        /// Pages moved: for each page now, the page it was (nil: new).
        var pageMap: [Int?]?
        /// It only appended a markup annotation (an ink stroke, a rectangle, an arrow) to its page's:
        /// no note, link, form field, media or 3D model came or went, and none moved, so what's
        /// read from the page's annotations stays (`ReaderSession.annotationsRevision`).
        var appendedMarkup = false
    }

    enum Kind: UInt32, Sendable {
        case other = 0, highlight, underline, strike, note, ink, rectangle, arrow, textBox, signature, stamp
    }

    /// How a mark looks: colour, opacity, and the line's width (a text box's text size).
    struct Style: Equatable, Sendable {
        var red: Float, green: Float, blue: Float
        var opacity: Float = 1
        var width: Float = 2

        var ffi: ReaderMarkupStyle { ReaderMarkupStyle(color: (red, green, blue), opacity: opacity, width: width) }
    }

    struct Annotation: Sendable, Identifiable {
        let id: UInt64
        let kind: Kind
        let movable: Bool
        let resizable: Bool
        let restylable: Bool
        /// A stamp placed here: turned to any angle (turnStamp).
        let turnable: Bool
        let rect: CGRect
        let style: Style
        let text: String
    }

    /// A form field's widget on a page, as filled now.
    struct Field: Sendable, Identifiable {
        enum Kind: UInt32, Sendable { case other = 0, text, checkbox, radio, choice, signature }
        struct Option: Sendable {
            let export: String
            let text: String
            let selected: Bool
        }

        /// The field's (text and choices are set by it).
        let field: UInt64
        /// This widget's (check boxes and radio buttons are set by it; a radio group's buttons share a field).
        let widget: UInt64
        let kind: Kind
        let readOnly: Bool
        let multiline: Bool
        let password: Bool
        /// A combo box (one choice, from a list that drops down), rather than a list box.
        let combo: Bool
        /// A combo box that takes text of its own.
        let editable: Bool
        let multiSelect: Bool
        /// Text in `maxLength` evenly spaced cells.
        let comb: Bool
        /// Characters at most (0: no limit).
        let maxLength: Int
        let checked: Bool
        let rect: CGRect
        let name: String
        /// Its name for people (`/TU`), else its own.
        let label: String
        var value: String
        let options: [Option]
        /// Its text as its appearance draws it: the /DA size in points (0: fitted to the box), the
        /// colour (RGB), the alignment (0 left, 1 centred, 2 right), and how far it's turned
        /// clockwise on the page as shown (degrees).
        let fontSize: CGFloat
        let colour: [Float]
        let align: Int
        let rotation: Int
        /// READER_FIELD_* flags past the ones above: a push button, hidden or not shown, its actions
        /// and scripts.
        var flags: UInt32 = 0

        var id: UInt64 { widget }

        private func has(_ f: Int32) -> Bool { flags & UInt32(f) != 0 }

        /// A push button (kind other): a tap runs its action, through the document's scripts.
        var pushButton: Bool { has(READER_FIELD_PUSHBUTTON) }
        /// Drawn on screen: neither Hidden nor NoView. A widget that isn't takes no taps and no
        /// stepping to it.
        var shown: Bool { !has(READER_FIELD_HIDDEN) && !has(READER_FIELD_NO_VIEW) }
        /// Its typing goes through a keystroke script (`/AA /K`).
        var keystrokeScript: Bool { has(READER_FIELD_JS_KEYSTROKE) }
        /// It has an action or a script of its own: the document has scripts to run.
        var scripted: Bool {
            flags & UInt32(READER_FIELD_HAS_ACTION | READER_FIELD_JS_KEYSTROKE | READER_FIELD_JS_VALIDATE | READER_FIELD_JS_CALCULATE | READER_FIELD_JS_FORMAT) != 0
        }

        /// Something a tap does something with.
        var fillable: Bool { !readOnly && kind != .other && shown }
    }

    struct Failure: Error {
        let status: ReaderStatus
        let detail: String
    }

    private let handle: OpaquePointer
    private let original: FfiDocument
    /// The document as last edited: what the next change's is shaped like.
    private var latest: FfiDocument

    /// Begins editing `document`, its journal in `journal` under `key` (the file's path).
    init(document: FfiDocument, password: [UInt8]?, journal: URL, key: String) throws {
        try? FileManager.default.createDirectory(at: journal, withIntermediateDirectories: true)
        var e: OpaquePointer?
        let status = journal.withUnsafeFileSystemRepresentation { dir in
            key.withCString { k in
                password.map { p in p.withUnsafeBufferPointer { reader_edit_begin(document.handle, $0.baseAddress, $0.count, dir, k, &e) } }
                    ?? reader_edit_begin(document.handle, nil, 0, dir, k, &e)
            }
        }
        guard status == READER_STATUS_OK, let e else { throw Failure(status: status, detail: FfiDocument.lastError) }
        handle = e
        original = document
        latest = document
    }

    /// Begins editing the document journaled in `journal` under `key` from the copy kept with its
    /// journal, its file gone (moved, renamed or deleted): `fit` is `.missing`, and it saves only to
    /// a new file (`save(as:)`). Its journaled edits are `recoverable` as for any session.
    init(journal: URL, key: String, password: [UInt8]?) throws {
        var e: OpaquePointer?
        let status = journal.withUnsafeFileSystemRepresentation { dir in
            key.withCString { k in
                password.map { p in p.withUnsafeBufferPointer { reader_edit_begin_journal(dir, k, $0.baseAddress, $0.count, &e) } }
                    ?? reader_edit_begin_journal(dir, k, nil, 0, &e)
            }
        }
        guard status == READER_STATUS_OK, let e else { throw Failure(status: status, detail: FfiDocument.lastError) }
        var d: OpaquePointer?
        guard reader_edit_document(e, &d) == READER_STATUS_OK, let d else {
            reader_edit_end(e)
            throw Failure(status: READER_STATUS_INTERNAL, detail: FfiDocument.lastError)
        }
        do {
            original = try FfiDocument(opened: d)
        } catch let f as FfiError {
            reader_edit_end(e)
            throw Failure(status: f.status, detail: f.detail)
        }
        handle = e
        latest = original
    }

    deinit { reader_edit_end(handle) }

    /// The document the session began on: for one begun from its journal, the copy kept there.
    var begun: FfiDocument { original }

    /// Edits a session that ended without saving left in the journal (0: none), whatever the file
    /// holds now (`fit`).
    var recoverable: Int { Int(reader_edit_recoverable(handle)) }

    /// Whether the document's file is still the one the edits are on (READER_FIT_*).
    enum Fit { case same, changed, missing }

    /// `.changed`: save refuses (READER_STATUS_CHANGED): ask Save as a Copy, Replace (`saveOver`) or
    /// Discard. `.missing`: offer Save As. Reads the file: not every frame.
    var fit: Fit {
        switch Int32(reader_edit_fit(handle)) {
        case READER_FIT_CHANGED: .changed
        case READER_FIT_MISSING: .missing
        default: .same
        }
    }

    /// The journals in `folder` as JSON (`[{key, edits, base, sealed, written}]`): one with edits
    /// is unsaved work, never pruned.
    static func journals(in folder: URL) -> String {
        var s: OpaquePointer?
        let status = folder.withUnsafeFileSystemRepresentation { reader_journals($0, &s) }
        guard status == READER_STATUS_OK, let s else { return "[]" }
        defer { reader_string_free(s) }
        var n = 0
        guard let p = reader_string_utf8(s, &n) else { return "[]" }
        return String(decoding: UnsafeBufferPointer(start: p, count: n), as: UTF8.self)
    }

    var state: State {
        var s = ReaderEditState()
        _ = reader_edit_state(handle, &s)
        return Self.state(s)
    }

    func recover() throws -> Change { try change { reader_edit_recover(handle, &$0) } }
    func discard() throws -> Change { try change { reader_edit_discard(handle, &$0) } }
    func undo() throws -> Change { try change { reader_edit_undo(handle, &$0) } }
    func redo() throws -> Change { try change { reader_edit_redo(handle, &$0) } }

    /// Marks the selection's text (highlight, underline or strike-through): one step over its pages.
    func mark(_ selection: TextSelection, _ kind: Kind, _ style: Style) throws -> Change {
        var st = style.ffi
        return try change { s in selection.withHandle { reader_edit_mark_selection(handle, $0, kind.rawValue, &st, &s) } }
    }

    /// Adds ink to `page`: strokes of points (page points) with the pen's pressure 0...1.
    func addInk(page: Int, strokes: [[(CGPoint, CGFloat)]], style: Style) throws -> Change {
        let points = strokes.flatMap { $0 }.map { ReaderInkPoint(x: Float($0.0.x), y: Float($0.0.y), pressure: Float($0.1)) }
        let lengths = strokes.map { UInt32($0.count) }
        var st = style.ffi
        var c = try change { s in reader_edit_add_ink(handle, UInt32(page), points, lengths, lengths.count, &st, &s) }
        c.appendedMarkup = true
        return c
    }

    func addNote(page: Int, at p: CGPoint, text: String, style: Style) throws -> Change {
        var st = style.ffi
        return try change { s in reader_edit_add_note(handle, UInt32(page), Float(p.x), Float(p.y), text, &st, &s) }
    }

    /// A rectangle (`from`, `to` its corners) or an arrow (from its tail to its head).
    func addShape(page: Int, _ kind: Kind, from a: CGPoint, to b: CGPoint, style: Style) throws -> Change {
        var st = style.ffi
        var c = try change { s in reader_edit_add_shape(handle, UInt32(page), kind.rawValue, Float(a.x), Float(a.y), Float(b.x), Float(b.y), &st, &s) }
        c.appendedMarkup = true
        return c
    }

    func addTextBox(page: Int, rect: CGRect, text: String, style: Style) throws -> Change {
        var st = style.ffi
        return try change { s in reader_edit_add_text_box(handle, UInt32(page), Self.ffi(rect), text, &st, &s) }
    }

    /// Text box `id`'s text, rectangle, size (the style's width) and colour, one step to undo
    /// (READER_STATUS_UNSUPPORTED as addTextBox's).
    func setTextBox(page: Int, id: UInt64, rect: CGRect, text: String, style: Style) throws -> Change {
        var st = style.ffi
        return try change { s in reader_edit_set_text_box(handle, UInt32(page), id, Self.ffi(rect), text, &st, &s) }
    }

    /// Where annotation `id` is in page `page`'s `/Annots`: what `PdfDocument.render(hiding:)` leaves out.
    func annotPlace(page: Int, id: UInt64) -> Int? {
        var i: UInt32 = 0
        return reader_edit_annot_place(handle, UInt32(page), id, &i) == READER_STATUS_OK ? Int(i) : nil
    }

    func move(page: Int, id: UInt64, to rect: CGRect) throws -> Change {
        try change { s in reader_edit_move_annot(handle, UInt32(page), id, Self.ffi(rect), &s) }
    }

    /// A new look, and for a note or a text box new text (nil keeps it).
    func restyle(page: Int, id: UInt64, style: Style, text: String?) throws -> Change {
        var st = style.ffi
        return try change { s in
            if let text { text.withCString { reader_edit_restyle_annot(handle, UInt32(page), id, &st, $0, &s) } } else { reader_edit_restyle_annot(handle, UInt32(page), id, &st, nil, &s) }
        }
    }

    func delete(page: Int, ids: [UInt64]) throws -> Change {
        try change { s in reader_edit_delete_annots(handle, UInt32(page), ids, ids.count, &s) }
    }

    /// The topmost annotation under `p` (page points) of `page`.
    func hit(page: Int, at p: CGPoint) -> UInt64? {
        var id: UInt64 = 0
        guard reader_edit_hit(handle, UInt32(page), Float(p.x), Float(p.y), &id) == READER_STATUS_OK, id != 0 else { return nil }
        return id
    }

    /// Page `page`'s annotations as edited now, bottom to top.
    /// The session's id for the annotation at place `index` of page `page`'s `/Annots` (as
    /// `PdfDocument.notes` lists it).
    func annotID(page: Int, index: Int) -> UInt64? {
        var id: UInt64 = 0
        return reader_edit_annot_id(handle, UInt32(page), UInt32(index), &id) == READER_STATUS_OK ? id : nil
    }

    /// The annotation the last change added (the first, over pages): its page, place and id.
    func lastAdded() -> (page: Int, index: Int, id: UInt64)? {
        var p: UInt32 = 0, i: UInt32 = 0, id: UInt64 = 0
        return reader_edit_last_added(handle, &p, &i, &id) ? (Int(p), Int(i), id) : nil
    }

    func annotations(page: Int) -> [Annotation] {
        var a: OpaquePointer?
        guard reader_edit_annots(handle, UInt32(page), &a) == READER_STATUS_OK, let a else { return [] }
        defer { reader_annots_free(a) }
        var n = 0, len = 0
        guard let items = reader_annots_items(a, &n) else { return [] }
        let strings = reader_annots_strings(a, &len)
        return (0..<n).map { i in
            let it = items[i]
            let text = strings.map { String(decoding: UnsafeBufferPointer(start: $0 + Int(it.text_offset), count: Int(it.text_len)), as: UTF8.self) } ?? ""
            return Annotation(id: it.id, kind: Kind(rawValue: it.kind) ?? .other,
                              movable: it.abilities & UInt32(READER_ANNOT_MOVABLE) != 0,
                              resizable: it.abilities & UInt32(READER_ANNOT_RESIZABLE) != 0,
                              restylable: it.abilities & UInt32(READER_ANNOT_RESTYLABLE) != 0,
                              turnable: it.abilities & UInt32(READER_ANNOT_TURNABLE) != 0,
                              rect: CGRect(x: CGFloat(it.rect.x0), y: CGFloat(it.rect.y0), width: CGFloat(it.rect.x1 - it.rect.x0), height: CGFloat(it.rect.y1 - it.rect.y0)),
                              style: Style(red: it.style.color.0, green: it.style.color.1, blue: it.style.color.2, opacity: it.style.opacity, width: it.style.width),
                              text: text)
        }
    }

    // MARK: Forms

    /// Page `page`'s form fields as filled now, a record a widget.
    /// The size in page points text widget `widget` shows `text` at, as its appearance sets it (the
    /// field's /DA size, else fitted to the box with the field's font); 0 when it isn't one.
    func fieldTextSize(widget: UInt64, _ text: String) -> CGFloat {
        CGFloat(reader_edit_field_text_size(handle, widget, text))
    }

    func fields(page: Int) -> [Field] {
        var f: OpaquePointer?
        guard reader_edit_form_fields(handle, UInt32(page), &f) == READER_STATUS_OK, let f else { return [] }
        defer { reader_fields_free(f) }
        var n = 0, no = 0, ns = 0
        guard let items = reader_fields_items(f, &n), n > 0 else { return [] }
        let opts = reader_fields_options(f, &no)
        let bytes = reader_fields_strings(f, &ns)
        let str = { (o: UInt32, l: UInt32) -> String in
            guard let bytes, l > 0 else { return "" }
            return String(decoding: UnsafeBufferPointer(start: bytes + Int(o), count: Int(l)), as: UTF8.self)
        }
        let has = { (flags: UInt32, f: Int32) in flags & UInt32(f) != 0 }
        return (0..<n).map { i in
            let it = items[i]
            let name = str(it.name_offset, it.name_len), label = str(it.label_offset, it.label_len)
            let options: [Field.Option] = opts.map { o in (Int(it.first_option)..<Int(it.first_option + it.option_count)).map { j in
                Field.Option(export: str(o[j].export_offset, o[j].export_len), text: str(o[j].text_offset, o[j].text_len), selected: o[j].selected != 0)
            } } ?? []
            return Field(field: it.id, widget: it.widget, kind: Field.Kind(rawValue: it.kind) ?? .other,
                         readOnly: has(it.flags, READER_FIELD_READ_ONLY), multiline: has(it.flags, READER_FIELD_MULTILINE),
                         password: has(it.flags, READER_FIELD_PASSWORD), combo: has(it.flags, READER_FIELD_COMBO),
                         editable: has(it.flags, READER_FIELD_EDITABLE), multiSelect: has(it.flags, READER_FIELD_MULTI_SELECT), comb: has(it.flags, READER_FIELD_COMB),
                         maxLength: Int(it.max_len), checked: it.checked != 0,
                         rect: CGRect(x: CGFloat(it.rect.x0), y: CGFloat(it.rect.y0), width: CGFloat(it.rect.x1 - it.rect.x0), height: CGFloat(it.rect.y1 - it.rect.y0)),
                         name: name, label: label.isEmpty ? name : label, value: str(it.value_offset, it.value_len), options: options,
                         fontSize: CGFloat(it.font_size), colour: [it.color.0, it.color.1, it.color.2], align: Int(it.align), rotation: Int(it.turn),
                         flags: it.flags)
        }
    }

    /// The document's certification level: 0 none; 1 no changes at all (filling breaks it); 2
    /// filling and signing allowed; 3 annotating too.
    var certification: Int { Int(reader_edit_is_certified(handle)) }

    func setText(field: UInt64, _ text: String) throws -> Change {
        try change { s in text.withCString { reader_edit_set_field_text(handle, field, $0, &s) } }
    }

    /// A check box or radio button on or off (a radio group's others go off).
    func setBool(widget: UInt64, _ on: Bool) throws -> Change {
        try change { s in reader_edit_set_field_bool(handle, widget, on ? 1 : 0, &s) }
    }

    /// Options `indices` chosen (none: cleared).
    func setChoice(field: UInt64, _ indices: [Int]) throws -> Change {
        let ix = indices.map { UInt32($0) }
        return try change { s in reader_edit_set_field_choice(handle, field, ix, ix.count, &s) }
    }

    // MARK: Scripts

    /// Gives the session its document's scripts (`on`), the VM made on the first event, or takes
    /// them away (READER_STATUS_* as a Failure when it can't).
    func beginScripts(_ on: Bool) throws {
        let status = reader_js_begin(handle, on)
        guard status == Int32(READER_STATUS_OK.rawValue) else { throw Failure(status: ReaderStatus(UInt32(bitPattern: status)), detail: FfiDocument.lastError) }
    }

    /// The document's `/AA /WC` if its scripts run, then its VM goes.
    func endScripts() { reader_js_end(handle) }

    /// READER_JS_* bits for the session now (active, enabled, poisoned, read-only, timers).
    var scriptState: UInt32 { reader_js_state(handle) }

    /// Runs `event` with the answers given so far: its outcome, and what it changed (one step to
    /// undo, applied before this returns), nil when it changed nothing. A run paused on a question
    /// changes nothing.
    func fire(_ event: ScriptEvent, answers: [UInt32: ScriptAnswer]) throws -> (ScriptOutcome, Change?) {
        let before = state.revision
        let answered = ScriptAnswer.json(answers)
        let json: UnsafeMutablePointer<CChar>? = event.json.withCString { e in
            if let answered { answered.withCString { reader_js_fire(handle, e, $0) } } else { reader_js_fire(handle, e, nil) }
        }
        guard let json else { throw Failure(status: READER_STATUS_INVALID_ARGUMENT, detail: FfiDocument.lastError) }
        // Valid until this thread's next fire: decoded at once.
        let outcome = try JSONDecoder().decode(ScriptOutcome.self, from: Data(bytes: json, count: strlen(json)))
        guard state.revision != before else { return (outcome, nil) }
        return (outcome, try change { s in reader_edit_state(handle, &s) })
    }

    /// The print job of the document as edited, without its form, actions or scripts, to `url`:
    /// what a scripted document prints.
    func printCopy(to url: URL) throws {
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_print_copy(handle, $0) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
    }


    // MARK: Form submits

    /// Prepares a form submit (reader.edit_submit/1): `decision` is refused (with its reason) or
    /// confirm (with the whole destination, format and fields). Reads the document only: no undo
    /// step, journal write or clean-state change. Call it off the main thread.
    func submitPrepare(url: String, fields: [String], flags: UInt32, userInitiated: Bool) throws -> Data {
        let fieldsJSON = String(data: try JSONSerialization.data(withJSONObject: fields), encoding: .utf8)
        let json: UnsafeMutablePointer<CChar>? = url.withCString { u in
            fieldsJSON!.withCString { f in reader_edit_submit_prepare(handle, u, f, flags, userInitiated) }
        }
        return try Self.submitJSON(json)
    }

    /// Prepares and sends a form submit, re-checking the destination and every redirect in the
    /// core; the response body is ignored. Call it off the main thread.
    func submitSend(url: String, fields: [String], flags: UInt32) throws -> Data {
        let fieldsJSON = String(data: try JSONSerialization.data(withJSONObject: fields), encoding: .utf8)
        let json: UnsafeMutablePointer<CChar>? = url.withCString { u in
            fieldsJSON!.withCString { f in reader_edit_submit_send(handle, u, f, flags) }
        }
        return try Self.submitJSON(json)
    }

    private static func submitJSON(_ json: UnsafeMutablePointer<CChar>?) throws -> Data {
        guard let json else { throw Failure(status: READER_STATUS_INVALID_ARGUMENT, detail: FfiDocument.lastError) }
        // Valid until this thread's next submit call: copied at once.
        return Data(bytes: json, count: strlen(json))
    }

    // MARK: Text

    /// A line of the page's text as the core edits it (a run): what `setText` takes, its
    /// rectangle (page points), its font's size and name, and why it can't be edited (nil: it can).
    struct TextRun: Sendable {
        let index: Int
        let rect: CGRect
        let size: CGFloat
        let text: String
        let font: String
        let blocked: String?
    }

    /// What setting a run's text would do: the standard font that sets the letters the run's font
    /// lacks (empty: none), how many it sets, and how many no font has (the text is refused).
    struct TextSetting: Sendable {
        let substitute: String
        let substituted: Int
        let refused: Int
    }

    /// Page `page`'s runs that touch `area` (page points; a point is an area of no size), the
    /// topmost first.
    func textRuns(page: Int, touching area: CGRect) -> [TextRun] {
        var r: OpaquePointer?
        guard reader_edit_text_runs(handle, UInt32(page), Self.ffi(area), &r) == READER_STATUS_OK, let r else { return [] }
        defer { reader_runs_free(r) }
        var n = 0, len = 0
        guard let items = reader_runs_items(r, &n) else { return [] }
        let bytes = reader_runs_strings(r, &len)
        let str = { (o: UInt32, l: UInt32) -> String in
            guard let bytes, l > 0 else { return "" }
            return String(decoding: UnsafeBufferPointer(start: bytes + Int(o), count: Int(l)), as: UTF8.self)
        }
        return (0..<n).map { i in
            let it = items[i]
            return TextRun(index: Int(it.index),
                           rect: CGRect(x: CGFloat(it.rect.x0), y: CGFloat(it.rect.y0), width: CGFloat(it.rect.x1 - it.rect.x0), height: CGFloat(it.rect.y1 - it.rect.y0)),
                           size: CGFloat(it.size), text: str(it.text_offset, it.text_len), font: str(it.font_offset, it.font_len),
                           blocked: it.editable != 0 ? nil : str(it.blocked_offset, it.blocked_len))
        }
    }

    /// What setting run `run` of `page` to `text` would do, changing nothing (nil: it can't be read).
    func checkText(page: Int, run: Int, _ text: String) -> TextSetting? {
        var s = ReaderTextSetting()
        guard reader_edit_check_text(handle, UInt32(page), UInt32(run), text, &s) == READER_STATUS_OK else { return nil }
        return Self.setting(s)
    }

    /// What a replace did: how many matches it replaced, and the matches it didn't, each with its
    /// page and why, in kind (READER_REFUSED_*).
    struct Replaced: Sendable {
        let replaced: Int
        let refused: [Refusal]
    }

    struct Refusal: Sendable {
        let page: Int
        let kind: UInt32
    }

    /// `query`'s matches, as search finds them, replaced with `with` as the desktop does (a paragraph
    /// set anew, else the match's run; refused, with its kind, what can't be edited cleanly), one step
    /// to undo: every match, or with `hit` only that one (its page and caret range).
    func replace(_ query: String, hit: (page: Int, span: Range<Int>)?, with: String) throws -> (Change, Replaced) {
        var n: UInt32 = 0
        var count = 0
        var refused = [ReaderRefusal](repeating: ReaderRefusal(), count: 2000)
        let c = try change { s in
            query.withCString { q in
                with.withCString { w in
                    reader_edit_replace(handle, q, UInt32(READER_SEARCH_IGNORE_DIACRITICS), Int32(hit?.page ?? -1), UInt32(hit?.span.lowerBound ?? 0), UInt32(hit?.span.upperBound ?? 0), w, &n, &refused, refused.count, &count, &s)
                }
            }
        }
        let list = refused.prefix(min(count, refused.count)).map { Refusal(page: Int($0.page), kind: $0.kind) }
        return (c, Replaced(replaced: Int(n), refused: Array(list)))
    }

    /// Run `run` of `page` set to `text`: one step to undo. READER_STATUS_UNSUPPORTED, nothing
    /// changed, when a letter is in no font.
    func setText(page: Int, run: Int, _ text: String) throws -> Change {
        try change { s in text.withCString { reader_edit_set_text(handle, UInt32(page), UInt32(run), $0, nil, &s) } }
    }

    // MARK: Paragraphs

    /// A block of a page's text: its lines' boxes (page points, top to bottom), the box they make,
    /// its type's size, and why it changes a line at a time (nil: it's edited as a paragraph).
    struct TextBlock: Sendable, Equatable {
        let lines: [CGRect]
        let rect: CGRect
        let size: CGFloat
        let font: String
        let why: String?
        var editable: Bool { why == nil }
    }

    /// A block told wrong, split before its line whose top-left is the point, or joined with the
    /// block above where its first line's top-left is (page points).
    enum BlockManual: Sendable, Equatable {
        case split(CGPoint)
        case join(CGPoint)
    }

    /// Page `page`'s blocks, as reading mode tells them, with `manual`'s splits and joins made.
    func textBlocks(page: Int, manual: [BlockManual]) -> [TextBlock] {
        let m: [ReaderBlockManual] = manual.map {
            switch $0 {
            case let .split(p): ReaderBlockManual(kind: UInt32(READER_BLOCK_SPLIT), x: Float(p.x), y: Float(p.y))
            case let .join(p): ReaderBlockManual(kind: UInt32(READER_BLOCK_JOIN), x: Float(p.x), y: Float(p.y))
            }
        }
        var b: OpaquePointer?
        guard reader_edit_text_blocks(handle, UInt32(page), m, m.count, nil, &b) == READER_STATUS_OK, let b else { return [] }
        defer { reader_text_blocks_free(b) }
        var n = 0, ln = 0, sn = 0
        guard let items = reader_text_blocks_items(b, &n), let lines = reader_text_blocks_lines(b, &ln) else { return [] }
        let bytes = reader_text_blocks_strings(b, &sn)
        return (0..<n).map { i in
            let it = items[i]
            let ls = (0..<Int(it.lines_count)).map { Self.rect(lines[Int(it.lines_offset) + $0]) }
            let str = { (o: UInt32, l: UInt32) -> String in bytes.map { String(decoding: UnsafeBufferPointer(start: $0 + Int(o), count: Int(l)), as: UTF8.self) } ?? "" }
            return TextBlock(lines: ls, rect: Self.rect(it.rect), size: CGFloat(it.size), font: str(it.font_offset, it.font_len), why: it.editable != 0 ? nil : str(it.why_offset, it.why_len))
        }
    }

    /// The paragraph of `page` whose lines are `lines`, opened for typing (glyphs hinted for
    /// `scale` pixels per point; 0: unhinted).
    func openParagraph(page: Int, lines: [CGRect], scale: CGFloat) throws -> Paragraph {
        let l = lines.map { Self.ffi($0) }
        var p: OpaquePointer?
        let status = reader_paragraph_open(handle, UInt32(page), l, l.count, Float(scale), &p)
        guard status == READER_STATUS_OK, let p else { throw Failure(status: status, detail: FfiDocument.lastError) }
        return Paragraph(handle: p)
    }

    /// What a paragraph's edit does where it grows past the room below it.
    enum Grow: Sendable {
        case push, overlap
        case fit(CGFloat)
    }

    /// The paragraph of `page` whose lines are `lines` set to `text`: one step to undo; how far
    /// up closing the space it left would bring the text below (nil: it offers none) into `closeUp`.
    func setParagraph(page: Int, lines: [CGRect], _ text: String, grow: Grow, closeUp: @Sendable (CGFloat?) -> Void) throws -> Change {
        let l = lines.map { Self.ffi($0) }
        let (g, f): (UInt32, Float) = switch grow {
        case .push: (UInt32(READER_GROW_PUSH), 1)
        case .overlap: (UInt32(READER_GROW_OVERLAP), 1)
        case let .fit(share): (UInt32(READER_GROW_FIT), Float(share))
        }
        var c = ReaderCloseUp()
        let change = try change { s in text.withCString { reader_edit_set_paragraph(handle, UInt32(page), l, l.count, $0, g, f, &c, &s) } }
        closeUp(c.offered != 0 ? CGFloat(c.by) : nil)
        return change
    }

    /// The space the last paragraph's edit left closed up, as it offered: one step to undo.
    func closeUp() throws -> Change {
        try change { s in reader_edit_close_up(handle, &s) }
    }

    private static func setting(_ s: ReaderTextSetting) -> TextSetting {
        let name = withUnsafeBytes(of: s.substitute) { b in String(decoding: b.prefix { $0 != 0 }, as: UTF8.self) }
        return TextSetting(substitute: name, substituted: Int(s.substituted), refused: Int(s.refused))
    }

    // MARK: Images

    /// An image a page draws: its place in drawing order (what the calls take), its box and the
    /// room it can move in without a clip cutting it off (page points), whether it can be moved and
    /// resized (else only removed), and whether an editor added it.
    struct PageImage: Sendable {
        let index: Int
        let rect: CGRect
        let room: CGRect
        let movable: Bool
        let added: Bool
    }

    /// The images page `page` draws, in drawing order (the topmost last).
    func images(page: Int) -> [PageImage] {
        var out = [ReaderPageImage](repeating: ReaderPageImage(), count: reader_edit_page_images(handle, UInt32(page), nil, 0))
        let n = min(reader_edit_page_images(handle, UInt32(page), &out, out.count), out.count)
        return out.prefix(n).map { i in
            PageImage(index: Int(i.index), rect: Self.rect(i.rect), room: Self.rect(i.room), movable: i.movable != 0, added: i.added != 0)
        }
    }

    /// The topmost image page `page` draws under `p` (page points).
    func image(page: Int, at p: CGPoint) -> PageImage? {
        var index: Int32 = -1
        guard reader_edit_image_at(handle, UInt32(page), Float(p.x), Float(p.y), &index) == READER_STATUS_OK, index >= 0 else { return nil }
        return images(page: page).first { $0.index == Int(index) }
    }

    /// Image `index` of `page` moved or resized to fill `rect`: one step to undo.
    func moveImage(page: Int, index: Int, to rect: CGRect) throws -> Change {
        try change { s in reader_edit_move_image(handle, UInt32(page), UInt32(index), Self.ffi(rect), &s) }
    }

    func deleteImage(page: Int, index: Int) throws -> Change {
        try change { s in reader_edit_delete_image(handle, UInt32(page), UInt32(index), &s) }
    }

    /// A picture (a PNG or JPEG file's bytes) put on `page`, filling `rect` (its shape the
    /// caller's): one step to undo.
    func addImage(page: Int, in rect: CGRect, data: Data) throws -> Change {
        try change { s in
            data.withUnsafeBytes { b in reader_edit_add_image(handle, UInt32(page), Self.ffi(rect), b.bindMemory(to: UInt8.self).baseAddress, b.count, &s) }
        }
    }

    private static func rect(_ r: ReaderRect) -> CGRect {
        CGRect(x: CGFloat(r.x0), y: CGFloat(r.y0), width: CGFloat(r.x1 - r.x0), height: CGFloat(r.y1 - r.y0))
    }

    // MARK: Pages

    /// Pages `pages` turned `degrees` clockwise (a multiple of 90): one step to undo.
    func rotate(pages: [Int], by degrees: Int) throws -> Change {
        let p = pages.map { UInt32($0) }
        return try change { s in reader_edit_rotate_pages(handle, p, p.count, Int32(degrees), &s) }
    }

    /// The document's pages as they'll be: pages now, in their new order (one left out is
    /// removed): one step to undo.
    func setPages(_ order: [Int]) throws -> Change {
        let o = order.map { UInt32($0) }
        return try change { s in reader_edit_set_pages(handle, o, o.count, &s) }
    }

    /// An empty page after page `after` (-1: before the first), its size: one step to undo.
    func insertBlankPage(after: Int) throws -> Change {
        try change { s in reader_edit_insert_blank_page(handle, Int32(after), 0, 0, &s) }
    }

    /// `text` stamped into pages `pages` at `place` (READER_STAMP_*), in bold Helvetica in `style`'s
    /// colour and opacity, its width the size: one step to undo. READER_STATUS_INVALID_ARGUMENT for a
    /// character the standard fonts can't show.
    func addStamp(pages: [Int], text: String, place: UInt32, style: Style) throws -> Change {
        let p = pages.map { UInt32($0) }
        var st = style.ffi
        return try change { s in reader_edit_add_stamp(handle, p, p.count, text, place, &st, &s) }
    }

    /// A new document at `url` of pages `pages`, in this order, as edited now; this one doesn't change.
    func extract(pages: [Int], to url: URL) throws {
        let p = pages.map { UInt32($0) }
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_extract_pages(handle, p, p.count, $0, -1) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
    }

    // MARK: Scans

    /// A scan's pages into the document at `at` (0: before the first page), each processed in its
    /// mode with its text layer: one step to undo.
    func insertScan(_ scan: OpaquePointer, at: Int) throws -> Change {
        try change { s in reader_edit_insert_scan(handle, scan, UInt32(at), &s) }
    }

    /// Every page of the PDF at `url` before page `at`, as one step to undo; `password` for one
    /// that's encrypted (without it, or wrong: .passwordNeeded or .passwordWrong, nothing changed).
    func insertFile(_ url: URL, password: String?, at: Int) throws -> Change {
        let pw = Array((password ?? "").utf8)
        return try change { s in
            url.withUnsafeFileSystemRepresentation { path in
                pw.withUnsafeBufferPointer { b in
                    reader_edit_insert_file(handle, path, -1, password == nil ? nil : b.baseAddress, password == nil ? 0 : b.count, UInt32(at), &s)
                }
            }
        }
    }

    // MARK: Signatures

    /// A drawn signature in `rect` of `page` (as large as fits, its shape kept): its strokes in the
    /// pad's points.
    func addSignature(page: Int, in rect: CGRect, strokes: [[CGPoint]], style: Style) throws -> Change {
        let points = strokes.flatMap { $0 }.map { ReaderInkPoint(x: Float($0.x), y: Float($0.y), pressure: 1) }
        let lengths = strokes.map { UInt32($0.count) }
        var st = style.ffi
        return try change { s in reader_edit_add_signature_ink(handle, UInt32(page), Self.ffi(rect), points, lengths, lengths.count, &st, &s) }
    }

    /// A typed signature: `text` set in `font` (a TrueType face), as outlines.
    func addSignature(page: Int, in rect: CGRect, text: String, font: Data, style: Style) throws -> Change {
        var st = style.ffi
        return try change { s in
            text.withCString { t in font.withUnsafeBytes { f in
                reader_edit_add_signature_text(handle, UInt32(page), Self.ffi(rect), t, f.bindMemory(to: UInt8.self).baseAddress, f.count, &st, &s)
            } }
        }
    }

    /// A signature from a picture (a PNG or JPEG file's bytes), its paper taken out.
    func addSignature(page: Int, in rect: CGRect, image: Data) throws -> Change {
        try change { s in
            image.withUnsafeBytes { b in reader_edit_add_signature_image(handle, UInt32(page), Self.ffi(rect), b.bindMemory(to: UInt8.self).baseAddress, b.count, 0, 0, &s) }
        }
    }

    // MARK: Stamps

    /// A placed stamp now: its angle (degrees clockwise), its shape (width over height before it's
    /// turned), its opacity, and whether Save to my stamps keeps it.
    struct StampInfo: Sendable {
        let angle: Double
        let aspect: Double
        let opacity: Double
        let keepable: Bool
    }

    /// Stamp `key` (a standard one's id or one from `stamps`) on `page`, centred on `center`,
    /// `width` points wide before it's turned `angle` degrees clockwise; its fields from `fill`.
    func placeStamp(_ stamps: StampLibrary.Handle, key: String, fill: StampLibrary.Fill, page: Int, center: CGPoint, width: Double, angle: Double = 0) throws -> Change {
        try change { s in
            fill.withFFI { f in key.withCString { k in
                reader_edit_place_stamp(handle, stamps.pointer, k, f, UInt32(page), Float(center.x), Float(center.y), Float(width), Float(angle), &s)
            } }
        }
    }

    func turnStamp(page: Int, id: UInt64, to angle: Double) throws -> Change {
        try change { s in reader_edit_turn_stamp(handle, UInt32(page), id, Float(angle), &s) }
    }

    func stampOpacity(page: Int, id: UInt64, _ opacity: Double) throws -> Change {
        try change { s in reader_edit_stamp_opacity(handle, UInt32(page), id, Float(opacity), &s) }
    }

    func stampInfo(page: Int, id: UInt64) -> StampInfo? {
        var i = ReaderStampInfo()
        guard reader_edit_stamp_info(handle, UInt32(page), id, &i) else { return nil }
        return StampInfo(angle: Double(i.angle), aspect: Double(i.width / max(i.height, 0.001)), opacity: Double(i.opacity), keepable: i.keepable)
    }

    /// Save to my stamps: placed stamp `id` kept in `stamps`.
    func keepStamp(_ stamps: StampLibrary.Handle, page: Int, id: UInt64) throws {
        let st = reader_stamps_add_placed(stamps.pointer, handle, UInt32(page), id, nil)
        guard st == READER_STATUS_OK else { throw Failure(status: st, detail: FfiDocument.lastError) }
    }

    /// Saves into the document's own file: written beside it and renamed over it (atomic), from its
    /// path (the caller holds its security scope and coordinates the write).
    func save() throws -> State {
        var report = ReaderSaveReport(), s = ReaderEditState()
        let status = reader_edit_save(handle, -1, &report, &s)
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        var state = Self.state(s)
        state.keptText = report.kept_text != 0
        return state
    }

    /// Replace: saves the edits over the document's file that changed since they were made
    /// (`fit` `.changed`), as the person chose; as `save()` writes it.
    func saveOver() throws -> State {
        var report = ReaderSaveReport(), s = ReaderEditState()
        let status = reader_edit_save_over(handle, -1, &report, &s)
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        var state = Self.state(s)
        state.keptText = report.kept_text != 0
        return state
    }

    /// The file renamed or moved to `url` (the same file): saves go there now.
    func moved(to url: URL) throws {
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_moved(handle, $0) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
    }

    /// A smaller copy (Reduce file size): the file's size now and the copy's, in bytes, whether
    /// the copy is smaller (when it isn't there's nothing worth saving), how many images were replaced.
    struct Reduced: Sendable {
        let before: Int64
        let after: Int64
        let smaller: Bool
        let images: Int

        /// How much smaller, in percent of the file's size.
        var percent: Double { 100 - Double(after) * 100 / Double(max(before, 1)) }
    }

    /// The document as edited reduced at `level` (READER_REDUCE_*) and written whole to `url`,
    /// checked to open with every page. Seconds for a big scan: the core holds the session only to
    /// copy it, so edits go on meanwhile. `cancel` stops it between batches of pages (the write
    /// itself runs to its end), leaving nothing at `url`.
    func reduce(level: UInt32, to url: URL, cancel: Cancel) throws -> Reduced {
        var r = ReaderReduceReport()
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_reduce(handle, level, $0, -1, cancel.handle, &r) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        return Reduced(before: Int64(r.before), after: Int64(r.after), smaller: r.smaller != 0, images: Int(r.images))
    }

    /// A copy reduced to fit a size: its sizes as `Reduced`'s, the size asked for, whether the copy
    /// is no larger (when not, it's the smallest readable copy), and the resolution and JPEG quality
    /// its images were saved at (0 and 0: the lossless rewrite).
    struct Targeted: Sendable {
        let reduced: Reduced
        let targetBytes: UInt64
        let met: Bool
        let dpi: Float
        let quality: Int
    }

    /// The document as edited reduced as finely as fits in `maxBytes` (> 0) and written whole to
    /// `url`, as `reduce(level:)` writes it: Lossless when that fits, else images scaled down only as
    /// far as it takes, never coarser than the smallest readable copy. Up to six copies, so seconds
    /// more than a level's; `cancel` stops it between them too, leaving nothing at or beside `url`.
    func reduce(maxBytes: UInt64, to url: URL, cancel: Cancel) throws -> Targeted {
        var r = ReaderReduceTargetReport()
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_reduce_to_target(handle, maxBytes, $0, -1, cancel.handle, &r) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        let reduced = Reduced(before: Int64(r.before), after: Int64(r.after), smaller: r.smaller != 0, images: Int(r.images))
        return Targeted(reduced: reduced, targetBytes: r.target_bytes, met: r.met != 0, dpi: r.dpi, quality: Int(r.quality))
    }

    /// How many digital signatures the document has (0: not signed). A reduced copy is a rewrite,
    /// so it has none: the Reduce file size sheet says so.
    var signatures: Int { Int(reader_edit_signatures(handle)) }

    /// Verifies the saved document's digital signatures offline: integrity, signer trust, revocation
    /// and any eIDAS qualification. When `eutlDir` holds a verified local EU Trusted List cache,
    /// qualifications are checked against it; no network requests are made. Off the main thread.
    func verifySignatures(eutlDir: URL? = nil) throws -> [SignatureReport] {
        var out: OpaquePointer?
        let status: ReaderStatus
        if let eutlDir {
            status = eutlDir.withUnsafeFileSystemRepresentation { dir in
                reader_edit_verify_signatures(handle, dir, &out)
            }
        } else {
            status = reader_edit_verify_signatures(handle, nil, &out)
        }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        guard let out else { return [] }
        defer { reader_string_free(out) }
        var n = 0
        guard let p = reader_string_utf8(out, &n) else { return [] }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try decoder.decode([SignatureReport].self, from: Data(bytes: p, count: n))
    }

    /// Writes the document as edited to a new file at `url`, as `save(as:)` writes it, without the
    /// session going on from it: its undo steps and journal stay (a copy to be put somewhere).
    func writeCopy(to url: URL) throws {
        var report = ReaderSaveReport()
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_write_copy(handle, $0, -1, &report) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
    }

    /// Saves the document as edited to a new file at `url`; the session goes on from it.
    func save(as url: URL) throws -> State {
        var report = ReaderSaveReport(), s = ReaderEditState()
        let status = url.withUnsafeFileSystemRepresentation { reader_edit_save_as(handle, $0, -1, nil, &report, &s) }
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        var state = Self.state(s)
        state.keptText = report.kept_text != 0
        return state
    }

    // MARK: -

    /// Makes a change, then reads what it redrew and the document as it is now.
    private func change(_ call: (inout ReaderEditState) -> ReaderStatus) throws -> Change {
        var s = ReaderEditState()
        let status = call(&s)
        guard status == READER_STATUS_OK else { throw Failure(status: status, detail: FfiDocument.lastError) }
        // What it redrew, copied out under the session's lock.
        var records = [ReaderDirty](repeating: ReaderDirty(), count: reader_edit_dirty(handle, nil, 0))
        let n = min(reader_edit_dirty(handle, &records, records.count), records.count)
        let dirty: [Dirty] = records.prefix(n).map { d in
            Dirty(page: Int(d.page), whole: d.whole != 0,
                  rect: CGRect(x: CGFloat(d.rect.x0), y: CGFloat(d.rect.y0), width: CGFloat(d.rect.x1 - d.rect.x0), height: CGFloat(d.rect.y1 - d.rect.y0)))
        }
        var doc: OpaquePointer?
        guard reader_edit_document(handle, &doc) == READER_STATUS_OK, let doc else { throw Failure(status: READER_STATUS_INTERNAL, detail: FfiDocument.lastError) }
        // Pages moved, or (a journal restored) the page count changed without saying so.
        let count = Int(reader_page_count(doc))
        // Past the cap on one sizes buffer (FfiDocument.maxPages): refused before the page map's
        // buffer and the sizes' are made for it.
        guard count <= FfiDocument.maxPages else {
            reader_close(doc)
            throw Failure(status: READER_STATUS_LIMIT, detail: "\(count) pages")
        }
        let moved = s.pages_moved != 0 || count != latest.pageCount
        var map: [Int?]?
        if moved {
            var m = [Int32](repeating: -1, count: reader_edit_page_map(handle, nil, 0))
            let n = min(reader_edit_page_map(handle, &m, m.count), m.count)
            map = m.prefix(n).map { $0 >= 0 ? Int($0) : nil }
            // No map that fits: the first pages stay, the rest are new.
            if map?.count != count { map = (0..<count).map { $0 < latest.pageCount ? $0 : nil } }
        }
        latest = FfiDocument(edited: doc, like: latest, pagesMoved: moved)
        return Change(state: Self.state(s), dirty: dirty, document: latest, pageMap: map)
    }

    private static func state(_ s: ReaderEditState) -> State {
        State(revision: s.revision, canUndo: s.can_undo != 0, canRedo: s.can_redo != 0, unsaved: s.unsaved != 0, pagesMoved: s.pages_moved != 0, journaled: s.unsaved == 0 || s.journaled != 0)
    }

    private static func ffi(_ r: CGRect) -> ReaderRect {
        ReaderRect(x0: Float(r.minX), y0: Float(r.minY), x1: Float(r.maxX), y1: Float(r.maxY))
    }
}

/// A digital signature's verification report (the core's `SignatureReport`): the PDF signature's
/// fields with the core's `Verification` fields flattened alongside them, snake_case in JSON.
struct SignatureReport: Codable, Sendable {
    let field: String
    let documentTimestamp: Bool
    let subfilter: String?
    let byteRange: [UInt64]?
    let signedBytes: UInt64?
    let coverage: String
    let laterRevision: Bool?
    let trailingBytes: UInt64?
    let docMdp: UInt8?
    let reason: String?
    let location: String?
    let contact: String?
    let integrity: String
    let contentChanged: Bool?
    let signer: String?
    let fingerprint: String?
    let signingTime: String?
    let signingTimeSource: String?
    let certificate: SignatureCertificate?
    let certificateValid: Bool?
    let certificateUsage: Bool?
    let certificateTimeSource: String?
    let trust: String
    let revocation: String
    let ltv: Bool?
    let trustReason: String?
    let chain: [String]?
    let timestamp: String?
    let timestampTime: String?
    let timestampProvider: String?
    let qualification: SignatureQualification?
    let error: String?
}

/// The signer's certificate fields as the core reports them.
struct SignatureCertificate: Codable, Sendable {
    let subject: String
    let commonName: String?
    let issuer: String
    let serial: String
    let notBefore: String
    let notAfter: String
}

/// eIDAS qualification from the EU Trusted List, or unchecked qualified statements when it is off.
struct SignatureQualification: Codable, Sendable {
    let level: String
    let reason: String
    let eutlChecked: Bool
    let qcCompliance: Bool
    let qscd: Bool
    let qcType: String?
    let tspName: String?
    let territory: String?
    let serviceStatus: String?
    let retentionYears: UInt32?
    let pdsUrl: String?
    let qualifiedTimestamp: Bool
}