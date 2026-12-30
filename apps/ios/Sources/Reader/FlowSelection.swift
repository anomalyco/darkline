import ReaderFFI
import UIKit



/// A text's layout for reading mode's selection and drawing (TextKit 1, as the flow's text views
/// lay out): at a width, no padding, its glyphs where a text view of that width draws them.
final class TextLayout {
    let storage: NSTextStorage
    let manager = NSLayoutManager()
    let container: NSTextContainer
    var length: Int { storage.length }

    init(_ text: NSAttributedString, width: CGFloat) {
        storage = NSTextStorage(attributedString: text)
        container = NSTextContainer(size: CGSize(width: max(width, 1), height: .greatestFiniteMagnitude))
        container.lineFragmentPadding = 0
        manager.addTextContainer(container)
        storage.addLayoutManager(manager)
        manager.ensureLayout(for: container)
    }

    var height: CGFloat { ceil(manager.usedRect(for: container).height) }

    /// The caret before character `i` (after the last at the end), a line tall.
    func caret(_ i: Int) -> CGRect {
        let n = length
        guard n > 0 else {
            let h = (storage.length > 0 ? storage.attribute(.font, at: 0, effectiveRange: nil) as? UIFont : nil)?.lineHeight ?? 17
            return CGRect(x: 0, y: 0, width: 2, height: h)
        }
        if i < n {
            let g = manager.glyphIndexForCharacter(at: i)
            let line = manager.lineFragmentRect(forGlyphAt: g, effectiveRange: nil)
            let x = line.minX + manager.location(forGlyphAt: g).x
            return CGRect(x: x - 1, y: line.minY, width: 2, height: line.height)
        }
        let g = manager.glyphIndexForCharacter(at: n - 1)
        let line = manager.lineFragmentRect(forGlyphAt: g, effectiveRange: nil)
        let last = manager.boundingRect(forGlyphRange: NSRange(location: g, length: 1), in: container)
        return CGRect(x: last.maxX - 1, y: line.minY, width: 2, height: line.height)
    }

    /// The boxes a range of characters covers, a line each.
    func rects(_ r: NSRange) -> [CGRect] {
        guard r.length > 0, r.location < length else { return [] }
        let r = NSRange(location: r.location, length: min(r.length, length - r.location))
        let g = manager.glyphRange(forCharacterRange: r, actualCharacterRange: nil)
        var out: [CGRect] = []
        manager.enumerateEnclosingRects(forGlyphRange: g, withinSelectedGlyphRange: g, in: container) { rect, _ in out.append(rect) }
        return out
    }

    /// The caret position nearest `p`.
    func index(at p: CGPoint) -> Int {
        guard length > 0 else { return 0 }
        let used = manager.usedRect(for: container)
        if p.y < used.minY { return 0 }
        if p.y > used.maxY { return length }
        var f: CGFloat = 0
        let i = manager.characterIndex(for: p, in: container, fractionOfDistanceBetweenInsertionPoints: &f)
        return min(f > 0.5 ? i + 1 : i, length)
    }

    /// The character drawn under `p` (with `slack` points round small glyphs), if there's one:
    /// not merely the nearest, so a tap opens the footnote mark it's on, not the next.
    func character(at p: CGPoint, slack: CGFloat = 4) -> Int? {
        guard length > 0 else { return nil }
        var f: CGFloat = 0
        let g = manager.glyphIndex(for: p, in: container, fractionOfDistanceThroughGlyph: &f)
        let box = manager.boundingRect(forGlyphRange: NSRange(location: g, length: 1), in: container)
        guard box.insetBy(dx: -slack, dy: -slack).contains(p) else { return nil }
        return manager.characterIndexForGlyph(at: g)
    }

    func draw(at origin: CGPoint) {
        let g = manager.glyphRange(for: container)
        manager.drawBackground(forGlyphRange: g, at: origin)
        manager.drawGlyphs(forGlyphRange: g, at: origin)
    }
}

/// Text drawn from its layout (a table's cell, a tile's caption), where the selection measures it.
final class CellText: UIView {
    private(set) var layout: TextLayout?

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        isOpaque = false
        contentMode = .redraw
        isUserInteractionEnabled = false
        isAccessibilityElement = true
        accessibilityTraits = .staticText
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(_ text: NSAttributedString, width: CGFloat) {
        layout = TextLayout(text, width: width)
        accessibilityLabel = text.string
        setNeedsDisplay()
    }

