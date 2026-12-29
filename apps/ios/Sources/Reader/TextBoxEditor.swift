import ReaderFFI
import SwiftUI
import UIKit

/// The text box typed in place, for its bar (TextBoxBar): its size and colour, whether text in it
/// is selected (the bar shows then), and why what's typed can't be set (the bar shows then too).
@MainActor
@Observable
final class TextBoxState {
    var size: CGFloat
    var color: (Float, Float, Float)
    var selected = false
    var problem: String?

    init(size: CGFloat, color: (Float, Float, Float)) {
        self.size = size
        self.color = color
    }
}

/// Text boxes typed where they sit, as the desktop's (apps/desktop/src/edit/text_box.rs) and
/// Android's: the text box tool's tap puts a caret there and the box grows with its text, up to
/// the page's edge; a drag sets the width it wraps at. A picked box tapped again (or its Edit
/// text) is typed in again, the caret where it's tapped. The box is drawn as the saved file will
/// draw it (the core sets and draws it, off the main thread: TextBoxSet), over the page drawn
/// without it where it was; a text view, unseen, takes the keys (an input method's marked text
/// underlined in place) and is what VoiceOver reads, its caret's and marked text's rectangles
/// where the glyphs are (the candidate bar opens there). A tap elsewhere keeps it as one edit,
/// the box picked; one left empty goes. While text in it is selected, the bar over the keyboard
/// has its colours, size and Delete (TextBoxBar). A box kept stays drawn, as typed, until the
/// page's tiles show it. What's typed is checked as it's typed, as a paragraph's is: a letter no
/// font has outlines the box in the danger colour and is said in its bar, and the box stays open
/// with what was typed (a tap elsewhere or Done doesn't keep it) until it's fixed or closed.
@MainActor
final class TextBoxEditor: NSObject, UITextViewDelegate {
    /// The text view that takes the keys, its own text unseen: its caret and marked text are where
    /// the box's glyphs are drawn.
    final class Input: UITextView {
        weak var editor: TextBoxEditor?

        override func caretRect(for position: UITextPosition) -> CGRect {
            editor?.rect(offset(from: beginningOfDocument, to: position), nil, in: self) ?? super.caretRect(for: position)
        }

        override func firstRect(for range: UITextRange) -> CGRect {
            editor?.rect(offset(from: beginningOfDocument, to: range.start), offset(from: beginningOfDocument, to: range.end), in: self) ?? super.firstRect(for: range)
        }

        // No selection of its own on screen (no highlight, no handles over the page): the box draws
        // its selection by its glyphs.
        override func selectionRects(for range: UITextRange) -> [UITextSelectionRect] { [] }
    }

    /// The box typed in: `id` nil for a new one; `rect` its top left and the width it wraps at.
    private struct Open {
        let page: Int
        let id: UInt64?
        var rect: CGRect
        var size: CGFloat
        var color: (Float, Float, Float)
        var grows: Bool
        let was: Was?
        var at: CGPoint?
    }

    /// A box as it was when it was opened (kept as it was, it's no edit), and its place in /Annots.
    private struct Was {
        let text: String
        let rect: CGRect
        let size: CGFloat
        let color: (Float, Float, Float)
        let index: Int?
    }

    /// A text box's text sits this far inside its box, in points (reader-ops' TEXT_PAD).
    private static let pad: CGFloat = 2
    /// Room kept between a box that grows and the page's right edge, in points.
    private static let edge: CGFloat = 8
    /// The sizes the bar and a picked box's menu offer (the desktop's).
    static let sizes: [CGFloat] = [8, 10, 12, 14, 18, 24, 36]

    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    private var open: Open?
    private var set: TextBoxSet?
    private var asked = 0
    private let queue = DispatchQueue(label: "text-box", qos: .userInteractive)
    /// Over the page, in its own points (scaled to the zoom): the page under where the box was, its
    /// glyphs, its selection, caret and marked text, its frame. Takes no touches.
    private let canvas = UIView()
    private let under = CALayer()
    private var underRender: Cancel?
    private let glyphs = CALayer()
    private let selection = CAShapeLayer()
    private let caret = CAShapeLayer()
    private let border = CAShapeLayer()
    /// Over the box: presses on it put the caret, or a selection, where the glyphs are.
    private let grip = UIView()
    private let input = Input()
    private var anchor = 0
    /// Zoomed in for this box already, and the zoom under way.
    private var zoomed = false
    private var zooming = false
    /// Boxes kept, drawn until the page's revision `until` is in.
    private var leaving: [(page: Int, until: Int?, view: UIView)] = []

