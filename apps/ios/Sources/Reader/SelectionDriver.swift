import UIKit

/// The selection of the document's text on the page surface: the core's, across pages
/// (`TextSelection`). A long press selects a word and dragging extends it, a pointer's click and
/// drag selects from a caret, the handles at its ends move them, and dragging near the top or
/// bottom scrolls the pages along. While Highlight is on, a one-finger drag selects from a caret
/// and highlights what it went over. The edit menu over it marks it, changes its line's text in
/// place (Edit text), adds a note beside it, copies, looks up and shares it. Its calls
/// read the pages' text, so they run on one queue off the main thread, only the latest of a drag
/// waiting: the highlight follows the finger without the main thread waiting on the core.
@MainActor
final class SelectionDriver: NSObject, @preconcurrency UIEditMenuInteractionDelegate {
    private unowned let host: ReaderController
    private var selection: TextSelection?
    private let queue = DispatchQueue(label: "selection", qos: .userInteractive)
    private var pending: (@Sendable (TextSelection) -> Void)?
    private var running = false
    /// The highlight on the pages in view, page points, by page.
    private(set) var rects: [Int: [CGRect]] = [:]
    private(set) var span: TextSelection.Span?
    var isActive: Bool { span != nil }
    private var menuWhenSettled = false
    /// Highlight's drag ended: what it selected is highlighted once the selection has caught up.
    private var markWhenSettled = false
    private let highlightDrag = UIPanGestureRecognizer()
    private var menu: UIEditMenuInteraction!
    private let handles = [SelectionHandle(end: .start), SelectionHandle(end: .end)]

    private enum Drag {
        case extend
        case move(TextSelection.End)
    }

    private var drag: Drag?
    /// A handle's drag: the end that stays.
    private var fixed: TextSelection.Caret?
    /// Where the finger is, in the host's view; for a handle, where its caret is under the finger.
    private var finger: CGPoint = .zero
    private var grab: CGPoint = .zero
    private var autoScroll: CADisplayLink?
    private var autoSpeed: CGFloat = 0
    /// The system's loupe over the text under the finger, while a handle or a long press drags.
    private var loupe: UITextLoupeSession?

    init(host: ReaderController, document: PdfDocument) {
        self.host = host
        selection = document.makeSelection()
        super.init()
    }

    /// Pages moved: let go, and select in `document` from now on.
    func reset(document: PdfDocument) {
        endLoupe()
        clear()
        selection = document.makeSelection()
    }