    override func draw(_ rect: CGRect) { layout?.draw(at: .zero) }
}

/// A text the flow's selection runs through, in reading order: a block's text, a table cell's, a
/// tile's caption. `frame`: its text's box in the table's content; `pieces`: its ranges as the
/// core's pieces (reader.h's ReaderFlowPlace), each its start, length and index; `block`: the
/// window it was flowed in and its index there.
struct SelectionUnit {
    let key: String
    let text: NSAttributedString
    let frame: CGRect
    let pieces: [(start: Int, length: Int, piece: Int)]
    let block: (first: Int, count: Int, index: Int)
}

/// What the flow's table asks of the flow for its selection.
@MainActor protocol FlowSelectionSource: AnyObject {
    /// The texts on the rows flowed, in reading order.
    func selectionUnits() -> [SelectionUnit]
    /// Copy, from one place to another (both with page_count 0: the whole document).
    func copyText(from: ReaderFlowPlace, to: ReaderFlowPlace)
    /// A link tapped in the text (a footnote mark, a page, a web address); `rect` its box.
    func open(link: URL, at rect: CGRect)
}

final class FlowPosition: UITextPosition {
    let unit: String
    let offset: Int

    init(_ unit: String, _ offset: Int) {
        self.unit = unit
        self.offset = offset
    }
}

final class FlowRange: UITextRange {
    let from: FlowPosition, to: FlowPosition

    init(_ from: FlowPosition, _ to: FlowPosition) {
        self.from = from
        self.to = to
    }

    override var start: UITextPosition { from }
    override var end: UITextPosition { to }
    override var isEmpty: Bool { from.unit == to.unit && from.offset == to.offset }
}

private final class FlowSelectionRect: UITextSelectionRect {
    private let box: CGRect, first: Bool, last: Bool

    init(_ box: CGRect, start: Bool, end: Bool) {
        self.box = box
        first = start
        last = end
    }

    override var rect: CGRect { box }
    override var writingDirection: NSWritingDirection { .natural }
    override var containsStart: Bool { first }
    override var containsEnd: Bool { last }
    override var isVertical: Bool { false }
}

/// Reading mode's table: its rows, and over them the layer its text is selected on, as one.
final class FlowTable: UITableView {
    let text = FlowTextLayer()

    var source: (any FlowSelectionSource)? {
        get { text.source }
        set { text.source = newValue }
    }

