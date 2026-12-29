import ReaderFFI
import SwiftUI
import UIKit

/// What of the page's text is being changed (Edit text): a line (its run; none: no text there) or a
/// paragraph (its block), its text as typed, and what that does, checked as it's typed.
@MainActor
@Observable
final class TextEditEntry {
    let page: Int
    let run: DocumentEdit.TextRun?
    /// The paragraph being changed (nil: a line), and why a line is changed alone where its block
    /// can't be a paragraph's edit.
    let block: DocumentEdit.TextBlock?
    let why: String?
    var text: String
    /// The text as editing started.
    let from: String
    /// The standard font setting the characters the run's font lacks, and how many it sets.
    var standIn: String?
    var substituted = 0
    /// Characters typed that no font has: the text can't be set.
    var refused = 0
    /// Why the text couldn't be set (a failure other than the fonts).
    var problem: String?
    var working = false
    /// A paragraph too long for the room below it as typed; once Done found it so, what fits it
    /// (`asked`; `fit` nil: even a tenth smaller won't).
    var overflow = false
    var asked = false
    var fit: (share: CGFloat, size: CGFloat)?
    /// The paragraph's line the caret is on (split before it), and a block below it to join.
    var caretLine = 0
    var joinable = false

    init(page: Int, run: DocumentEdit.TextRun?, why: String? = nil) {
        self.page = page
        self.run = run
        block = nil
        self.why = why
        let t = run?.text ?? ""
        text = t
        from = t
    }

    init(page: Int, block: DocumentEdit.TextBlock, text: String) {
        self.page = page
        run = nil
        self.block = block
        why = nil
        self.text = text
        self.from = text
    }

    /// It can be changed (there's text, and the editor can change it).
    var editable: Bool { block != nil || (run != nil && run?.blocked == nil) }
    var unchanged: Bool { text == from }
}

/// Edit text: the selected text's paragraph changed where it is, with the keyboard (a line where
/// its block can't be a paragraph's edit, or on request). A line is a text field over it, on paper
/// that covers it, in its font and size; a paragraph is drawn as the edit will set it, each
/// keystroke set anew a line at a time by the core (its glyphs, its carets), a field unseen taking
/// the keys. Either follows scroll and zoom; the core says as it's typed what it would do (a font
/// standing in, a letter no font has, a paragraph too long for the room below), the bar under the
/// pages saying so. Done sets it (one step to undo), and stays until the page's tiles show the new
/// text: no blank, no double text. A paragraph that doesn't fit asks first (set smaller, let it
/// overlap, undo); one made a line or more shorter offers to close up the space.
@MainActor
final class TextEditor: NSObject, UITextFieldDelegate {
    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    private var entry: TextEditEntry?
    private var box: UIView?
    private var field: UITextField?
    /// A line just set: its field stays until the page's revision `until` is drawn.
    private var leaving: [(page: Int, until: Int, box: UIView)] = []
    private var checking = false
    private var pendingCheck: String?
    /// The paragraph open, its last preview, and the views that draw it.
    private var paragraph: Paragraph?
    private var preview: Paragraph.Preview?
    private var image: UIImageView?
    private var caret: CAShapeLayer?
    /// Each page's blocks split and joined by hand, and its blocks as last told.
    private var manual: [Int: [DocumentEdit.BlockManual]] = [:]
    private var blocks: [Int: [DocumentEdit.TextBlock]] = [:]
    /// Paragraphs let overlap what's below them: marked until saved.
    private var marks: [(page: Int, rect: CGRect, view: UIView)] = []

    init(host: ReaderController) {
        self.host = host
    }

    var isEditing: Bool { entry != nil }