    init(host: ReaderController) {
        self.host = host
        super.init()
        canvas.isUserInteractionEnabled = false
        canvas.layer.anchorPoint = .zero
        for l in [under, glyphs] {
            l.actions = ["contents": NSNull(), "backgroundColor": NSNull(), "bounds": NSNull(), "position": NSNull()]
            l.anchorPoint = .zero
            canvas.layer.addSublayer(l)
        }
        selection.actions = ["path": NSNull(), "fillColor": NSNull()]
        canvas.layer.addSublayer(selection)
        caret.actions = ["path": NSNull(), "fillColor": NSNull()]
        canvas.layer.addSublayer(caret)
        border.actions = ["path": NSNull(), "lineWidth": NSNull(), "strokeColor": NSNull()]
        border.fillColor = nil
        canvas.layer.addSublayer(border)
        input.editor = self
        input.delegate = self
        input.backgroundColor = .clear
        input.textColor = .clear
        input.tintColor = .clear
        input.isScrollEnabled = false
        input.isUserInteractionEnabled = false
        input.textContainerInset = .zero
        input.textContainer.lineFragmentPadding = 0
        input.autocapitalizationType = .sentences
        input.markedTextStyle = [.foregroundColor: UIColor.clear, .backgroundColor: UIColor.clear]
        input.accessibilityLabel = Strings.textBox
        grip.addSubview(input)
        grip.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped(_:))))
        grip.addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(panned(_:))))
    }

    var isEditing: Bool { open != nil }

    /// A touch on the box typed in: its own (the caret, a selection).
    func owns(_ v: UIView) -> Bool { open != nil && v.isDescendant(of: grip) }

    // MARK: Opening and keeping

    /// A new box on `page`: the caret at page point `p`, growing with its text, or (with `toX`)
    /// wrapping at the width dragged to there.
    func begin(page: Int, at p: CGPoint, toX: CGFloat?) {
        guard end() else { return }
        session.surface?.endTextEdit()
        let size = session.textBoxSize
        let st = (session.colours[.textBox] ?? .black).style(.textBox)
        // The caret's middle where the page was tapped.
        let y = max(0, p.y - Self.pad - size * 0.6)
        let x0 = (toX.map { min(p.x, $0) } ?? p.x) - Self.pad
        let x1 = toX.map { max(p.x, $0) + Self.pad } ?? p.x + size
        let rect = CGRect(x: max(0, x0), y: y, width: max(x1 - max(0, x0), size), height: size * 1.2 + 2 * Self.pad)
        show(Open(page: page, id: nil, rect: rect, size: size, color: (st.red, st.green, st.blue), grows: toX == nil, was: nil, at: nil), text: "")
    }

    /// Type in text box `a` of `page` again, the caret at page point `p` (nil: its end).
    func begin(editing a: DocumentEdit.Annotation, page: Int, at p: CGPoint?) {
        guard end() else { return }
        session.surface?.endTextEdit()
        let id = a.id
        session.editing?.run({ $0.annotPlace(page: page, id: id) }) { [weak self] r in
            guard let self else { return }
            let index = (try? r.get()) ?? nil
            let c = (a.style.red, a.style.green, a.style.blue), size = CGFloat(a.style.width)
            self.show(Open(page: page, id: id, rect: a.rect, size: size, color: c, grows: false, was: Was(text: a.text, rect: a.rect, size: size, color: c, index: index), at: p), text: a.text)
        }
    }

    private func show(_ o: Open, text: String) {
        open = o
        set = nil
        zoomed = false
        zooming = false
        glyphs.contents = nil
        host.addOverPages(canvas)
        host.addOverPages(grip)
        input.text = text
        input.selectedRange = NSRange(location: (text as NSString).length, length: 0)
        session.textBox = TextBoxState(size: o.size, color: o.color)
        place()
        input.becomeFirstResponder()
        recolour(o)
        bringIntoView()
    }

    /// Keeps what was typed: a new box made, the box changed, or (left empty) taken away; one
    /// edit. The box is picked after; drawn on, as typed, until the page's tiles show it. False,
    /// and the box stays open saying why, when what's typed can't be set.
    @discardableResult
    func end() -> Bool {
        guard let o = open else { return true }
        input.unmarkText()
        let text = (input.text ?? "").replacingOccurrences(of: "\\s+$", with: "", options: .regularExpression)
        // Checked now, not by the last setting (it may not be back yet): a layout, no drawing.
        if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty,
           TextBoxSet.make(text: text, rect: layoutRect(o), size: o.size, color: o.color, scale: 0) == nil {
            refuse(Strings.textUnsupported)
            if !input.isFirstResponder { input.becomeFirstResponder() }
            Feedback.notify(.warning)
            return false
        }
        let shown = set
        let kept = snapshot()
        close()
        let page = o.page, rect = layoutRect(o), grows = o.grows, size = o.size, c = o.color
        if text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty {
            kept.removeFromSuperview()
            guard let id = o.id else { return true }
            session.edit({ try $0.delete(page: page, ids: [id]) }) { [weak self] _ in self?.host.annotationChanged() }
            return true
        }
        if let w = o.was, w.text == text, w.size == size, w.color == c {
            kept.removeFromSuperview()
            return true
        }
        if shown?.text == text { leaving.append((page, nil, kept)) } else { kept.removeFromSuperview() }
        let style = DocumentEdit.Style(red: c.0, green: c.1, blue: c.2, opacity: 1, width: Float(size))
        let id = o.id
        session.edit({ e in
            let r = TextBoxSet.make(text: text, rect: rect, size: size, color: c, scale: 0)?.fitted(rect, grows: grows, size: size) ?? rect
            if let id { return try e.setTextBox(page: page, id: id, rect: r, text: text, style: style) }
            return try e.addTextBox(page: page, rect: r, text: text, style: style)
        }) { [weak self] r in
            guard let self else { return }
            let i = self.leaving.firstIndex { $0.view === kept }
            switch r {
            case .success:
                if let i { self.leaving[i].until = self.session.revision(of: page) }
                self.host.settleNow(page)
                if let id { self.host.pickAnnotation(page: page, id: id) } else { self.host.pickNewest(page: page, kind: .textBox) }
            case .failure(is ReaderSession.RestoredFirst):
                if let i { self.leaving.remove(at: i).view.removeFromSuperview() }
            case let .failure(e):
                if let i { self.leaving.remove(at: i).view.removeFromSuperview() }
                let unsupported = (e as? DocumentEdit.Failure)?.status == READER_STATUS_UNSUPPORTED
                // Open again with what was typed, saying why under it; with another box open by
                // now, in the error pill.
                guard self.open == nil else { return self.session.fail(Strings.couldntKeepTextBox, about: unsupported ? Strings.textUnsupported : Strings.asItWas, error: e) }
                self.show(o, text: text)
                self.refuse(unsupported ? Strings.textUnsupported : Strings.couldntKeepTextBox)
            }
        }
        return true
    }

    /// Why what's typed can't be set (nil: it can), said in the bar, the box outlined in the
    /// danger colour for the paper.
    private func refuse(_ problem: String?) {
        if session.textBox?.problem != problem { session.textBox?.problem = problem }
        let accent = host.pageTheme.isDark ? Palette.darkPageAccent : Palette.handle
        border.strokeColor = (problem == nil ? accent : UIColor(resource: .danger).resolvedColor(with: UITraitCollection(userInterfaceStyle: host.pageTheme.isDark ? .dark : .light))).cgColor
    }

    /// The box typed in closed without keeping what's typed (its error's Close): a new one isn't
    /// made; one there stays as it was.
    func cancel() {
        guard open != nil else { return }
        close()
    }

    /// Takes the box typed in away (its bar's Delete): a new one isn't made, one there goes.
    func discard() {
        guard let o = open else { return }
        close()
        guard let id = o.id else { return }
        let page = o.page
        session.edit({ try $0.delete(page: page, ids: [id]) }) { [weak self] _ in self?.host.annotationChanged() }
    }

    /// A size or a colour from the bar for the box typed in, which keeps the keys.
    func restyle(size: CGFloat? = nil, color: (Float, Float, Float)? = nil) {
        guard var o = open else { return }
        if let size { o.size = size; session.textBoxSize = size }
        if let color { o.color = color }
        open = o
        session.textBox?.size = o.size
        session.textBox?.color = o.color
        setBox()
    }

    private func close() {
        open = nil
        underRender?.cancel()
        underRender = nil
        set = nil
        asked += 1
        input.unmarkText()
        input.resignFirstResponder()
        canvas.removeFromSuperview()
        grip.removeFromSuperview()
        session.textBox = nil
    }

    /// The box as it's drawn now (the page under it, its glyphs), to stay until its tiles land.
    private func snapshot() -> UIView {
        let v = UIView()
        v.isUserInteractionEnabled = false
        v.layer.anchorPoint = .zero
        for l in [under, glyphs] where l.contents != nil {
            let c = CALayer()
            c.anchorPoint = .zero
            c.frame = l.frame
            c.contents = l.contents
            c.backgroundColor = l.backgroundColor
            v.layer.addSublayer(c)
        }
        v.bounds = canvas.bounds
        v.transform = canvas.transform
        v.layer.position = canvas.layer.position
        host.addOverPages(v)
        return v
    }

    /// Page `page`'s tiles of `revision` are in: the boxes kept that they show go.
    func settled(page: Int, revision: Int) {
        leaving.removeAll { e in
            guard e.page == page, let u = e.until, u <= revision else { return false }
            e.view.removeFromSuperview()
            return true
        }
    }

    // MARK: Setting and drawing

    /// The rectangle the box's text is laid out in: a growing box has the room to the page's edge.
    private func layoutRect(_ o: Open) -> CGRect {
        guard o.grows else { return o.rect }
        let pw = session.sizes.indices.contains(o.page) ? session.sizes[o.page].width : 612
        return CGRect(x: o.rect.minX, y: o.rect.minY, width: max(pw - Self.edge - o.rect.minX, o.size * 2), height: o.rect.height)
    }

    /// View points a page point at the zoom now.
    private func zoom(_ page: Int) -> CGFloat { host.pageScale * host.pageZoom }

    func pageColoursChanged() {
        for e in leaving { e.view.removeFromSuperview() }
        leaving.removeAll()
        if let o = open { recolour(o) }
        if let d = dragged { prepareDrag(d.annotation, page: d.page) }
    }

    private func recolour(_ o: Open) {
        under.contents = nil
        under.backgroundColor = nil
        selection.fillColor = (host.pageTheme.isDark ? Palette.darkPageAccent : Palette.accent).withAlphaComponent(0.25).cgColor
        caret.fillColor = host.pageTheme.inkColor.cgColor
        refuse(session.textBox?.problem)
        drawUnder(o)
        setBox()
    }

    /// The box set again (its text, size, colour or the zoom changed); the newest asked for is drawn.
    private func setBox() {
        guard let o = open else { return }
        asked += 1
        let n = asked, text = input.text ?? "", rect = layoutRect(o), size = o.size, color = host.editorInk(o.color)
        let scale = zoom(o.page) * host.traitCollection.displayScale
        queue.async {
            let s = TextBoxSet.make(text: text, rect: rect, size: size, color: color, scale: scale)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { [weak self] in
                    guard let self, n == self.asked, var o = self.open else { return }
                    // A letter no font has: said till it's fixed, what could be set still drawn.
                    guard let s else { return self.refuse(text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? nil : Strings.textUnsupported) }
                    // Fixed (a keep that failed otherwise still says so, till Done tries again).
                    if self.session.textBox?.problem == Strings.textUnsupported { self.refuse(nil) }
                    // A box its text doesn't wrap in (placed with a tap, or never made narrower) goes on growing.
                    if o.was != nil, self.set == nil, !o.grows, s.wrapsNowhere {
                        o.grows = true
                        self.open = o
                        self.set = s
                        return self.setBox()
                    }
                    let grew = self.set.map { $0.height != s.height || $0.width != s.width } ?? true
                    self.set = s
                    if let at = o.at {
                        o.at = nil
                        self.open = o
                        self.input.selectedRange = NSRange(location: s.index(at: at), length: 0)
                    }
                    self.draw()
                    if grew { self.bringIntoView() }
                }
            }
        }
    }

    /// The page under where the box was, without it, at the zoom now (off the main thread).
    private func drawUnder(_ o: Open) {
        guard let w = o.was, let index = w.index else { return }
        let px = min(zoom(o.page) * host.traitCollection.displayScale, 2048 / max(w.rect.width, w.rect.height, 1))
        let r = w.rect.insetBy(dx: -2, dy: -2)
        let x0 = (max(0, r.minX) * px).rounded(.down), y0 = (max(0, r.minY) * px).rounded(.down)
        let pixels = CGRect(x: x0, y: y0, width: (r.maxX * px).rounded(.up) - x0, height: (r.maxY * px).rounded(.up) - y0)
        let doc = session.pagesDocument, cancel = Cancel(), page = o.page, theme = host.pageTheme
        underRender?.cancel()
        underRender = cancel
        DispatchQueue.global(qos: .userInitiated).async {
            let image = doc.render(page: page, scale: px, rect: pixels, cancel: cancel, hiding: index, theme: theme)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { [weak self] in
                    guard let self, let image, self.underRender === cancel else { return }
                    self.under.contents = image.image
                    self.under.backgroundColor = image.solid
                    self.under.frame = CGRect(x: x0 / px, y: y0 / px, width: pixels.width / px, height: pixels.height / px)
                }
            }
        }
    }

    /// The box's frame as its text is set now (page points).
    private func frame(_ o: Open) -> CGRect { set?.fitted(layoutRect(o), grows: o.grows, size: o.size) ?? o.rect }

    /// The glyphs, frame, selection or caret, and marked text, as typed now.
    private func draw() {
        guard let o = open else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        let k = max(zoom(o.page), 0.01)
        if let s = set, let image = s.image {
            glyphs.contents = image
            glyphs.frame = CGRect(x: s.origin.x, y: s.origin.y, width: CGFloat(image.width) / s.scale, height: CGFloat(image.height) / s.scale)
        }
        let f = frame(o)
        border.lineWidth = 1.5 / k
        border.path = CGPath(roundedRect: f.insetBy(dx: -2 / k, dy: -2 / k), cornerWidth: 2 / k, cornerHeight: 2 / k, transform: nil)
        let sel = CGMutablePath(), marks = CGMutablePath()
        if let s = set, s.text == input.text {
            let r = input.selectedRange
            let a = r.location, z = r.location + r.length
            let marked = input.markedTextRange.map { (input.offset(from: input.beginningOfDocument, to: $0.start), input.offset(from: input.beginningOfDocument, to: $0.end)) }
            let caretLine = s.line(of: a)
            for (i, l) in s.lines.enumerated() {
                if z > a, a <= l.end, z >= l.start {
                    let x0 = s.caretX(i, max(a, l.start)), x1 = s.caretX(i, min(z, l.end))
                    sel.addRect(CGRect(x: x0, y: l.top, width: x1 - x0, height: l.bottom - l.top))
                } else if z == a, i == caretLine, marked == nil {
                    marks.addRect(CGRect(x: s.caretX(i, a) - 0.5 / k, y: l.top, width: 1 / k, height: l.bottom - l.top))
                }
                // An input method's marked text, underlined, as a native field draws it.
                if let (m0, m1) = marked, m1 > m0, m0 <= l.end, m1 >= l.start {
                    let x0 = s.caretX(i, max(m0, l.start)), x1 = s.caretX(i, min(m1, l.end))
                    if x1 > x0 + 1 / k { marks.addRect(CGRect(x: x0, y: l.bottom - 2 / k, width: x1 - x0, height: 1 / k)) }
                }
            }
        }
        selection.path = sel
        caret.path = marks
        let selected = input.selectedRange.length > 0 && input.markedTextRange == nil
        if session.textBox?.selected != selected { session.textBox?.selected = selected }
    }

    /// Over the page as it scrolls and zooms: the canvas in page points, the grip and text view over the box.
    func place() {
        place(canvas, page: open?.page)
        for e in leaving { place(e.view, page: e.page) }
        if let d = dragged { place(d.view, page: d.page) }
        guard let o = open else { return }
        let f = host.rectInScroll(frame(o), page: o.page)
        grip.frame = f.insetBy(dx: -12, dy: -12)
        input.frame = CGRect(x: 12, y: 12, width: f.width, height: f.height)
        let font = UIFont(name: "Helvetica", size: max(o.size * zoom(o.page), 4)) ?? .systemFont(ofSize: max(o.size * zoom(o.page), 4))
        if input.font?.pointSize != font.pointSize { input.font = font }
        draw()
    }

    private func place(_ v: UIView, page: Int?) {
        guard let page, session.sizes.indices.contains(page) else { return }
        let size = session.sizes[page]
        let r = host.rectInScroll(CGRect(origin: .zero, size: size), page: page)
        let rot = host.pageRotation
        let display = PageLayout.rotatedSize(size, rotation: rot)
        let k = r.width / max(display.width, 1)
        let corners: [CGPoint] = [r.origin, CGPoint(x: r.maxX, y: r.minY), CGPoint(x: r.maxX, y: r.maxY), CGPoint(x: r.minX, y: r.maxY)]
        let corner = corners[PageLayout.normalizedRotation(rot) / 90]
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        v.transform = .identity
        v.bounds = CGRect(origin: .zero, size: size)
        v.transform = CGAffineTransform(rotationAngle: CGFloat(rot) * .pi / 180).scaledBy(x: k, y: k)
        v.layer.position = corner
        CATransaction.commit()
    }

    /// The zoom settled: the glyphs and the page under the box drawn again for it.
    func zoomEnded() {
        guard let o = open else { return }
        zooming = false
        setBox()
        drawUnder(o)
        bringIntoView()
    }

    /// The box in view above the keyboard and the bar: zoomed in first (the zoom's own motion), once
    /// a box, where its text would be under 14 points on screen, to 16, as a field is.
    func bringIntoView() {
        guard let o = open, !zooming else { return }
        let scroll = host.scrollView, onScreen = o.size * zoom(o.page)
        if onScreen < 14, !zoomed, scroll.zoomScale < scroll.maximumZoomScale - 0.01 {
            zoomed = true
            zooming = true
            return host.zoom(to: min(scroll.zoomScale * 16 / onScreen, scroll.maximumZoomScale), showing: frame(o), page: o.page)
        }
        host.reveal(frame(o), page: o.page)
    }

    /// Page rectangle of the text from `a` to `b` (a caret at `a` when nil), in `v`'s coordinates.
    fileprivate func rect(_ a: Int, _ b: Int?, in v: UIView) -> CGRect? {
        guard let s = set, let o = open, !s.lines.isEmpty, canvas.superview != nil else { return nil }
        let k = s.line(of: a), l = s.lines[k]
        let x0 = s.caretX(k, a), x1 = b.map { s.caretX(k, min($0, l.end)) } ?? x0
        let r = CGRect(x: x0, y: l.top, width: max(x1 - x0, 1 / max(zoom(o.page), 0.01)), height: l.bottom - l.top)
        return v.convert(r, from: canvas)
    }

    // MARK: Dragging a picked box

    /// A picked text box, ready to be dragged: its text set and the page under it drawn. Dragged,
    /// its text goes with its frame (drawn as the file will draw it) over the page drawn without it
    /// where it was, as the desktop's; by a corner, set again at the width dragged to. Let go, it's
    /// drawn where it went until the page's tiles show it.
    @MainActor
    private final class Dragged {
        let page: Int
        let annotation: DocumentEdit.Annotation
        let view = UIView()
        let under = CALayer()
        let glyphs = CALayer()
        var set: TextBoxSet?
        /// Set at the width a corner drags to, and the rectangle it was set in.
        var sized: (set: TextBoxSet, rect: CGRect)?
        var setting = false
        var wanted: CGRect?
        var shown = false

        init(page: Int, annotation: DocumentEdit.Annotation) {
            self.page = page
            self.annotation = annotation
            view.isUserInteractionEnabled = false
            view.layer.anchorPoint = .zero
            for l in [under, glyphs] {
                l.actions = ["contents": NSNull(), "backgroundColor": NSNull(), "bounds": NSNull(), "position": NSNull()]
                l.anchorPoint = .zero
                view.layer.addSublayer(l)
            }
            view.isHidden = true
        }
    }

    private var dragged: Dragged?

    /// Text box `a` of `page` picked: its text set and the page under it drawn, for a drag.
    func prepareDrag(_ a: DocumentEdit.Annotation, page: Int) {
        cancelDrag()
        guard a.kind == .textBox, !a.text.isEmpty else { return }
        let d = Dragged(page: page, annotation: a)
        dragged = d
        host.addOverPages(d.view)
        place(d.view, page: page)
        let c = host.editorInk((a.style.red, a.style.green, a.style.blue)), size = CGFloat(a.style.width), text = a.text, rect = a.rect
        let scale = zoom(page) * host.traitCollection.displayScale
        queue.async {
            let s = TextBoxSet.make(text: text, rect: rect, size: size, color: c, scale: scale)
            DispatchQueue.main.async { MainActor.assumeIsolated { [weak self] in if self?.dragged === d { d.set = s } } }
        }
        let id = a.id
        session.editing?.run({ $0.annotPlace(page: page, id: id) }) { [weak self] r in
            guard let self, self.dragged === d, case let .success(index?) = r else { return }
            let px = min(self.zoom(page) * self.host.traitCollection.displayScale, 2048 / max(rect.width, rect.height, 1))
            let pr = rect.insetBy(dx: -2, dy: -2)
            let x0 = (max(0, pr.minX) * px).rounded(.down), y0 = (max(0, pr.minY) * px).rounded(.down)
            let pixels = CGRect(x: x0, y: y0, width: (pr.maxX * px).rounded(.up) - x0, height: (pr.maxY * px).rounded(.up) - y0)
            let doc = self.session.pagesDocument, cancel = Cancel(), theme = self.host.pageTheme
            DispatchQueue.global(qos: .userInitiated).async {
                let image = doc.render(page: page, scale: px, rect: pixels, cancel: cancel, hiding: index, theme: theme)
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        guard let image, d.view.superview != nil else { return }
                        d.under.contents = image.image
                        d.under.backgroundColor = image.solid
                        d.under.frame = CGRect(x: x0 / px, y: y0 / px, width: pixels.width / px, height: pixels.height / px)
                    }
                }
            }
        }
    }

    /// The picked box dragged to `r` (moved, or by a corner): its text drawn there, the page under
    /// it where it was. Its height for the frame: as tall as its lines at that width (by a corner).
    @discardableResult
    func drag(to r: CGRect, corner: Bool) -> CGFloat? {
        guard let d = dragged, let s = d.set else { return nil }
        d.view.isHidden = false
        d.shown = true
        if corner, r.width >= CGFloat(d.annotation.style.width) {
            d.wanted = r
            if !d.setting { setSized(d) }
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        if corner, let z = d.sized {
            show(z.set, in: d.glyphs, dx: r.minX - z.rect.minX, dy: r.minY - z.rect.minY)
            return z.set.height
        }
        show(s, in: d.glyphs, dx: r.minX - d.annotation.rect.minX, dy: r.minY - d.annotation.rect.minY)
        return nil
    }

    /// One setting at a time, of the latest width (queued, each move's would fall behind the finger).
    private func setSized(_ d: Dragged) {
        guard let r = d.wanted else { return }
        d.wanted = nil
        d.setting = true
        let a = d.annotation, c = host.editorInk((a.style.red, a.style.green, a.style.blue)), size = CGFloat(a.style.width)
        let scale = zoom(d.page) * host.traitCollection.displayScale
        queue.async {
            let s = TextBoxSet.make(text: a.text, rect: r, size: size, color: c, scale: scale)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { [weak self] in
                    d.setting = false
                    guard let self, self.dragged === d || self.leaving.contains(where: { $0.view === d.view }) else { return }
                    if let s { d.sized = (s, r) }
                    if d.wanted != nil { self.setSized(d) } else if let s, self.dragged !== d { self.show(s, in: d.glyphs, dx: 0, dy: 0) }
                }
            }
        }
    }

    private func show(_ s: TextBoxSet, in l: CALayer, dx: CGFloat, dy: CGFloat) {
        guard let image = s.image else { return }
        l.contents = image
        l.frame = CGRect(x: s.origin.x + dx, y: s.origin.y + dy, width: CGFloat(image.width) / s.scale, height: CGFloat(image.height) / s.scale)
    }

    /// Let go of the picked box at `r`: drawn there until the page's tiles show it (`landed`).
    func dropped(at r: CGRect, corner: Bool) {
        guard let d = dragged, d.shown else { return }
        drag(to: r, corner: corner)
        dragged = nil
        leaving.append((d.page, nil, d.view))
    }

    /// The drop's edit is in (`ok`) or failed: what was dropped goes once the page's tiles show it.
    func landed(page: Int, ok: Bool) {
        guard let i = leaving.lastIndex(where: { $0.page == page && $0.until == nil && $0.view !== canvas }) else { return }
        if ok {
            leaving[i].until = session.revision(of: page)
            host.settleNow(page)
        } else {
            leaving.remove(at: i).view.removeFromSuperview()
        }
    }

    /// The picked box let go of without a drag (unpicked): nothing of it stays drawn.
    func cancelDrag() {
        dragged?.view.removeFromSuperview()
        dragged = nil
    }

    // MARK: Presses and keys

    private func pagePoint(_ g: UIGestureRecognizer) -> CGPoint { g.location(in: canvas) }

    @objc private func tapped(_ g: UITapGestureRecognizer) {
        guard let s = set else { return }
        input.unmarkText()
        input.selectedRange = NSRange(location: s.index(at: pagePoint(g)), length: 0)
        if !input.isFirstResponder { input.becomeFirstResponder() }
        draw()
    }

    @objc private func panned(_ g: UIPanGestureRecognizer) {
        guard let s = set else { return }
        let i = s.index(at: pagePoint(g))
        if g.state == .began {
            input.unmarkText()
            // From where the press began.
            let at = g.location(in: grip), moved = g.translation(in: grip)
            anchor = s.index(at: canvas.convert(CGPoint(x: at.x - moved.x, y: at.y - moved.y), from: grip))
        }
        input.selectedRange = NSRange(location: min(anchor, i), length: abs(i - anchor))
        draw()
    }

    func textViewDidChange(_ textView: UITextView) { setBox() }

    func textViewDidChangeSelection(_ textView: UITextView) { draw() }
}