    override init(frame: CGRect, style: UITableView.Style) {
        super.init(frame: frame, style: style)
        text.table = self
        addSubview(text)
        // Up and down once a sideways drag (a wide table's) has been ruled out: at once.
        panGestureRecognizer.require(toFail: text.sideways)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The rows changed: the selection's texts found again.
    func textChanged() { text.textChanged() }

    // The layer as tall as the rows, in front of them (rows come and go behind it).
    override func layoutSubviews() {
        super.layoutSubviews()
        let frame = CGRect(x: 0, y: 0, width: bounds.width, height: max(contentSize.height, bounds.height))
        if text.frame != frame { text.frame = frame }
        if subviews.last !== text { bringSubviewToFront(text) }
    }

    override func reloadData() {
        super.reloadData()
        textChanged()
    }

    override func insertRows(at indexPaths: [IndexPath], with animation: UITableView.RowAnimation) {
        super.insertRows(at: indexPaths, with: animation)
        textChanged()
    }

    override func deleteRows(at indexPaths: [IndexPath], with animation: UITableView.RowAnimation) {
        super.deleteRows(at: indexPaths, with: animation)
        textChanged()
    }

    override func reloadRows(at indexPaths: [IndexPath], with animation: UITableView.RowAnimation) {
        super.reloadRows(at: indexPaths, with: animation)
        textChanged()
    }

    /// The table of cells under `p` that scrolls sideways, if there's one.
    func sidewaysGrid(at p: CGPoint) -> TableGrid? {
        for c in visibleCells where c.frame.contains(p) {
            var up = c.hitTest(convert(p, to: c), with: nil)
            while let w = up, w !== c {
                if let g = w as? TableGrid { return g.isScrollEnabled ? g : nil }
                up = w.superview
            }
        }
        return nil
    }

    /// Whether a touch at `p` is a row's own: a control, a view with its gestures (a figure, a
    /// tile), a table of cells scrolled sideways.
    func ownsTouch(at p: CGPoint, with event: UIEvent?) -> Bool {
        for c in visibleCells where c.frame.contains(p) {
            guard let v = c.hitTest(convert(p, to: c), with: event) else { continue }
            var up: UIView? = v
            // (The cell's content view has UIKit's own long press: not the row's.)
            while let w = up, w !== c, w !== c.contentView {
                if w is UIControl { return true }
                // A table of cells is text to select; the layer scrolls a wide one sideways itself.
                if let sv = w as? UIScrollView { if sv.isScrollEnabled, !(sv is TableGrid) { return true } } else if !(w.gestureRecognizers ?? []).isEmpty { return true }
                up = w.superview
            }
        }
        return false
    }
}

/// Reading mode's text as one selection, as the desktop's and Android's: a read-only text input
/// (UITextInteraction: the system's handles, loupe and edit menu) over the rows flowed, from a
/// paragraph through a table's cells to the next, in reading order; a clear layer in front of the
/// rows, as tall as they are, VoiceOver reading the rows themselves. Its positions are a text and
/// an offset in it, places in the core's flow for Copy (reader_flow_copy). The rows' text views
/// don't take touches: a tap on a link (a footnote mark, a page, a web address) is found here, by
/// the glyph under the finger.
final class FlowTextLayer: UIView, UITextInput {
    weak var source: (any FlowSelectionSource)?
    weak var table: FlowTable?
    private let interaction = UITextInteraction(for: .nonEditable)
    private let linkTap = UITapGestureRecognizer()
    /// A sideways drag over a wide table of cells scrolls it (the layer takes the touches there).
    let sideways = UIPanGestureRecognizer()
    private let sidewaysDelegate = SidewaysDelegate()
    private var scrolling: (grid: TableGrid, from: CGFloat)?
    /// The edit menu again after Select all (the interaction shows it only for a selection it made).
    private let menu = UIEditMenuInteraction(delegate: nil)
    private let tapDelegate = TapDelegate()
    private var cached: [SelectionUnit]?
    private var indexOf: [String: Int] = [:]
    private var bases: [Int] = []
    private var total = 0
    private var layouts: [String: TextLayout] = [:]
    private var selection: FlowRange?
    /// Select all: the whole document copied (the range drawn is the text flowed).
    private var everything = false
    /// First responder for the edit menu, with no keyboard.
    private let noKeyboard = UIView(frame: .zero)

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .clear
        accessibilityElementsHidden = true
        interaction.textInput = self
        addInteraction(interaction)
        linkTap.addTarget(self, action: #selector(tapped(_:)))
        linkTap.delegate = tapDelegate
        addGestureRecognizer(linkTap)
        addInteraction(menu)
        sideways.addTarget(self, action: #selector(slid(_:)))
        sidewaysDelegate.layer = self
        sideways.delegate = sidewaysDelegate
        addGestureRecognizer(sideways)
    }

    /// A drag that's more across than down, starting over a wide table.
    fileprivate func beginsSideways() -> Bool {
        let v = sideways.velocity(in: self)
        guard abs(v.x) > abs(v.y), let g = table?.sidewaysGrid(at: sideways.location(in: self)) else { return false }
        scrolling = (g, g.contentOffset.x)
        return true
    }

    @objc private func slid(_ g: UIPanGestureRecognizer) {
        guard let s = scrolling else { return }
        let most = max(0, s.grid.contentSize.width - s.grid.bounds.width)
        switch g.state {
        case .changed: s.grid.contentOffset.x = min(max(s.from - g.translation(in: self).x, 0), most)
        case .ended, .cancelled, .failed:
            // Carried on a little by the finger's speed, as a scroll view coasts.
            let to = min(max(s.grid.contentOffset.x - g.velocity(in: self).x * 0.15, 0), most)
            if UIAccessibility.isReduceMotionEnabled {
                s.grid.contentOffset.x = to
            } else {
                UIView.animate(withDuration: 0.25, delay: 0, options: [.curveEaseOut, .allowUserInteraction]) { s.grid.contentOffset.x = to }
            }
            scrolling = nil
        default: break
        }
    }

    required init?(coder: NSCoder) { fatalError() }

    // MARK: The texts

    private var units: [SelectionUnit] {
        if let cached { return cached }
        let u = source?.selectionUnits() ?? []
        cached = u
        indexOf = [:]
        bases = []
        var b = 0
        for (k, x) in u.enumerated() {
            indexOf[x.key] = k
            bases.append(b)
            b += x.text.length + 1
        }
        total = max(b - 1, 0)
        return u
    }

    /// The rows changed (flowed, let go, measured again, styled): the texts found again, the
    /// selection drawn where it now is, or let go with its texts.
    func textChanged() {
        cached = nil
        layouts.removeAll(keepingCapacity: true)
        guard let s = selection else { return }
        _ = units
        if indexOf[s.from.unit] == nil || indexOf[s.to.unit] == nil {
            selection = nil
            everything = false
        }
        inputDelegate?.selectionWillChange(self)
        inputDelegate?.selectionDidChange(self)
    }

    // Touches on text are this layer's; a row's control or gestures keep theirs.
    override func point(inside p: CGPoint, with event: UIEvent?) -> Bool {
        super.point(inside: p, with: event) && !(table?.ownsTouch(at: p, with: event) ?? false)
    }

    override var isAccessibilityElement: Bool {
        get { false }
        set {}
    }

    private func layout(_ k: Int) -> TextLayout {
        let u = units[k]
        if let l = layouts[u.key] { return l }
        if layouts.count > 300 { layouts.removeAll(keepingCapacity: true) }
        let l = TextLayout(u.text, width: u.frame.width)
        layouts[u.key] = l
        return l
    }

    private func global(_ p: UITextPosition) -> Int {
        let u = units
        guard let p = p as? FlowPosition, let k = indexOf[p.unit] else { return 0 }
        return bases[k] + min(max(p.offset, 0), u[k].text.length)
    }

    private func unitIndex(_ g: Int) -> Int {
        var lo = 0, hi = max(units.count - 1, 0)
        while lo < hi {
            let mid = (lo + hi + 1) / 2
            if bases[mid] <= g { lo = mid } else { hi = mid - 1 }
        }
        return lo
    }

    private func position(_ g: Int) -> FlowPosition? {
        let u = units
        guard !u.isEmpty else { return nil }
        let g = min(max(g, 0), total), k = unitIndex(g)
        return FlowPosition(u[k].key, min(g - bases[k], u[k].text.length))
    }

    /// The core's place of `p`: its text's piece and the offset in it (between pieces, the next).
    private func place(_ p: FlowPosition) -> ReaderFlowPlace? {
        guard let k = indexOf[p.unit] else { return nil }
        let x = units[k]
        let pc = x.pieces.first { p.offset < $0.start + $0.length } ?? x.pieces.last
        let piece = UInt32(pc?.piece ?? 0), offset = UInt32(min(max(p.offset - (pc?.start ?? 0), 0), pc?.length ?? 0))
        return ReaderFlowPlace(first_page: UInt32(x.block.first), page_count: UInt32(x.block.count), block: UInt32(x.block.index), piece: piece, offset: offset)
    }

    // MARK: UITextInput

    weak var inputDelegate: (any UITextInputDelegate)?
    lazy var tokenizer: any UITextInputTokenizer = UITextInputStringTokenizer(textInput: self)

    var selectedTextRange: UITextRange? {
        get { selection }
        set {
            selection = newValue as? FlowRange
            everything = false
        }
    }

    var markedTextRange: UITextRange? { nil }
    var markedTextStyle: [NSAttributedString.Key: Any]? {
        get { nil }
        set {}
    }

    func setMarkedText(_ markedText: String?, selectedRange: NSRange) {}
    func unmarkText() {}
    var hasText: Bool { !units.isEmpty }
    func insertText(_ text: String) {}
    func deleteBackward() {}
    func replace(_ range: UITextRange, withText text: String) {}

    var beginningOfDocument: UITextPosition { position(0) ?? FlowPosition("", 0) }
    var endOfDocument: UITextPosition { position(total) ?? FlowPosition("", 0) }

    func text(in range: UITextRange) -> String? {
        guard let r = range as? FlowRange else { return nil }
        let u = units
        let a = min(global(r.from), global(r.to)), b = max(global(r.from), global(r.to))
        guard b > a, !u.isEmpty else { return "" }
        var out = ""
        var k = unitIndex(a)
        while k < u.count, bases[k] < b {
            let n = u[k].text.length
            let s = max(a - bases[k], 0), e = min(b - bases[k], n)
            if e > s { out += (u[k].text.string as NSString).substring(with: NSRange(location: s, length: e - s)) }
            if bases[k] + n >= a, bases[k] + n < b { out += "\n" }
            k += 1
        }
        return out
    }

    func textRange(from fromPosition: UITextPosition, to toPosition: UITextPosition) -> UITextRange? {
        guard let a = fromPosition as? FlowPosition, let b = toPosition as? FlowPosition else { return nil }
        return global(a) <= global(b) ? FlowRange(a, b) : FlowRange(b, a)
    }

    func position(from position: UITextPosition, offset: Int) -> UITextPosition? {
        let g = global(position) + offset
        guard g >= 0, g <= total else { return nil }
        return self.position(g)
    }

    func position(from position: UITextPosition, in direction: UITextLayoutDirection, offset: Int) -> UITextPosition? {
        switch direction {
        case .right: return self.position(from: position, offset: offset)
        case .left: return self.position(from: position, offset: -offset)
        case .up, .down:
            let c = caretRect(for: position)
            let y = direction == .up ? c.minY - c.height * CGFloat(offset) + 1 : c.maxY + c.height * CGFloat(offset - 1) + 1
            return closestPosition(to: CGPoint(x: c.midX, y: y))
        @unknown default: return nil
        }
    }

    func compare(_ position: UITextPosition, to other: UITextPosition) -> ComparisonResult {
        let a = global(position), b = global(other)
        return a < b ? .orderedAscending : a > b ? .orderedDescending : .orderedSame
    }

    func offset(from: UITextPosition, to toPosition: UITextPosition) -> Int { global(toPosition) - global(from) }

    func position(within range: UITextRange, farthestIn direction: UITextLayoutDirection) -> UITextPosition? {
        direction == .left || direction == .up ? range.start : range.end
    }

    func characterRange(byExtending position: UITextPosition, in direction: UITextLayoutDirection) -> UITextRange? {
        let other = direction == .left || direction == .up ? self.position(from: position, offset: -1) : self.position(from: position, offset: 1)
        return textRange(from: position, to: other ?? position)
    }

    func baseWritingDirection(for position: UITextPosition, in direction: UITextStorageDirection) -> NSWritingDirection { .natural }
    func setBaseWritingDirection(_ writingDirection: NSWritingDirection, for range: UITextRange) {}

    func firstRect(for range: UITextRange) -> CGRect {
        selectionRects(for: range).first?.rect ?? caretRect(for: range.start)
    }

    func caretRect(for position: UITextPosition) -> CGRect {
        _ = units
        guard let p = position as? FlowPosition, let k = indexOf[p.unit] else { return .zero }
        let f = units[k].frame
        return layout(k).caret(p.offset).offsetBy(dx: f.minX, dy: f.minY)
    }

    /// The selection's boxes near the view (a screen each way), and those of its two ends for
    /// the handles, wherever they are.
    func selectionRects(for range: UITextRange) -> [UITextSelectionRect] {
        let u = units
        guard let r = range as? FlowRange, let k0 = indexOf[r.from.unit], let k1 = indexOf[r.to.unit] else { return [] }
        var (ka, oa, kb, ob) = (k0, r.from.offset, k1, r.to.offset)
        if (ka, oa) > (kb, ob) { (ka, oa, kb, ob) = (kb, ob, ka, oa) }
        let seen = table?.bounds ?? bounds
        let near = seen.insetBy(dx: -seen.width, dy: -seen.height)
        var out: [UITextSelectionRect] = []
        var started = false, ended = false
        for k in ka...kb {
            guard k == ka || k == kb || u[k].frame.intersects(near) else { continue }
            let s = k == ka ? oa : 0, e = k == kb ? ob : u[k].text.length
            let f = u[k].frame
            let boxes = layout(k).rects(NSRange(location: s, length: max(e - s, 0))).map { $0.offsetBy(dx: f.minX, dy: f.minY) }
            for (n, box) in boxes.enumerated() {
                let first = k == ka && n == 0, last = k == kb && n == boxes.count - 1
                started = started || first
                ended = ended || last
                out.append(FlowSelectionRect(box, start: first, end: last))
            }
        }
        // An end at a text's edge with nothing drawn there still has its handle.
        if !started { out.insert(FlowSelectionRect(caretRect(for: r.from), start: true, end: false), at: 0) }
        if !ended { out.append(FlowSelectionRect(caretRect(for: r.to), start: false, end: true)) }
        return out
    }

    func closestPosition(to point: CGPoint) -> UITextPosition? {
        let u = units
        guard !u.isEmpty else { return nil }
        var best = 0, bestDistance = CGFloat.infinity
        for (k, x) in u.enumerated() {
            let f = x.frame
            let dx = max(f.minX - point.x, 0, point.x - f.maxX), dy = max(f.minY - point.y, 0, point.y - f.maxY)
            // The line first, then across: a point beside a column's text is in that text.
            let d = dy * 4 + dx
            if d < bestDistance {
                bestDistance = d
                best = k
                if d == 0 { break }
            }
        }
        let f = u[best].frame
        return FlowPosition(u[best].key, layout(best).index(at: CGPoint(x: point.x - f.minX, y: point.y - f.minY)))
    }

    func closestPosition(to point: CGPoint, within range: UITextRange) -> UITextPosition? {
        guard let p = closestPosition(to: point) else { return nil }
        if compare(p, to: range.start) == .orderedAscending { return range.start }
        if compare(p, to: range.end) == .orderedDescending { return range.end }
        return p
    }

    func characterRange(at point: CGPoint) -> UITextRange? {
        guard let p = closestPosition(to: point) else { return nil }
        return textRange(from: p, to: position(from: p, offset: 1) ?? p)
    }

    // MARK: The edit menu

    override var canBecomeFirstResponder: Bool { true }

    override var inputView: UIView? {
        get { noKeyboard }
        set {}
    }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        switch action {
        case #selector(copy(_:)): return selection.map { !$0.isEmpty } ?? false
        case #selector(selectAll(_:)): return hasText && !everything
        case #selector(cut(_:)), #selector(paste(_:)), #selector(delete(_:)): return false
        default: return super.canPerformAction(action, withSender: sender)
        }
    }