    /// The paragraph where the selection starts (`area`, its first line's, page points) of `page`,
    /// to change, the caret where it was; or its line (`oneLine`, or where its block can't be a
    /// paragraph's edit, the bar saying why); if neither can be changed, the bar says why until
    /// dismissed. Opened off the main thread (the paragraph's parse, its fonts, its first preview):
    /// `shown` hears when what it opened is on screen, in that same turn (the selection stays till then).
    func begin(page: Int, area: CGRect, oneLine: Bool = false, shown: (@MainActor () -> Void)? = nil) {
        finish()
        // One thing typed in at a time: a text box typed in is kept first (one that can't be stays).
        guard host.textBox.end(), let editing = session.editing else { return shown?() ?? () }
        let manual = self.manual[page] ?? []
        let scale = host.traitCollection.displayScale
        enum Begun: @unchecked Sendable {
            case paragraph(DocumentEdit.TextBlock, Paragraph, Paragraph.Preview?, [DocumentEdit.TextBlock])
            case line(DocumentEdit.TextRun?, String?, [DocumentEdit.TextBlock])
        }
        // Timed from the tap to what it opened drawn (Perf: text-open).
        let t0 = CACurrentMediaTime()
        editing.run({ e -> Begun in
            let all = e.textBlocks(page: page, manual: manual)
            let at = CGPoint(x: area.minX, y: area.midY)
            let hit = all.filter { $0.rect.insetBy(dx: -1, dy: -1).contains(at) }.min { a, _ in a.editable }
            if !oneLine, let b = hit, b.editable, let p = try? e.openParagraph(page: page, lines: b.lines, scale: scale) {
                return .paragraph(b, p, p.preview(p.text), all)
            }
            return .line(e.textRuns(page: page, touching: area).first, oneLine ? nil : hit?.why, all)
        }) { [weak self] r in
            defer { shown?() }
            guard let self, case let .success(begun) = r else { return }
            switch begun {
            case let .paragraph(b, p, v, all):
                self.blocks[page] = all
                let e = TextEditEntry(page: page, block: b, text: p.text)
                e.joinable = self.below(b, on: page) != nil
                self.entry = e
                self.session.textEdit = e
                self.paragraph = p
                self.showParagraph(e, v, caretNear: CGPoint(x: area.minX, y: area.midY))
                Self.timed("text-open paragraph", since: t0)
            case let .line(run, why, all):
                self.blocks[page] = all
                let e = TextEditEntry(page: page, run: run, why: why)
                self.entry = e
                self.session.textEdit = e
                if e.editable {
                    self.show(e)
                    Self.timed("text-open line", since: t0)
                }
            }
        }
    }

    func pageColoursChanged() {
        placeLeaving()
        recolour()
        redraw()
    }

    private func recolour() {
        guard let box, let field else { return }
        let theme = host.pageTheme
        let accent = theme.isDark ? Palette.darkPageAccent : Palette.accent
        if let caret {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            box.layer.borderColor = accent.cgColor
            caret.fillColor = accent.withAlphaComponent(0.25).cgColor
            caret.strokeColor = (theme.isDark ? accent : theme.inkColor).cgColor
            CATransaction.commit()
        } else {
            box.backgroundColor = theme.paperColor
            // ReaderTextRun supplies the font but no ink colour.
            field.textColor = theme.inkColor
            field.tintColor = accent
        }
    }