    /// Adds the gestures, the handles and the edit menu to the surface.
    func install(in view: UIView, scroll: UIScrollView) {
        let press = UILongPressGestureRecognizer(target: self, action: #selector(press(_:)))
        press.minimumPressDuration = 0.35
        scroll.addGestureRecognizer(press)
        // A trackpad's or mouse's click and drag selects; its two-finger scroll still scrolls (scroll
        // events aren't touches).
        let pointer = UIPanGestureRecognizer(target: self, action: #selector(pointerDrag(_:)))
        pointer.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.indirectPointer.rawValue)]
        scroll.addGestureRecognizer(pointer)
        // Fingers scroll; the Pencil draws (MarkupDriver).
        scroll.panGestureRecognizer.allowedTouchTypes = [NSNumber(value: UITouch.TouchType.direct.rawValue)]
        highlightDrag.addTarget(self, action: #selector(highlightDragged(_:)))
        highlightDrag.maximumNumberOfTouches = 1
        highlightDrag.allowedTouchTypes = [UITouch.TouchType.direct, .pencil].map { NSNumber(value: $0.rawValue) }
        highlightDrag.isEnabled = false
        scroll.addGestureRecognizer(highlightDrag)
        setPageTheme(host.pageTheme)
        for h in handles {
            h.isHidden = true
            h.addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(handleDrag(_:))))
            view.addSubview(h)
        }
        menu = UIEditMenuInteraction(delegate: self)
        scroll.addInteraction(menu)
    }

    func setPageTheme(_ theme: PageTheme) {
        for h in handles { h.pageTheme = theme }
    }

    // MARK: Work

    private func perform(_ op: @escaping @Sendable (TextSelection) -> Void) {
        guard selection != nil else { return }
        pending = op
        runNext()
    }

    private func runNext() {
        guard !running, let op = pending, let selection else { return }
        pending = nil
        running = true
        let pages = host.shownPages
        queue.async {
            op(selection)
            let span = selection.span
            let rects = span == nil ? [:] : selection.rects(pages: pages)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.running = false
                    self.span = span
                    self.rects = rects
                    // Dragged past the other end: the finger holds the end that was the other.
                    if case .move = self.drag, let fixed = self.fixed, let span {
                        self.drag = .move(span.start == fixed ? .end : .start)
                    }
                    self.host.selectionChanged()
                    self.placeHandles()
                    if self.pending == nil, self.markWhenSettled {
                        self.markWhenSettled = false
                        self.menuWhenSettled = false
                        if self.isActive { self.mark(.highlight) }
                    }
                    if self.pending == nil, self.menuWhenSettled {
                        self.menuWhenSettled = false
                        if self.isActive { self.showMenu() }
                    }
                    self.runNext()
                }
            }
        }
    }

    /// Pages came into view: their part of the highlight.
    func refresh() {
        if isActive { perform { _ in } }
    }

    func clear() {
        guard isActive else { return }
        hideMenu()
        perform { $0.clear() }
    }

    func selectAll() {
        menuWhenSettled = true
        perform { $0.all() }
    }

    /// The selected text, read off the main thread.
    private func withText(_ then: @escaping @MainActor (String) -> Void) {
        guard let selection, isActive else { return }
        queue.async {
            guard let t = selection.text(), !t.isEmpty else { return }
            DispatchQueue.main.async { MainActor.assumeIsolated { then(t) } }
        }
    }

    func copyText() { withText { UIPasteboard.general.string = $0 } }

    private func lookUp() {
        withText { [weak self] t in self?.host.present(UIReferenceLibraryViewController(term: t), animated: true) }
    }

    private func share() {
        withText { [weak self] t in
            guard let self else { return }
            let vc = UIActivityViewController(activityItems: [t], applicationActivities: nil)
            vc.popoverPresentationController?.sourceView = self.host.view
            vc.popoverPresentationController?.sourceRect = CGRect(origin: self.menuPoint, size: .zero)
            self.host.present(vc, animated: true)
        }
    }

    // MARK: Gestures

    @objc private func press(_ g: UILongPressGestureRecognizer) {
        track(g, starting: .word)
    }

    @objc private func pointerDrag(_ g: UIPanGestureRecognizer) {
        track(g, starting: .character)
    }

    /// Highlight on or off: its drag takes one finger (two scroll).
    func setHighlighting(_ on: Bool) {
        highlightDrag.isEnabled = on
        if on { clear() }
    }

    @objc private func highlightDragged(_ g: UIPanGestureRecognizer) {
        track(g, starting: .character)
        if g.state == .ended { markWhenSettled = true }
    }

    /// Marks the selection now, if there is one.
    func markNow(_ kind: DocumentEdit.Kind) -> Bool {
        guard host.session.isEditable, isActive else { return false }
        mark(kind)
        return true
    }

    private func track(_ g: UIGestureRecognizer, starting: TextSelection.Granularity) {
        finger = g.location(in: host.view)
        grab = .zero
        switch g.state {
        case .began:
            hideMenu()
            // A drag starts where the finger went down, not where it's moved to by now.
            var from = finger
            if let pan = g as? UIPanGestureRecognizer {
                let t = pan.translation(in: host.view)
                from = CGPoint(x: finger.x - t.x, y: finger.y - t.y)
            }
            guard let (page, point) = host.pagePoint(nearest: from) else { return }
            drag = .extend
            perform { $0.start(page: page, at: point, by: starting) }
            // A finger's long press, as in a text view; not a pointer's drag or Highlight's stroke.
            if g is UILongPressGestureRecognizer { loupe = UITextLoupeSession.begin(at: finger, fromSelectionWidgetView: nil, in: host.view) }
            if g is UIPanGestureRecognizer { follow() }
        case .changed:
            follow()
        default:
            endDrag()
        }
    }

    @objc private func handleDrag(_ g: UIPanGestureRecognizer) {
        guard let h = g.view as? SelectionHandle else { return }
        finger = g.location(in: host.view)
        switch g.state {
        case .began:
            hideMenu()
            drag = .move(h.end)
            fixed = h.end == .start ? span?.end : span?.start
            grab = CGPoint(x: h.caret.x - finger.x, y: h.caret.y - finger.y)
            // No widget view: that's for the system's own handles, which it animates the loupe out of.
            loupe = UITextLoupeSession.begin(at: h.caret, fromSelectionWidgetView: nil, in: host.view)
        case .changed:
            follow()
        default:
            endDrag()
        }
    }

    /// The selection's moving end to where the finger is, and the pages scrolled along near an edge.
    private func follow() {
        guard let drag, let (page, point) = host.pagePoint(nearest: CGPoint(x: finger.x + grab.x, y: finger.y + grab.y)) else { return }
        switch drag {
        case .extend: perform { $0.extend(page: page, to: point) }
        case .move: moveEnd(page: page, to: point)
        }
        moveLoupe()
        updateAutoScroll()
    }

    /// The loupe along with the finger, as a text view's: a handle's stays on its caret, a long
    /// press's follows the finger, given the caret of the end nearer it (it extends either way).
    private func moveLoupe() {
        guard let loupe, let drag else { return }
        let shown = handles.filter { !$0.isHidden }
        switch drag {
        case let .move(end):
            let caret = shown.first { $0.end == end }?.caretRect
            loupe.move(to: finger, withCaretRect: caret ?? .null, trackingCaret: caret != nil)
        case .extend:
            let caret = shown.min { hypot($0.caret.x - finger.x, $0.caret.y - finger.y) < hypot($1.caret.x - finger.x, $1.caret.y - finger.y) }?.caretRect
            loupe.move(to: finger, withCaretRect: caret ?? .null, trackingCaret: false)
        }
    }

    private func endLoupe() {
        loupe?.invalidate()
        loupe = nil
    }

    private func endDrag() {
        drag = nil
        fixed = nil
        endLoupe()
        stopAutoScroll()
        if host.session.highlighting { return }
        if running || pending != nil { menuWhenSettled = true } else if isActive { showMenu() }
    }

    // MARK: Scrolling along

    /// Within 44 points of the bars, the pages scroll, faster the deeper the finger is.
    private func updateAutoScroll() {
        let inset = host.scrollView.adjustedContentInset, height = host.view.bounds.height
        let top = inset.top + 44, bottom = height - inset.bottom - 44
        let depth = finger.y < top ? finger.y - top : finger.y > bottom ? finger.y - bottom : 0
        guard depth != 0 else { return stopAutoScroll() }
        autoSpeed = max(-20, min(20, depth / 3))
        if autoScroll == nil {
            let l = CADisplayLink(target: self, selector: #selector(tick))
            l.add(to: .main, forMode: .common)
            autoScroll = l
        }
    }

    @objc private func tick() {
        host.scroll(by: autoSpeed)
        guard let drag, let (page, point) = host.pagePoint(nearest: CGPoint(x: finger.x + grab.x, y: finger.y + grab.y)) else { return }
        switch drag {
        case .extend: perform { $0.extend(page: page, to: point) }
        case .move: moveEnd(page: page, to: point)
        }
    }

    /// The dragged handle's end to `point`, the other staying; past it, they swap.
    private func moveEnd(page: Int, to point: CGPoint) {
        guard let fixed else { return }
        perform { $0.move(keeping: fixed, page: page, to: point) }
    }

    private func stopAutoScroll() {
        autoScroll?.invalidate()
        autoScroll = nil
    }

    // MARK: Handles and menu

    /// The handles at the selection's ends, where those ends are in view.
    func placeHandles() {
        let ends: [Int: CGRect?] = [
            0: span.flatMap { s in rects[s.startPage]?.first.map { host.rectInView($0, page: s.startPage) } },
            1: span.flatMap { s in rects[s.endPage]?.last.map { host.rectInView($0, page: s.endPage) } },
        ]
        for (i, h) in handles.enumerated() {
            if let r = ends[i] ?? nil, let span {
                h.place(line: r, rtl: i == 0 ? span.startRTL : span.endRTL, rotation: host.pageRotation)
                h.isHidden = false
            } else {
                h.isHidden = true
            }
        }
        // The selection caught up with the finger: the loupe onto the line it reached.
        moveLoupe()
    }

    /// Over the selection's first line in view, else the middle of the view.
    private var menuPoint: CGPoint {
        if let s = span, let page = (s.startPage...s.endPage).first(where: { rects[$0]?.isEmpty == false }), let r = rects[page]?.first {
            let v = host.rectInView(r, page: page)
            return CGPoint(x: v.midX, y: v.minY)
        }
        return CGPoint(x: host.view.bounds.midX, y: host.view.bounds.midY)
    }

    func showMenu() {
        menu.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: host.scrollView.convert(menuPoint, from: host.view)))
    }

    func hideMenu() { menu?.dismissMenu() }

    /// Edit text: the paragraph or line where the selection starts, changed in place. The selection
    /// stays while it opens, and goes as it shows (no frame with neither).
    @discardableResult
    func editText() -> Bool {
        guard let s = span, let r = rects[s.startPage]?.first else { return false }
        hideMenu()
        host.editText(page: s.startPage, area: r) { [weak self] in self?.clear() }
        return true
    }

    /// A note beside the selection's first line, its text typed next.
    /// Add note: one highlight that carries the note, its bubble open for the words (as the desktop).
    private func note() {
        guard let selection, isActive else { return }
        hideMenu()
        host.addNote(selection) { [weak self] in self?.clear() }
    }

    /// Marks the selected text (highlight, underline, strike-through), then lets the selection go.
    private func mark(_ kind: DocumentEdit.Kind) {
        guard let selection, isActive else { return }
        hideMenu()
        host.mark(selection, kind) { [weak self] in self?.clear() }
    }

    /// A colour's swatch for a menu.
    private static func swatch(_ c: UIColor) -> UIImage {
        UIGraphicsImageRenderer(size: CGSize(width: 20, height: 20)).image { ctx in
            c.setFill()
            ctx.cgContext.fillEllipse(in: CGRect(x: 1, y: 1, width: 18, height: 18))
        }.withRenderingMode(.alwaysOriginal)
    }

    func editMenuInteraction(_ interaction: UIEditMenuInteraction, menuFor configuration: UIEditMenuConfiguration, suggestedActions: [UIMenuElement]) -> UIMenu? {
        var items: [UIMenuElement] = []
        if host.session.isEditable {
            items += [
                UIAction(title: Strings.highlight, image: UIImage(systemName: "highlighter")) { [weak self] _ in self?.mark(.highlight) },
                // Beside Highlight, as the desktop's: a highlight carrying a note.
                UIAction(title: Strings.addNote, image: UIImage(systemName: "text.bubble")) { [weak self] _ in self?.note() },
                UIAction(title: Strings.underline, image: UIImage(systemName: "underline")) { [weak self] _ in self?.mark(.underline) },
                UIAction(title: Strings.strike, image: UIImage(systemName: "strikethrough")) { [weak self] _ in self?.mark(.strike) },
                UIAction(title: Strings.editText, image: UIImage(systemName: "character.cursor.ibeam")) { [weak self] _ in self?.editText() },
            ]
        }
        items.append(UIAction(title: Strings.copy, image: UIImage(systemName: "doc.on.doc")) { [weak self] _ in self?.copyText() })
        if host.session.isEditable {
            items.append(UIMenu(title: Strings.colour, image: UIImage(systemName: "paintpalette"), children: Palette.Markup.allCases.map { c in
                UIAction(title: c.name, image: Self.swatch(c.color), state: host.session.marksColour == c ? .on : .off) { [weak self] _ in
                    self?.host.session.marksColour = c
                    self?.showMenu()
                }
            }))
        }
        items += [
            UIAction(title: Strings.lookUp, image: UIImage(systemName: "character.book.closed")) { [weak self] _ in self?.lookUp() },
            UIAction(title: Strings.share, image: UIImage(systemName: "square.and.arrow.up")) { [weak self] _ in self?.share() },
            UIAction(title: Strings.selectAll, image: UIImage(systemName: "checkmark.circle")) { [weak self] _ in self?.selectAll() },
        ]
        return UIMenu(children: items)
    }
}