/// The bar over the keyboard while text in the box typed in is selected, or what's typed can't be
/// set: its colours, its size and Delete, for the box; Done keeps it. Over it, why it can't be
/// kept (the warning circle and its words in the danger colour) and Close, which closes the box
/// without it, until it's fixed (as the paragraph editor's bar says it).
struct TextBoxBar: View {
    let session: ReaderSession
    let state: TextBoxState

    var body: some View {
        VStack(spacing: 8) {
            if let p = state.problem {
                HStack(spacing: 4) {
                    InlineError(p)
                        .padding(.leading, 12)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .accessibilityIdentifier("text-box-problem")
                    Button { session.surface?.textBox.cancel() } label: {
                        Image(systemName: "xmark").frame(width: 44, height: 44).contentShape(.rect)
                    }
                    .foregroundStyle(.primary)
                    .accessibilityLabel(Strings.close)
                    .accessibilityIdentifier("text-box-close")
                }
                .padding(4)
                .surface(in: .capsule)
                .padding(.horizontal, 8)
            }
            bar
        }
    }

    private var bar: some View {
        HStack(spacing: 2) {
            ForEach(Palette.Markup.allCases) { c in
                let st = c.style(.textBox)
                let on = abs(st.red - state.color.0) + abs(st.green - state.color.1) + abs(st.blue - state.color.2) < 0.02
                Button { session.surface?.textBox.restyle(color: (st.red, st.green, st.blue)) } label: {
                    Circle().fill(Color(c.color)).frame(width: 22, height: 22)
                        .overlay(Circle().strokeBorder(on ? Color.primary : Color.secondary.opacity(0.4), lineWidth: on ? 2 : 1))
                        .frame(width: 34, height: 44).contentShape(.rect)
                }
                .accessibilityLabel(c.name)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
            Menu {
                ForEach(TextBoxEditor.sizes, id: \.self) { v in
                    Button { session.surface?.textBox.restyle(size: v) } label: {
                        if abs(v - state.size) < 0.01 { Label("\(Int(v))", systemImage: "checkmark") } else { Text("\(Int(v))") }
                    }
                }
            } label: {
                HStack(spacing: 2) {
                    Image(systemName: "textformat.size")
                    Text("\(Int(state.size))").monospacedDigit()
                }
                .frame(minWidth: 44, minHeight: 44)
            }
            .foregroundStyle(.primary)
            .accessibilityLabel("\(Strings.textSize) \(Int(state.size))")
            Button(role: .destructive) { session.surface?.textBox.discard() } label: {
                Image(systemName: "trash").frame(width: 44, height: 44).contentShape(.rect)
            }
            .accessibilityLabel(Strings.delete)
            Spacer(minLength: 0)
            Button(Strings.done) { session.surface?.textBox.end() }
                .fontWeight(.semibold)
                .foregroundStyle(.primary)
                .frame(minWidth: 44, minHeight: 44)
                .padding(.horizontal, 10)
        }
        .padding(4)
        .surface(in: .capsule)
        .padding(.horizontal, 8)
    }
}