    private func show(_ e: TextEditEntry) {
        let box = UIView()
        let f = UITextField()
        f.text = e.text
        f.borderStyle = .none
        f.returnKeyType = .done
        f.autocorrectionType = .no
        f.delegate = self
        f.addTarget(self, action: #selector(changed), for: .editingChanged)
        box.addSubview(f)
        host.addOverPages(box)
        self.box = box
        field = f
        recolour()
        place()
        f.becomeFirstResponder()
        bringIntoView()
    }

    /// A paragraph open: drawn as the core sets it, the caret near `point` (page points), a field
    /// unseen taking the keys.
    private func showParagraph(_ e: TextEditEntry, _ first: Paragraph.Preview?, caretNear point: CGPoint) {
        let box = UIView()
        box.backgroundColor = .clear
        box.layer.borderWidth = 1.5
        let image = UIImageView()
        image.layer.magnificationFilter = .nearest
        box.addSubview(image)
        let caret = CAShapeLayer()
        caret.lineWidth = 1
        box.layer.addSublayer(caret)
        let f = UITextField(frame: CGRect(x: 0, y: 0, width: 1, height: 1))
        f.text = e.text
        f.textColor = .clear
        f.tintColor = .clear
        f.returnKeyType = .done
        f.autocorrectionType = .no
        f.spellCheckingType = .no
        f.delegate = self
        f.accessibilityIdentifier = "paragraph-field"
        f.addTarget(self, action: #selector(changed), for: .editingChanged)
        box.addSubview(f)
        box.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped(_:))))
        box.accessibilityIdentifier = "paragraph-edit"
        host.addOverPages(box)
        self.box = box
        self.image = image
        self.caret = caret
        field = f
        recolour()
        // Its first preview, made as it opened: only drawn here.
        apply(first)
        place()
        // Focus puts the caret at the end: it goes where the selection was after.
        f.becomeFirstResponder()
        if let p = preview {
            let at = Self.caret(p, near: point, size: e.block?.size ?? 10)
            setCaret(at, anchor: at)
        }
        bringIntoView()
    }

    /// The UTF-16 offset whose caret is nearest `point` (page points): on the line whose baseline
    /// is nearest it, the caret nearest along it (of two in one place, a line's start, the later).
    private static func caret(_ p: Paragraph.Preview, near point: CGPoint, size: CGFloat) -> Int {
        guard let line = p.carets.map(\.baseline).min(by: { abs($0 - 0.3 * size - point.y) < abs($1 - 0.3 * size - point.y) }) else { return 0 }
        var best = 0, d = CGFloat.infinity
        for (i, c) in p.carets.enumerated() where abs(c.baseline - line) < 0.01 && abs(c.x - point.x) <= d {
            best = i
            d = abs(c.x - point.x)
        }
        return best
    }

    private func setCaret(_ at: Int, anchor: Int) {
        guard let f = field, let a = f.position(from: f.beginningOfDocument, offset: anchor), let b = f.position(from: f.beginningOfDocument, offset: at) else { return }
        f.selectedTextRange = f.textRange(from: a, to: b)
        drawCaret()
    }

    @objc private func tapped(_ g: UITapGestureRecognizer) {
        guard let e = entry, let b = e.block, let p = preview, let box else { return }
        let v = g.location(in: box)
        let k = max(host.pageScale * host.pageZoom, 0.01)
        let origin = drawn?.origin ?? b.rect.origin
        let point = CGPoint(x: origin.x + v.x / k, y: origin.y + v.y / k)
        let at = Self.caret(p, near: point, size: b.size)
        field?.becomeFirstResponder()
        setCaret(at, anchor: at)
    }

    /// The paragraph as typed set anew (the last that could be set kept when it can't), and drawn.
    private func repreview() {
        guard let e = entry, let p = paragraph else { return }
        apply(p.preview(e.text))
    }

    /// A preview of the text as typed taken (nil: it can't be set, the last kept), and drawn.
    private func apply(_ v: Paragraph.Preview?) {
        guard let e = entry else { return }
        if let v {
            preview = v
            e.overflow = v.overflow
            e.standIn = v.substitute
            e.substituted = v.substituted
            e.refused = 0
        } else {
            e.refused = max(e.refused, 1)
        }
        if !e.overflow { e.asked = false }
        redraw()
    }

    /// The area drawn (page points): the paragraph, and what's set anew or pushed down.
    private var drawn: CGRect? {
        guard let e = entry, let b = e.block else { return nil }
        let r = preview.map { $0.rect.isEmpty ? b.rect : $0.rect.union(b.rect) } ?? b.rect
        return r.insetBy(dx: -2, dy: -2)
    }

    private func redraw() {
        guard let p = paragraph, let area = drawn, let image else { return }
        let k = max(host.pageScale * host.pageZoom, 0.01)
        image.image = p.draw(scale: k * host.traitCollection.displayScale, area: area, theme: host.pageTheme).map { UIImage(cgImage: $0) }
        place()
    }

    /// The caret, or the selection line by line, over the drawing.
    private func drawCaret() {
        guard let e = entry, let b = e.block, let p = preview, let f = field, let caret, let range = f.selectedTextRange else { return }
        let a = f.offset(from: f.beginningOfDocument, to: range.start), z = f.offset(from: f.beginningOfDocument, to: range.end)
        let k = max(host.pageScale * host.pageZoom, 0.01)
        let origin = drawn?.origin ?? b.rect.origin
        let view = { (x: CGFloat, y: CGFloat) in CGPoint(x: (x - origin.x) * k, y: (y - origin.y) * k) }
        let path = UIBezierPath()
        let span = { (i: Int) -> (CGFloat, CGFloat) in (p.carets[i].baseline - 0.85 * b.size, p.carets[i].baseline + 0.25 * b.size) }
        guard p.carets.indices.contains(a), p.carets.indices.contains(z) else { return }
        if z > a {
            var from = a
            for i in a...z {
                if i == z || abs(p.carets[i + 1 < p.carets.count ? i + 1 : i].baseline - p.carets[from].baseline) > 0.01 {
                    let (top, foot) = span(from)
                    let x1 = max(p.carets[min(i + 1, z)].x, p.carets[from].x + 1)
                    path.append(UIBezierPath(rect: CGRect(origin: view(p.carets[from].x, top), size: CGSize(width: (x1 - p.carets[from].x) * k, height: (foot - top) * k))))
                    from = i + 1
                    if from > z { break }
                }
            }
            caret.lineWidth = 0
        } else {
            let (top, foot) = span(a)
            path.move(to: view(p.carets[a].x, top))
            path.addLine(to: view(p.carets[a].x, foot))
            caret.lineWidth = 1.5
        }
        caret.path = path.cgPath
        // The paragraph's line the caret's on.
        e.caretLine = b.lines.firstIndex { p.carets[z].baseline >= $0.minY && p.carets[z].baseline <= $0.maxY + 0.5 } ?? 0
    }

    func textFieldDidChangeSelection(_ textField: UITextField) {
        if paragraph != nil { drawCaret() }
    }

    /// The line's font at `size`: the PDF's by its name if the phone has it, else the system's.
    private static func font(_ name: String, _ size: CGFloat) -> UIFont {
        UIFont(name: name, size: size) ?? UIFont(name: name.replacingOccurrences(of: ",", with: "-"), size: size) ?? .systemFont(ofSize: size)
    }

    /// Over the line, as wide as what's typed needs (the line's height, a little paper around it);
    /// over the paragraph and what it draws. The marks of paragraphs let overlap follow too.
    func place() {
        placeMarks()
        guard let e = entry, let box else { return }
        if let area = drawn {
            let r = host.rectInScroll(area, page: e.page)
            let k = max(host.pageScale * host.pageZoom, 0.01)
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            box.transform = .identity
            box.bounds = CGRect(x: 0, y: 0, width: area.width * k, height: area.height * k)
            box.center = CGPoint(x: r.midX, y: r.midY)
            box.transform = CGAffineTransform(rotationAngle: CGFloat(host.pageRotation) * .pi / 180)
            image?.frame = box.bounds
            CATransaction.commit()
            drawCaret()
            return
        }
        guard let run = e.run, let field else { return }
        let r = host.rectInScroll(run.rect, page: e.page)
        let k = max(host.pageScale * host.pageZoom, 0.01)
        let font = Self.font(run.font, max(run.size * k, 4))
        if field.font?.pointSize != font.pointSize { field.font = font }
        let typed = ((field.text ?? "") as NSString).size(withAttributes: [.font: font]).width
        let pad = 2 * k
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        box.transform = .identity
        box.bounds = CGRect(x: 0, y: 0, width: max(run.rect.width * k, typed + 2) + 2 * pad, height: run.rect.height * k + 2 * pad)
        box.center = CGPoint(x: r.midX, y: r.midY)
        box.transform = CGAffineTransform(rotationAngle: CGFloat(host.pageRotation) * .pi / 180)
        field.frame = box.bounds.insetBy(dx: pad, dy: pad)
        CATransaction.commit()
    }

    /// A zoom ended: the paragraph drawn again at the scale it shows at.
    func zoomEnded() {
        if paragraph != nil { redraw() }
    }

    func bringIntoView() {
        guard let e = entry else { return }
        // A paragraph's bar has a second row, its buttons.
        if let area = drawn { return host.reveal(area, page: e.page, bar: 120) }
        guard let run = e.run else { return }
        host.reveal(run.rect, page: e.page)
    }

    @objc private func changed() {
        guard let e = entry else { return }
        e.text = field?.text ?? ""
        if paragraph != nil {
            // A keystroke's own work: set anew, its carets, drawn (Perf: text-key).
            let t0 = CACurrentMediaTime()
            repreview()
            return Self.timed("text-key paragraph", since: t0)
        }
        place()
        check(e.text)
    }

    /// What the fonts can do with `text`, the latest asked only (checks queue behind each other).
    private func check(_ text: String) {
        pendingCheck = text
        guard !checking, let e = entry, let index = e.run?.index, let editing = session.editing else { return }
        checking = true
        pendingCheck = nil
        let page = e.page, run = index, t0 = CACurrentMediaTime()
        editing.run({ $0.checkText(page: page, run: run, text) }) { [weak self] r in
            guard let self else { return }
            self.checking = false
            Self.timed("text-key line", since: t0)
            if case let .success(s?) = r, self.entry === e {
                e.standIn = s.substituted > 0 && !s.substitute.isEmpty ? s.substitute : nil
                e.substituted = s.substituted
                e.refused = s.refused
                e.problem = nil
            }
            if let next = self.pendingCheck { self.check(next) }
        }
    }

    /// A timing line (Perf) of what Edit text did since `t0`.
    private static func timed(_ what: String, since t0: CFTimeInterval) {
        Perf.report("\(what) ms=\(String(format: "%.2f", (CACurrentMediaTime() - t0) * 1000))")
    }

    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        finish()
        return false
    }

    /// Done: the text set if it changed (one step to undo); while a character can't be set it
    /// refuses, the bar saying why and the field staying. A paragraph too long for the room below
    /// it asks what to do first. What can't be edited, or unchanged, just closes.
    func finish() {
        guard let e = entry, !e.working else { return }
        guard e.editable, !e.unchanged else { return close() }
        guard e.refused == 0 else { return }
        if let b = e.block {
            if e.overflow {
                if !e.asked {
                    e.fit = paragraph?.fit(e.text).flatMap { $0.share < 1 ? $0 : nil }
                    e.asked = true
                }
                return
            }
            return setParagraph(e, b, grow: .push)
        }
        guard let r0 = e.run else { return close() }
        e.working = true
        let page = e.page, run = r0.index, text = e.text
        session.edit({ try $0.setText(page: page, run: run, text) }) { [weak self] r in
            guard let self else { return }
            e.working = false
            switch r {
            case .success: self.retire(until: self.session.revision(of: page))
            case .failure(is ReaderSession.RestoredFirst): break
            case let .failure(f as DocumentEdit.Failure) where f.status == READER_STATUS_UNSUPPORTED:
                e.refused = max(e.refused, 1)
            case .failure:
                e.problem = Strings.errorOther("")
            }
        }
    }

    /// What the edit offered, carried out of the edits' queue.
    private final class Offer: @unchecked Sendable {
        var by: CGFloat?
    }

    private func setParagraph(_ e: TextEditEntry, _ b: DocumentEdit.TextBlock, grow: DocumentEdit.Grow) {
        e.working = true
        let page = e.page, lines = b.lines, text = e.text, offer = Offer()
        let overlapped = drawn
        session.edit({ try $0.setParagraph(page: page, lines: lines, text, grow: grow) { offer.by = $0 } }) { [weak self] r in
            guard let self else { return }
            e.working = false
            switch r {
            case .success:
                if case .overlap = grow, let a = overlapped { self.mark(page: page, rect: a) }
                self.retire(until: self.session.revision(of: page))
                self.session.closeUp = offer.by
            case .failure(is ReaderSession.RestoredFirst): break
            case .failure:
                e.problem = FfiDocument.lastError.isEmpty ? Strings.errorOther("") : FfiDocument.lastError
            }
        }
    }

    /// The bar's answers to a paragraph that doesn't fit: set smaller, or over what's below.
    func fitParagraph() {
        guard let e = entry, let b = e.block, let f = e.fit else { return }
        // Drawn as Fit sets it: what stays until the page's tiles show it.
        if let v = paragraph?.previewFit(e.text, share: f.share) {
            preview = v
            redraw()
        }
        setParagraph(e, b, grow: .fit(f.share))
    }

    func overlapParagraph() {
        guard let e = entry, let b = e.block else { return }
        setParagraph(e, b, grow: .overlap)
    }

    /// Only the caret's line changed (the desktop's Option-click).
    func oneLine() {
        guard let e = entry, let b = e.block, b.lines.indices.contains(e.caretLine) else { return }
        let page = e.page, line = b.lines[e.caretLine]
        close()
        begin(page: page, area: CGRect(x: line.minX + 1, y: line.midY, width: 0, height: 0), oneLine: true)
    }

    /// The paragraph told wrong, split before the caret's line or joined with the block below:
    /// its page's blocks told again so, and it opened again.
    func split() {
        guard let e = entry, let b = e.block, e.caretLine > 0, b.lines.indices.contains(e.caretLine) else { return }
        let l = b.lines[e.caretLine]
        retell(e.page, .split(CGPoint(x: l.minX, y: l.minY)), at: b.lines[0])
    }

    func join() {
        guard let e = entry, let b = e.block, let next = below(b, on: e.page) else { return }
        retell(e.page, .join(CGPoint(x: next.lines[0].minX, y: next.lines[0].minY)), at: b.lines[0])
    }

    private func retell(_ page: Int, _ m: DocumentEdit.BlockManual, at line: CGRect) {
        manual[page, default: []].append(m)
        close()
        begin(page: page, area: CGRect(x: line.minX + 1, y: line.midY, width: 0, height: 0))
    }

    /// The block below `b` in its column on `page`, as last told.
    private func below(_ b: DocumentEdit.TextBlock, on page: Int) -> DocumentEdit.TextBlock? {
        (blocks[page] ?? []).filter { $0 != b && $0.rect.minY >= b.rect.maxY - 1 && $0.rect.minX < b.rect.maxX && $0.rect.maxX > b.rect.minX }.min { $0.rect.minY < $1.rect.minY }
    }

    /// A paragraph let overlap what's below it, marked in the danger colour (as the page's paper
    /// has it, light) until saved.
    private func mark(page: Int, rect: CGRect) {
        let v = UIView()
        v.isUserInteractionEnabled = false
        let danger = UIColor(resource: .danger).resolvedColor(with: UITraitCollection(userInterfaceStyle: .light))
        v.backgroundColor = danger.withAlphaComponent(0.08)
        v.layer.borderColor = danger.cgColor
        v.layer.borderWidth = 1.5
        v.accessibilityIdentifier = "paragraph-overlap"
        host.addOverPages(v)
        marks.append((page, rect, v))
        placeMarks()
    }

    private func placeMarks() {
        if !session.editState.unsaved {
            for m in marks { m.view.removeFromSuperview() }
            marks = []
        }
        for m in marks { m.view.frame = host.rectInScroll(m.rect, page: m.page) }
    }

    /// Something else is to be typed in (a text box): what's typed set, as Done would, else (it
    /// can't be: a letter no font has, or it doesn't fit) left. One being set stays till it shows.
    func end() {
        finish()
        if let e = entry, !e.working { close() }
    }

    /// Leaves without setting anything (Escape, the pages moving, Undo when it doesn't fit).
    func close() {
        field?.resignFirstResponder()
        box?.removeFromSuperview()
        box = nil
        field = nil
        entry = nil
        paragraph = nil
        preview = nil
        image = nil
        caret = nil
        session.textEdit = nil
    }

    /// The text was set: the keyboard goes, what was typed stays until the page shows what was set.
    private func retire(until rev: Int) {
        guard let e = entry, let box else { return close() }
        field?.resignFirstResponder()
        field?.isUserInteractionEnabled = false
        caret?.removeFromSuperlayer()
        box.layer.borderWidth = 0
        leaving.append((e.page, rev, box))
        self.box = nil
        field = nil
        entry = nil
        paragraph = nil
        preview = nil
        image = nil
        caret = nil
        session.textEdit = nil
        host.settleNow(e.page)
    }

    /// Page `page` settled at revision `rev`: what was set up to it goes.
    func settled(page: Int, revision rev: Int) {
        leaving.removeAll { l in
            guard l.page == page, rev >= l.until else { return false }
            l.box.removeFromSuperview()
            return true
        }
        placeMarks()
    }

    /// What was just set follows the pages as they scroll and zoom.
    func placeLeaving() {
        for l in leaving { l.box.removeFromSuperview() }
        leaving = []
    }
}