/// A selection's end, as the system draws them: a bar the line's height in the selection's
/// colour, with a knob above the start or below the end, in a 44-point square to grab.
final class SelectionHandle: UIView {
    let end: TextSelection.End
    private let bar = UIView()
    private let knob = UIView()
    /// The caret's middle, in the superview (a drag keeps it under the same part of the finger).
    private(set) var caret: CGPoint = .zero
    /// The caret, the line's height, in the superview.
    private(set) var caretRect: CGRect = .zero
    private static let knobSize: CGFloat = 10

    var pageTheme: PageTheme = .original {
        didSet { recolour() }
    }

    private func recolour() {
        let colour = pageTheme.isDark ? Palette.darkPageAccent : Palette.handle
        bar.backgroundColor = colour
        knob.backgroundColor = colour
    }

    init(end: TextSelection.End) {
        self.end = end
        super.init(frame: .zero)
        ThemeColor.observe(self) { [unowned self] in recolour() }
        knob.layer.cornerRadius = Self.knobSize / 2
        addSubview(bar)
        addSubview(knob)
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { fatalError() }

    /// At the selection's first line (start) or last (end), `line` in the superview: at its left
    /// (start) or right (end), the other side where the line reads right to left (`rtl`); turned
    /// with the view (`rotation`, clockwise), so the bar and knob follow the rotated line.
    func place(line: CGRect, rtl: Bool, rotation: Int) {
        let rot = PageLayout.normalizedRotation(rotation)
        let swaps = PageLayout.swapsAxes(rot)
        let k = Self.knobSize
        // This end is on the page's leading x side (the start of an LTR line, the end of an RTL one).
        let leading = (end == .start) != rtl
        // The display direction of page +y (the line's thickness axis).
        let unit = CGSize(width: 1, height: 1)
        let origin = PageLayout.pageToDisplay(.zero, size: unit, rotation: rot)
        let down = PageLayout.pageToDisplay(CGPoint(x: 0, y: 1), size: unit, rotation: rot)
        let dy = CGPoint(x: down.x - origin.x, y: down.y - origin.y)
        // The knob sits beyond the line toward page -y at the start and page +y at the end.
        let knobSign = (end == .start ? -1 : 1)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        if swaps {
            let y = leading != (rot == 270) ? line.minY : line.maxY
            caret = CGPoint(x: line.midX, y: y)
            caretRect = CGRect(x: line.minX, y: y - 1, width: line.width, height: 2)
            frame = CGRect(x: line.minX - 22, y: y - 22, width: line.width + 44, height: 44)
            bar.frame = CGRect(x: 22, y: 21, width: line.width, height: 2)
            let right = CGFloat(knobSign) * dy.x > 0
            knob.frame = CGRect(x: right ? 22 + line.width - 1 : 22 - k + 1, y: 22 - k / 2, width: k, height: k)
        } else {
            let x = leading != (rot == 180) ? line.minX : line.maxX
            caret = CGPoint(x: x, y: line.midY)
            caretRect = CGRect(x: x - 1, y: line.minY, width: 2, height: line.height)
            frame = CGRect(x: x - 22, y: line.minY - 22, width: 44, height: line.height + 44)
            bar.frame = CGRect(x: 21, y: 22, width: 2, height: line.height)
            let below = CGFloat(knobSign) * dy.y > 0
            knob.frame = CGRect(x: 22 - k / 2, y: below ? 22 + line.height - 1 : 22 - k + 1, width: k, height: k)
        }
        CATransaction.commit()
    }
}