    override func copy(_ sender: Any?) {
        guard let r = selection, !r.isEmpty else { return }
        if everything {
            let all = ReaderFlowPlace(first_page: 0, page_count: 0, block: 0, piece: 0, offset: 0)
            return source?.copyText(from: all, to: all) ?? ()
        }
        let (a, b) = global(r.from) <= global(r.to) ? (r.from, r.to) : (r.to, r.from)
        guard let from = place(a), let to = place(b) else { return }
        source?.copyText(from: from, to: to)
    }

    override func selectAll(_ sender: Any?) {
        guard let a = position(0), let b = position(total) else { return }
        inputDelegate?.selectionWillChange(self)
        selection = FlowRange(a, b)
        everything = true
        inputDelegate?.selectionDidChange(self)
        // At the selection's top, or the view's when that's above it.
        let seen = table.map { $0.bounds.inset(by: $0.adjustedContentInset) } ?? bounds
        let top = caretRect(for: a)
        menu.presentEditMenu(with: UIEditMenuConfiguration(identifier: nil, sourcePoint: CGPoint(x: seen.midX, y: max(top.minY, seen.minY + 24))))
    }

    // MARK: Links

    @objc private func tapped(_ t: UITapGestureRecognizer) {
        guard t.state == .ended else { return }
        // A selection showing: the tap lets it go (the interaction's), nothing opens.
        if let s = selection, !s.isEmpty { return }
        let p = t.location(in: self), u = units
        guard let k = u.firstIndex(where: { $0.frame.contains(p) }) ?? u.firstIndex(where: { $0.frame.insetBy(dx: -6, dy: -6).contains(p) }) else { return }
        let f = u[k].frame, l = layout(k)
        guard let i = l.character(at: CGPoint(x: p.x - f.minX, y: p.y - f.minY)) else { return }
        var range = NSRange()
        guard let url = u[k].text.attribute(.link, at: i, effectiveRange: &range) as? URL else { return }
        let box = l.rects(range).reduce(CGRect.null) { $0.union($1) }.offsetBy(dx: f.minX, dy: f.minY)
        source?.open(link: url, at: box)
    }

    private final class SidewaysDelegate: NSObject, UIGestureRecognizerDelegate {
        weak var layer: FlowTextLayer?
        func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool { layer?.beginsSideways() ?? false }
    }

    private final class TapDelegate: NSObject, UIGestureRecognizerDelegate {
        func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
    }
}