/// Under the pages while text is changed: a note on what the fonts do with what's typed (quietly,
/// a standard font standing in; in the danger colour after the warning circle, characters no font
/// has), and Done. A
/// paragraph's bar also offers to change only the caret's line, and to split or join a block told
/// wrong; one too long for the room below it asks: set smaller, let it overlap, undo. The note
/// keeps two lines while typing, so the bar doesn't grow as it changes. Text that can't be changed
/// says so, and why (the editor's reason, in English as on the desktop), until dismissed.
struct TextEditBar: View {
    let entry: TextEditEntry
    let session: ReaderSession

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 8) {
                note
                    .font(.footnote)
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .padding(.leading, 16)
                    .accessibilityAddTraits(.updatesFrequently)
                if !entry.asked {
                    Button { session.surface?.finishTextEdit() } label: {
                        // A try keeps the button's size, with a spinner for its label.
                        ZStack {
                            Text(Strings.done).opacity(entry.working ? 0 : 1)
                            if entry.working { ProgressView() }
                        }
                    }
                    .fontWeight(.semibold)
                    .foregroundStyle(.primary)
                    .frame(minWidth: 44, minHeight: 44)
                    .padding(.horizontal, 10)
                    .accessibilityIdentifier("text-done")
                }
            }
            if entry.block != nil { actions.padding(.horizontal, 12) }
        }
        .padding(.vertical, 6)
        .padding(.trailing, 4)
        .surface(in: .rect(cornerRadius: 26))
        .padding(.horizontal, 8)
    }

    @ViewBuilder
    private var actions: some View {
        let editor = session.surface
        ScrollView(.horizontal, showsIndicators: false) {
            HStack(spacing: 6) {
                if entry.asked {
                    if let f = entry.fit {
                        Button(Strings.textFit(String(format: "%.1f", f.size))) { editor?.textEditorAction(.fit) }
                            .buttonStyle(.borderedProminent)
                            .tint(Palette.primary(ThemeColor.chosen))
                            .foregroundStyle(Palette.onPrimary(ThemeColor.chosen))
                            .accessibilityIdentifier("text-fit")
                    }
                    Button(Strings.textOverlap) { editor?.textEditorAction(.overlap) }.buttonStyle(.bordered).accessibilityIdentifier("text-overlap")
                    Button(Strings.undo) { editor?.textEditorAction(.cancel) }.buttonStyle(.bordered).accessibilityIdentifier("text-undo")
                } else if entry.unchanged {
                    Button(Strings.textOneLine) { editor?.textEditorAction(.oneLine) }.buttonStyle(.bordered).accessibilityIdentifier("text-one-line")
                    if entry.caretLine > 0 {
                        Button(Strings.textSplit) { editor?.textEditorAction(.split) }.buttonStyle(.bordered).accessibilityIdentifier("text-split")
                    }
                    if entry.joinable {
                        Button(Strings.textJoin) { editor?.textEditorAction(.join) }.buttonStyle(.bordered).accessibilityIdentifier("text-join")
                    }
                }
            }
            .controlSize(.small)
        }
    }

    @ViewBuilder
    private var note: some View {
        if entry.block != nil {
            Group {
                if entry.refused > 0 {
                    problem(Strings.textUnsupported)
                } else if let p = entry.problem {
                    problem(p)
                } else if entry.overflow {
                    problem(entry.asked && entry.fit == nil ? "\(Strings.textWontFit)\n\(Strings.textFitNone)" : Strings.textWontFit)
                } else if let other = entry.standIn {
                    Text(Strings.textSubstituted(entry.substituted, entry.block?.font ?? "", other)).foregroundStyle(.secondary)
                } else {
                    Text(verbatim: " ")
                }
            }
            .lineLimit(2, reservesSpace: true)
        } else if let run = entry.run, entry.editable {
            Group {
                if entry.refused > 0 {
                    problem(Strings.textCantSet(entry.refused, run.font))
                } else if let p = entry.problem {
                    problem(p)
                } else if let other = entry.standIn {
                    Text(Strings.textSubstituted(entry.substituted, run.font, other)).foregroundStyle(.secondary)
                } else if let why = entry.why {
                    Text(Strings.textLineOnly(why)).foregroundStyle(.secondary)
                } else {
                    Text(verbatim: run.font).foregroundStyle(.secondary)
                }
            }
            .lineLimit(2, reservesSpace: true)
        } else {
            VStack(alignment: .leading, spacing: 2) {
                problem(Strings.textNotEditable).fontWeight(.semibold)
                if let why = entry.run?.blocked, !why.isEmpty { Text(verbatim: why).foregroundStyle(.secondary) }
            }
        }
    }
}

extension TextEditBar {
    /// What can't be done with what's typed: the warning circle and its words in the danger colour.
    fileprivate func problem(_ text: String) -> some View {
        Label(text, systemImage: "exclamationmark.circle").foregroundStyle(Color(.danger))
    }
}

/// After a paragraph got a line or more shorter: Close up the space (the text below pulled up), or
/// dismissed.
struct CloseUpBar: View {
    let session: ReaderSession

    var body: some View {
        HStack(spacing: 8) {
            Button(Strings.textCloseUp) { session.closeUpNow() }
                .buttonStyle(.borderedProminent)
                .tint(Palette.primary(ThemeColor.chosen))
                .foregroundStyle(Palette.onPrimary(ThemeColor.chosen))
                .accessibilityIdentifier("text-close-up")
            Spacer(minLength: 0)
            Button { session.closeUp = nil } label: { Image(systemName: "xmark") }
                .frame(minWidth: 44, minHeight: 44)
                .accessibilityLabel(Strings.close)
        }
        .padding(.vertical, 6)
        .padding(.horizontal, 12)
        .surface(in: .rect(cornerRadius: 26))
        .padding(.horizontal, 8)
    }
}
