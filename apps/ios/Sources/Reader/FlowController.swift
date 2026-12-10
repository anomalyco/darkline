import ReaderFFI
import SwiftUI
import UIKit
import UniformTypeIdentifiers

/// Reading mode: the document's text flowed to the screen's width, the core's blocks in reading
/// order (`Flow`), in the reading style (size, serif or sans, theme). Pages are flowed a window at a
/// time off the main thread as the reader nears either end, a window still to come cancelled when
/// the reader scrolls away from it. Every row's height is measured, not estimated, so nothing moves
/// as rows come into view, and a window put in above the reader moves the view down by its height
/// in the same frame: the text under the reader stays where it is. Far windows go again past a
/// limit, so a long read keeps a bounded number of rows.
@MainActor
final class FlowController: UIViewController, UITableViewDataSource, UITableViewDelegate, UITableViewDataSourcePrefetching, UITextViewDelegate, UIPopoverPresentationControllerDelegate {
    let session: ReaderSession
    private let table = FlowTable(frame: .zero, style: .plain)
    private let spinner = UIActivityIndicatorView(style: .medium)

    /// A block as shown: its text in the reading style and its height at the current width.
    private struct Row {
        let block: FlowBlock
        var text: NSAttributedString?
        var height: CGFloat = 0
        /// A table shown as text (its cells), not as its page region: a ruled one to begin with
        /// (the design's and the desktop's choice), an unruled one when the reader asks.
        var asText = false
        /// Padding taken off its foot: a short paragraph before another (an author grid, an
        /// address) set close, its gap the lines' own.
        var trim: CGFloat = 0
        /// The first figure of a run shown as tiles: where they go.
        var tiles: FigureTiles.Layout?
        /// A later figure of a run, or a caption in it: drawn with the run's first, no height of
        /// its own.
        var inside = false

        init(block: FlowBlock) {
            self.block = block
            asText = block.kind == .table && block.ruled && !block.rows.isEmpty
        }
    }

    /// Figures and tables drawn from their pages, the most recent kept.
    private let regions = NSCache<NSString, RegionImage>()
    private var rendering: [String: (cancel: Cancel, op: Operation)] = [:]
    private var screenScale: CGFloat { view.window?.screen.scale ?? traitCollection.displayScale }

    private var rows: [Row] = []
    /// The pages flowed, `lo..<hi`.
    private var lo = 0, hi = 0
    private var above: Cancel?, below: Cancel?
    /// Bumped when the flow starts again elsewhere: windows asked for before are dropped.
    private var generation = 0
    private var style = ReadingStyle.saved
    private var colors = ReadingStyle.Colors.light
    private var measuredWidth: CGFloat = 0
    /// The document's body text size in points, from the flow (nil till it's in, or without text).
    private var bodySize: CGFloat?
    /// Tables shown as text scrolled sideways: by how much (their cells' places for the selection).
    private var gridOffset: [String: CGFloat] = [:]
    private let sizer = Sizer()
    private var startedAt: CFTimeInterval = 0
    private var shown = false
    /// A place the view couldn't reach yet (too little text above it): put there exactly as more
    /// comes in above, until the reader moves the view.
    private var pending: (page: Int, y: CGFloat)?
    /// Where the reader came in from the pages, marked in the margin for a moment: the row and how
    /// far down it.
    private var marked: (key: String, fraction: CGFloat)?
    private let marker = UIView()
    private let hitches = HitchMeter()
    /// How fast the view moves, points a second (down the flow positive), and where it was last.
    private var speed: CGFloat = 0
    private var lastScroll: (y: CGFloat, t: CFTimeInterval)?
    private var renderedAheadAt: CFTimeInterval = 0
    /// The view moved by the flow itself (rows put in or taken away above): not the reader's scroll.
    private var adjusting = false
    /// Figures and tables are drawn two at a time, the most recently asked for first.
    private let renderQueue: OperationQueue = {
        let q = OperationQueue()
        q.maxConcurrentOperationCount = 2
        q.qualityOfService = .userInitiated
        return q
    }()

    /// Pages a window flows: a small first one (to show soon), then larger ones.
    private static let firstWindow = 3, window = 6
    /// Past this many pages flowed, the farthest windows go again.
    private static let keptPages = 48

    init(session: ReaderSession) {
        self.session = session
        super.init(nibName: nil, bundle: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        table.frame = view.bounds
        table.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        table.dataSource = self
        table.source = self
        table.delegate = self
        table.separatorStyle = .none
        table.allowsSelection = false
        // The system's hard edge under the top bar, as the pages have: the bar legible on any theme.
        table.topEdgeEffect.style = .hard
        // Exact heights only (no estimates, which make rows jump as they're measured).
        table.estimatedRowHeight = 0
        table.estimatedSectionHeaderHeight = 0
        table.estimatedSectionFooterHeight = 0
        table.register(TextCell.self, forCellReuseIdentifier: "t")
        table.register(MarkerCell.self, forCellReuseIdentifier: "m")
        table.register(RegionCell.self, forCellReuseIdentifier: "r")
        table.register(GalleryCell.self, forCellReuseIdentifier: "g")
        table.register(EmptyCell.self, forCellReuseIdentifier: "e")
        table.prefetchDataSource = self
        // Page to page for VoiceOver by a rotor of its own: the page markers aren't headings, so they
        // don't stop the Headings rotor between the document's sections.
        table.accessibilityCustomRotors = [UIAccessibilityCustomRotor(name: Strings.pages) { [weak self] in self?.nextPage($0) }]
        regions.countLimit = 24
        view.addSubview(table)
        // The theme colour's accent for the column's light or dark (Black and white's ink or graphite): the place marker, and
        // the text's selection and handles, as the pages' are.
        ThemeColor.observe(self) { [unowned self] in
            marker.backgroundColor = Palette.adaptiveAccent
            view.tintColor = Palette.adaptiveAccent
        }
        marker.layer.cornerRadius = 1.5
        marker.layer.zPosition = 10
        marker.isHidden = true
        marker.isAccessibilityElement = false
        table.addSubview(marker)
        spinner.hidesWhenStopped = true
        view.addSubview(spinner)
        // The page shows until the flow is ready (up to 150 ms; then the flow, with progress).
        view.isHidden = true
        applyStyle()
        NotificationCenter.default.addObserver(self, selector: #selector(textSizeChanged), name: UIContentSizeCategory.didChangeNotification, object: nil)
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _: UITraitCollection) in self.appearanceChanged() }
        session.flow = self
        let place = session.flowStart ?? (session.currentPage, 0)
        start(page: place.page, y: place.y, mark: session.markFlowPlace)
        session.markFlowPlace = false
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        spinner.center = CGPoint(x: view.bounds.midX, y: view.bounds.midY)
        guard abs(textWidth - measuredWidth) > 0.5 else { return }
        // A new width (rotation, Split View): measured again, the place kept.
        let place = topPlace()
        remeasure()
        if let place { scroll(toRow: place.row, fraction: place.fraction) }
    }

    deinit {
        MainActor.assumeIsolated {
            above?.cancel()
            below?.cancel()
            indexing?.cancel()
        }
    }

    /// What's under the top bar (the file notices, search's field): the flow starts under it, its
    /// place kept as it comes and goes (the pages' setStrip).
    func setStrip(_ height: CGFloat) {
        let delta = height - additionalSafeAreaInsets.top
        guard delta != 0 else { return }
        additionalSafeAreaInsets.top = height
        guard view.bounds.width > 0 else { return }
        view.layoutIfNeeded()
        table.contentOffset.y -= delta
    }

    // MARK: Style

    /// The text's width: the view's less its margins, at most a comfortable line's.
    private var textWidth: CGFloat {
        let margin: CGFloat = view.bounds.width > 500 ? 32 : 20
        return max(80, min(view.bounds.width - 2 * margin, style.maxLineWidth))
    }

    private var leftMargin: CGFloat { (view.bounds.width - textWidth) / 2 }

    /// The reading style changed (Aa): every row set again, the place kept.
    func setStyle(_ s: ReadingStyle) {
        guard s != style else { return }
        let place = topPlace()
        style = s
        applyStyle()
        for i in rows.indices { rows[i].text = nil }
        remeasure()
        if let place { scroll(toRow: place.row, fraction: place.fraction) }
    }

    @objc private func textSizeChanged() {
        let place = topPlace()
        for i in rows.indices { rows[i].text = nil }
        remeasure()
        if let place { scroll(toRow: place.row, fraction: place.fraction) }
    }

    /// Light or dark changed: the Auto theme follows.
    private func appearanceChanged() {
        guard style.theme == .auto else { return }
        applyStyle()
        for i in rows.indices { rows[i].text = nil }
        for i in rows.indices { _ = text(at: i) }
        table.reloadData()
    }

    private func applyStyle() {
        let dark: Bool
        switch style.theme {
        case .auto: dark = traitCollection.userInterfaceStyle == .dark
        case .dark: dark = true
        case .light, .sepia: dark = false
        }
        colors = style.theme == .sepia ? .sepia : dark ? .dark : .light
        // The text's own menus and selection follow the theme, not the system.
        overrideUserInterfaceStyle = style.theme == .auto ? .unspecified : dark ? .dark : .light
        view.backgroundColor = colors.background
        table.backgroundColor = colors.background
        table.indicatorStyle = dark ? .white : .black
    }

    // MARK: Rows

    private func text(at i: Int) -> NSAttributedString? {
        if let t = rows[i].text { return t }
        let t = style.attributed(rows[i].block, colors: colors, traits: traitCollection)
        rows[i].text = t
        return t
    }

    private func measure(_ i: Int) {
        if rows[i].inside { return rows[i].height = 0 }
        if let l = rows[i].tiles {
            for o in l.run.inside { _ = text(at: i + o) }
            return Self.layoutTiles(&rows, at: i, style: style, traits: traitCollection, width: textWidth, scale: figureScale)
        }
        rows[i].height = height(of: rows[i].block, text: text(at: i), asText: rows[i].asText, width: pictureAbove(rows, i)) - rows[i].trim
    }

    /// Row `i`'s caption under a picture on its own narrower than the column: the picture's width,
    /// to set the caption under it, centred and as wide as it (as the desktop does: Cairo's names
    /// under their mosques sat at the column's far edge). Nil for any other row.
    private func pictureAbove(_ rows: [Row], _ i: Int) -> CGFloat? {
        guard rows[i].block.kind == .caption, !rows[i].inside, rows.indices.contains(i - 1) else { return nil }
        let p = rows[i - 1]
        guard p.block.kind == .figure, let r = p.block.region, p.tiles == nil, !p.inside else { return nil }
        let w = regionSize(r.rect).width
        return w > 0 && w < textWidth - 37 ? w : nil
    }

    /// Row `i`'s text where it's drawn: across the column, or centred under its picture.
    private func textBox(_ i: Int) -> (x: CGFloat, width: CGFloat) {
        guard let w = pictureAbove(rows, i) else { return (leftMargin, textWidth) }
        return (leftMargin + ((textWidth - w) / 2).rounded(), w)
    }

    /// `t` centred, for a caption under its picture.
    private static func centred(_ t: NSAttributedString?) -> NSAttributedString? {
        guard let t else { return nil }
        let out = NSMutableAttributedString(attributedString: t)
        out.enumerateAttribute(.paragraphStyle, in: NSRange(location: 0, length: out.length)) { v, r, _ in
            let p = ((v as? NSParagraphStyle)?.mutableCopy() as? NSMutableParagraphStyle) ?? NSMutableParagraphStyle()
            p.alignment = .center
            out.addAttribute(.paragraphStyle, value: p, range: r)
        }
        return out
    }

    /// A region's size on screen, its shape kept: at its page's scale to the reading text (the
    /// page's body text as large as the reading text, as the desktop's), never wider than the text;
    /// in a document with no body size, at most 1.6 times its size on the page.
    private func regionSize(_ r: CGRect) -> CGSize { Self.regionSize(r, width: textWidth, scale: figureScale) }

    /// The reading text's size over the document's body text's: a region's scale on screen.
    private var figureScale: CGFloat? { bodySize.map { style.size(traitCollection) / $0 } }

    nonisolated private static func regionSize(_ r: CGRect, width: CGFloat, scale: CGFloat?) -> CGSize {
        let w = min(width, r.width * (scale ?? 1.6))
        return CGSize(width: w.rounded(), height: (w * r.height / max(r.width, 1)).rounded())
    }

    private var gridFont: UIFont { .systemFont(ofSize: (style.size(traitCollection) * 0.8).rounded()) }

    /// The region's pixels' name at `size` on screen (its own size alone, else a tile's).
    private func regionKey(_ b: FlowBlock, size: CGSize? = nil, draft: Bool = false) -> String? {
        guard let r = b.region else { return nil }
        return "\(r.page):\(Int(r.rect.minX)):\(Int(r.rect.minY)):\(Int(r.rect.width)):\(Int(size?.width ?? regionSize(r.rect).width))" + (draft ? ":d" : "")
    }

    /// The region's best pixels at hand: sharp, else the draft drawn during a fast scroll.
    private func regionImage(_ b: FlowBlock, size: CGSize? = nil) -> RegionImage? {
        guard let key = regionKey(b, size: size) else { return nil }
        return regions.object(forKey: key as NSString) ?? regionKey(b, size: size, draft: true).flatMap { regions.object(forKey: $0 as NSString) }
    }

    /// The regions row `i` draws and their sizes: a figure's or an unruled table's own, a run's
    /// first figure every tile's.
    private func shown(_ i: Int) -> [(FlowBlock, CGSize)] {
        let r = rows[i]
        if r.inside || r.asText { return [] }
        if let l = r.tiles { return zip(l.run.figures, l.tiles).map { (rows[i + $0].block, $1.size) } }
        guard let reg = r.block.region else { return [] }
        return [(r.block, regionSize(reg.rect))]
    }

    /// The region drawn from its page at the screen's pixels, off the main thread (or, as a
    /// `draft` while the view flies past, at one pixel a point, drawn again sharp when it settles).
    /// `priority`: very high for a row coming into view, high prefetched, normal drawn ahead; a
    /// render already waiting is moved up when asked for more urgently.
    private func render(_ b: FlowBlock, size shownSize: CGSize? = nil, draft: Bool = false, priority: Operation.QueuePriority = .veryHigh) {
        guard let r = b.region, let key = regionKey(b, size: shownSize, draft: draft), let doc = session.pagesDocument as? FfiDocument else { return }
        if regions.object(forKey: key as NSString) != nil || (draft && regionImage(b, size: shownSize) != nil) { return }
        if let waiting = rendering[key] {
            if priority.rawValue > waiting.op.queuePriority.rawValue, !waiting.op.isExecuting { waiting.op.queuePriority = priority }
            return
        }
        let size = shownSize ?? regionSize(r.rect)
        // At most 2,048 pixels tall: a tall region is drawn a little softer, not a huge image.
        let scale = min(size.width * (draft ? 1 : screenScale) / max(r.rect.width, 1), 2048 / max(r.rect.height, 1))
        let px = CGRect(x: r.rect.minX * scale, y: r.rect.minY * scale, width: r.rect.width * scale, height: r.rect.height * scale).integral
        let cancel = Cancel()
        let op = BlockOperation {
            guard !cancel.isCancelled else { return }
            let image = doc.render(page: r.page, scale: scale, rect: px, cancel: cancel)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    if self.rendering[key]?.cancel === cancel { self.rendering[key] = nil }
                    guard let image, !cancel.isCancelled else { return }
                    let img = RegionImage(image, draft: draft)
                    self.regions.setObject(img, forKey: key as NSString)
                    // On screen: put in its cell, at once (a draft never over the sharp one).
                    let sharp = self.regionKey(b, size: shownSize) ?? ""
                    for case let c as RegionCell in self.table.visibleCells where c.key == sharp && (!draft || c.waiting) { c.set(img) }
                    for case let g as GalleryCell in self.table.visibleCells { g.set(img, key: sharp) }
                }
            }
        }
        op.queuePriority = priority
        rendering[key] = (cancel, op)
        renderQueue.addOperation(op)
    }

    /// Figures and tables about to come into view drawn ahead, farther the faster the view moves
    /// (drafts while it flies); those left far behind are let go.
    private func renderAhead() {
        let now = CACurrentMediaTime()
        guard now - renderedAheadAt > 0.08, !rows.isEmpty else { return }
        renderedAheadAt = now
        let screen = max(table.bounds.height, 1), y0 = table.contentOffset.y
        let from = y0 - (speed < 0 ? max(screen, -speed * 0.6) : screen / 2)
        let to = y0 + screen + (speed > 0 ? max(screen, speed * 0.6) : screen / 2)
        let draft = abs(speed) > 2500
        var y: CGFloat = 0, wanted = Set<String>()
        for i in rows.indices {
            let h = rows[i].height
            defer { y += h }
            guard y + h > from - 2 * screen, y < to + 2 * screen else { continue }
            for (b, size) in shown(i) {
                if let k = regionKey(b, size: size) { wanted.insert(k); wanted.insert(k + ":d") }
                if y + h > from, y < to { render(b, size: size, draft: draft, priority: .normal) }
            }
        }
        for (k, w) in rendering where !wanted.contains(k) {
            w.cancel.cancel()
            w.op.cancel()
            rendering[k] = nil
        }
    }

    /// Settled: what's on screen drawn sharp where it's still a draft.
    private func sharpenVisible() {
        for c in table.visibleCells {
            guard let ip = table.indexPath(for: c), rows.indices.contains(ip.row) else { continue }
            for (b, size) in shown(ip.row) where regionKey(b, size: size).flatMap({ regions.object(forKey: $0 as NSString) }) == nil { render(b, size: size) }
        }
    }

    private func height(of b: FlowBlock, text: NSAttributedString?, asText: Bool = false, width: CGFloat? = nil) -> CGFloat {
        if case let .page(_, form) = b.kind { return MarkerCell.height(style, traits: traitCollection, form: form, width: textWidth) }
        if let r = b.region {
            let pad = style.padding(b.kind, traits: traitCollection)
            let shown = asText && b.kind == .table ? TableGrid.size(b, font: gridFont, width: textWidth).height : regionSize(r.rect).height
            return pad.top + shown + (b.kind == .table ? RegionCell.controls : 0) + pad.bottom
        }
        guard let text else { return 0 }
        let pad = style.padding(b.kind, traits: traitCollection)
        return pad.top + sizer.height(text, width: width ?? textWidth) + pad.bottom
    }

    private func remeasure() {
        measuredWidth = textWidth
        for i in rows.indices { measure(i) }
        Self.tighten(&rows, style: style, traits: traitCollection)
        table.reloadData()
        table.layoutIfNeeded()
    }

    /// What a window's rows are set for: off the main thread they're made for these, and made
    /// again on it if they've changed meanwhile (a turn, Aa, light or dark, the text size).
    private struct Setting: Sendable, Equatable {
        let style: ReadingStyle
        let width: CGFloat
        let dark: Bool
        let size: UIContentSizeCategory
        /// The document's body text size (the first window brings it).
        var body: CGFloat?

        func scale(_ traits: UITraitCollection) -> CGFloat? { body.map { style.size(traits) / $0 } }
    }

    private var setting: Setting {
        Setting(style: style, width: textWidth, dark: traitCollection.userInterfaceStyle == .dark, size: traitCollection.preferredContentSizeCategory, body: bodySize)
    }

    /// A window's rows, set and measured on the thread that flowed it.
    nonisolated private static func rows(_ blocks: [FlowBlock], runs: [FlowRun], _ s: Setting, colors: ReadingStyle.Colors, traits: UITraitCollection) -> [Row] {
        let sizer = Sizer()
        var out = blocks.map { b in
            var r = Row(block: b)
            let pad = s.style.padding(b.kind, traits: traits)
            r.text = s.style.attributed(b, colors: colors, traits: traits)
            if case let .page(_, form) = b.kind {
                r.height = MarkerCell.height(s.style, traits: traits, form: form, width: s.width)
            } else if let reg = b.region {
                let shown = r.asText ? TableGrid.size(b, font: .systemFont(ofSize: (s.style.size(traits) * 0.8).rounded()), width: s.width).height : regionSize(reg.rect, width: s.width, scale: s.scale(traits)).height
                r.height = pad.top + shown + (b.kind == .table ? RegionCell.controls : 0) + pad.bottom
            } else if let t = r.text {
                r.height = pad.top + sizer.height(t, width: s.width) + pad.bottom
            }
            return r
        }
        tighten(&out, style: s.style, traits: traits)
        tile(&out, runs: runs, style: s.style, traits: traits, width: s.width, scale: s.scale(traits))
        return out
    }

    /// Runs of short paragraphs set close, as the desktop's: one of at most two lines and ten words
    /// that doesn't end a sentence or lead into something (no . ? ! :) has no paragraph space
    /// below it when the next is one too, only the lines' own spacing. Page markers end a run, so
    /// a run never crosses windows.
    nonisolated private static func tighten(_ rows: inout [Row], style: ReadingStyle, traits: UITraitCollection) {
        func short(_ r: Row) -> Bool {
            guard case .para = r.block.kind, let t = r.text else { return false }
            let s = t.string.trimmingCharacters(in: .whitespacesAndNewlines)
            guard let last = s.last, !".?!:".contains(last), s.split(whereSeparator: \.isWhitespace).count <= 10 else { return false }
            let pad = style.padding(r.block.kind, traits: traits)
            let lines = (r.height - pad.top - pad.bottom + r.trim) / (((t.attribute(.font, at: 0, effectiveRange: nil) as? UIFont)?.lineHeight ?? 17) * 1.2)
            return lines < 2.5
        }
        let isShort = rows.map(short)
        for i in rows.indices {
            let want = isShort[i] && i + 1 < rows.count && isShort[i + 1] ? style.padding(rows[i].block.kind, traits: traits).bottom : 0
            rows[i].height += rows[i].trim - want
            rows[i].trim = want
        }
    }

    private func make(_ blocks: [FlowBlock], runs: [FlowRun]) -> [Row] {
        var out = blocks.map { Row(block: $0) }
        for i in out.indices {
            let t = style.attributed(out[i].block, colors: colors, traits: traitCollection)
            out[i].text = t
            out[i].height = height(of: out[i].block, text: t, asText: out[i].asText)
        }
        Self.tighten(&out, style: style, traits: traitCollection)
        Self.tile(&out, runs: runs, style: style, traits: traitCollection, width: textWidth, scale: figureScale)
        // Captions under a picture on its own, as wide as it: known once the runs are set out.
        for i in out.indices {
            if let w = pictureAbove(out, i) { out[i].height = height(of: out[i].block, text: out[i].text, asText: false, width: w) - out[i].trim }
        }
        return out
    }

    /// A window's runs of figures (the core's) as tiles (FigureTiles): each run's first figure set
    /// out for the run, the other figures and the captions in it no height. A run doesn't cross
    /// windows.
    nonisolated private static func tile(_ rows: inout [Row], runs: [FlowRun], style: ReadingStyle, traits: UITraitCollection, width: CGFloat, scale: CGFloat?) {
        for r in runs {
            guard let start = r.figures.first?.block, r.figures.allSatisfy({ rows.indices.contains($0.block) && rows[$0.block].block.region != nil }) else { continue }
            var run = FigureTiles.Run()
            run.figures = r.figures.map { $0.block - start }
            run.captions = r.figures.map { $0.caption.map { $0 - start } }
            run.shared = r.shared.map { $0 - start }
            run.end = (run.figures + run.captions.compactMap { $0 } + [run.shared].compactMap { $0 }).max().map { $0 + 1 } ?? 1
            guard rows.indices.contains(start + run.end - 1) else { continue }
            rows[start].tiles = FigureTiles.Layout(run: run, rtl: r.rtl)
            for o in run.inside {
                rows[start + o].inside = true
                rows[start + o].height = 0
                rows[start + o].trim = 0
            }
            layoutTiles(&rows, at: start, style: style, traits: traits, width: width, scale: scale)
        }
    }

    /// Run `i`'s tiles set out across `width`: rows near nine lines of the reading text tall;
    /// a figure on its own as tall as it's drawn alone.
    nonisolated private static func layoutTiles(_ rows: inout [Row], at i: Int, style: ReadingStyle, traits: UITraitCollection, width: CGFloat, scale: CGFloat?) {
        guard let l = rows[i].tiles else { return }
        let run = l.run
        let regions = run.figures.map { rows[i + $0].block.region?.rect ?? CGRect(x: 0, y: 0, width: 1, height: 1) }
        let own = run.captions.map { $0.flatMap { rows[i + $0].text } }
        let shared = run.shared.flatMap { rows[i + $0].text }
        let set = FigureTiles.layout(run, aspects: regions.map { $0.width / max($0.height, 1) }, alone: regions.map { regionSize($0, width: width, scale: scale).height },
                               own: own, shared: shared, width: width, target: (style.size(traits) * 9).rounded(), rtl: l.rtl)
        rows[i].tiles = set
        let pad = style.padding(.figure, traits: traits)
        let captioned = own.contains { $0 != nil } || shared != nil
        rows[i].height = pad.top + set.height + max(pad.bottom, captioned ? style.padding(.caption, traits: traits).bottom : 0)
        rows[i].trim = 0
    }

    /// Whether the document reads right to left around row `i` (a figure not in a run, for the
    /// image viewer): the words from it on, else before it (a figure's own words are its alt text,
    /// in any language).
    nonisolated private static func rightToLeft(_ rows: [Row], near i: Int) -> Bool {
        func words(_ r: Row) -> String? {
            switch r.block.kind {
            case .figure, .page: return nil
            default:
                let t = r.block.text.trimmingCharacters(in: .whitespacesAndNewlines)
                return t.isEmpty ? nil : t
            }
        }
        let near = rows[i...].lazy.compactMap(words).first ?? rows[..<i].reversed().lazy.compactMap(words).first
        return near.map(ReadingStyle.rightToLeft) ?? false
    }

    // MARK: Loading

    /// The flow begins again at page `page`, at `y` (page points) on it: the window there first.
    func start(page: Int, y: CGFloat, mark: Bool = false) {
        let n = session.document.pageCount
        let page = min(max(page, 0), max(n - 1, 0))
        generation += 1
        above?.cancel()
        below?.cancel()
        above = nil
        below = nil
        startedAt = CACurrentMediaTime()
        let setting = self.setting, colors = self.colors, traits = traitCollection
        // From the page before, so there's text above the place to put at the view's top.
        let from = max(0, page - 1)
        let gen = generation, count = min(Self.firstWindow + page - from, n - from)
        guard let doc = session.pagesDocument as? FfiDocument, count > 0 else { return }
        let cancel = Cancel()
        below = cancel
        if !shown {
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
                guard let self, !self.shown, self.generation == gen else { return }
                self.view.isHidden = false
                self.spinner.startAnimating()
            }
        }
        DispatchQueue.global(qos: .userInitiated).async {
            let t0 = CACurrentMediaTime()
            let window = Flow.window(doc, first: from, count: count, cancel: cancel)
            let blocks = window?.blocks
            let ms = (CACurrentMediaTime() - t0) * 1000
            var setting = setting
            if setting.body == nil { setting.body = window?.bodySize }
            let made = blocks.map { Self.rows($0, runs: window?.runs ?? [], setting, colors: colors, traits: traits) }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard self.generation == gen, let blocks, let made else { return }
                    self.below = nil
                    if self.bodySize == nil { self.bodySize = window?.bodySize }
                    self.rows = setting == self.setting ? made : self.make(blocks, runs: window?.runs ?? [])
                    self.lo = from
                    self.hi = from + count
                    self.measuredWidth = self.textWidth
                    self.table.reloadData()
                    self.table.layoutIfNeeded()
                    let target = self.row(page: page, y: y)
                    self.pending = self.scroll(toRow: target.row, fraction: target.fraction) ? nil : (page, y)
                    self.spinner.stopAnimating()
                    self.view.isHidden = false
                    if mark, self.rows.indices.contains(target.row) { self.mark(row: target.row, fraction: target.fraction) }
                    if !self.shown {
                        self.shown = true
                        // VoiceOver goes on from the paragraph the page showed.
                        UIAccessibility.post(notification: .screenChanged, argument: self.table.cellForRow(at: IndexPath(row: target.row, section: 0)))
                    }
                    Perf.report("reading window-ms=\(String(format: "%.1f", ms)) shown-ms=\(String(format: "%.1f", (CACurrentMediaTime() - self.startedAt) * 1000)) pages=\(count) blocks=\(blocks.count)")
                    self.session.flowShown(self.pagePlace()?.page ?? page)
                    self.loadMore()
                    if self.session.searched { self.searchChanged(reveal: self.session.currentHitRects?.0 == page) }
                }
            }
        }
    }

    /// Windows asked for where the reader is near an end; one far from the reader cancelled.
    private func loadMore() {
        guard !rows.isEmpty, measuredWidth > 0 else { return }
        let top = table.contentOffset.y + table.adjustedContentInset.top
        let bottom = table.contentOffset.y + table.bounds.height
        let screen = max(table.bounds.height, 1)
        let n = session.document.pageCount
        // Three screens ahead, or as far as the view goes in 0.8 s, whichever is more.
        let aheadBelow = max(3 * screen, speed * 0.8), aheadAbove = max(3 * screen, -speed * 0.8)
        if hi < n, below == nil, table.contentSize.height - bottom < aheadBelow { load(from: hi, count: min(Self.window, n - hi), above: false) }
        if lo > 0, above == nil, top < aheadAbove { load(from: max(0, lo - Self.window), count: lo - max(0, lo - Self.window), above: true) }
        // Scrolled away from a window still to come: it's let go, and asked for again on return.
        if let c = below, table.contentSize.height - bottom > max(6 * screen, 2 * aheadBelow) { c.cancel(); below = nil }
        if let c = above, top > max(6 * screen, 2 * aheadAbove) { c.cancel(); above = nil }
    }

    private func load(from first: Int, count: Int, above isAbove: Bool) {
        guard count > 0, let doc = session.pagesDocument as? FfiDocument else { return }
        let cancel = Cancel(), gen = generation
        let setting = self.setting, colors = self.colors, traits = traitCollection
        if isAbove { above = cancel } else { below = cancel }
        DispatchQueue.global(qos: .userInitiated).async {
            let window = Flow.window(doc, first: first, count: count, cancel: cancel)
            let blocks = window?.blocks
            var setting = setting
            if setting.body == nil { setting.body = window?.bodySize }
            let made = blocks.map { Self.rows($0, runs: window?.runs ?? [], setting, colors: colors, traits: traits) }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    // A window no longer wanted (cancelled, or the flow moved on) gives up its place, so the
                    // next one can be asked for.
                    guard self.generation == gen, !cancel.isCancelled, let blocks, let made, isAbove ? first + count == self.lo : first == self.hi else {
                        if isAbove, self.above === cancel { self.above = nil }
                        if !isAbove, self.below === cancel { self.below = nil }
                        return
                    }
                    let rows = setting == self.setting ? made : self.make(blocks, runs: window?.runs ?? [])
                    let t0 = CACurrentMediaTime()
                    var t1 = t0, t2 = t0
                    defer {
                        let main = CACurrentMediaTime() - t0
                        Perf.busy += main
                        Perf.busiest = max(Perf.busiest, main)
                        let f = { (d: CFTimeInterval) in String(format: "%.1f", d * 1000) }
                        Perf.report("reading window above=\(isAbove) pages=\(count) blocks=\(blocks.count) main-ms=\(f(main)) insert-ms=\(f(t1 - t0)) trim-ms=\(f(t2 - t1)) rows=\(self.rows.count)")
                    }
                    if isAbove {
                        self.above = nil
                        self.insertAbove(rows)
                        self.lo = first
                    } else {
                        self.below = nil
                        let start = self.rows.count
                        self.rows += rows
                        UIView.performWithoutAnimation {
                            self.table.insertRows(at: (start..<self.rows.count).map { IndexPath(row: $0, section: 0) }, with: .none)
                        }
                        self.hi = first + count
                    }
                    t1 = CACurrentMediaTime()
                    self.trim()
                    t2 = CACurrentMediaTime()
                    self.loadMore()
                    self.searchChanged()
                }
            }
        }
    }

    /// Rows put in above the reader: the view moves down by their height in the same frame (its
    /// bounds, so a scroll in flight goes on).
    private func insertAbove(_ new: [Row]) {
        guard !new.isEmpty else { return }
        let added = new.reduce(0) { $0 + $1.height }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        adjusting = true
        defer { adjusting = false }
        UIView.performWithoutAnimation {
            rows.insert(contentsOf: new, at: 0)
            // Reloaded, not inserted: an insert sets up every row moving past the view (its text set,
            // new text views made, ~10-25 ms on an iPhone 17e); a reload sets only the rows in view,
            // and the view's rows are the same ones.
            table.reloadData()
            table.bounds.origin.y += added
            lastScroll?.y += added
            table.layoutIfNeeded()
            if let p = pending {
                let t = row(page: p.page, y: p.y)
                if scroll(toRow: t.row, fraction: t.fraction) { pending = nil }
            }
            layoutMarker()
        }
        CATransaction.commit()
    }

    /// Past `keptPages` flowed, the windows farthest from the reader go (above: the view moves up
    /// by their height in the same frame).
    private func trim() {
        guard hi - lo > Self.keptPages, let top = topPlace() else { return }
        let page = rows[top.row].block.page
        if page - lo > hi - page {
            let cut = lo + Self.window
            let n = rows.prefix { $0.block.page < cut }.count
            guard n > 0, n < top.row else { return }
            let removed = rows[..<n].reduce(0) { $0 + $1.height }
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            adjusting = true
            defer { adjusting = false }
            UIView.performWithoutAnimation {
                rows.removeFirst(n)
                // Reloaded, not deleted (as above: 30-60 ms a delete).
                table.reloadData()
                table.bounds.origin.y -= removed
                lastScroll?.y -= removed
                table.layoutIfNeeded()
                layoutMarker()
            }
            CATransaction.commit()
            lo = cut
        } else {
            let cut = hi - Self.window
            guard let first = rows.firstIndex(where: { $0.block.page >= cut }), first > top.row + 1 else { return }
            UIView.performWithoutAnimation {
                let gone = (first..<rows.count).map { IndexPath(row: $0, section: 0) }
                rows.removeSubrange(first...)
                table.deleteRows(at: gone, with: .none)
            }
            hi = cut
        }
    }

    // MARK: Places

    /// Row `i`, `fraction` down it, marked in the margin for 2 s (shown at once, then faded).
    private func mark(row i: Int, fraction: CGFloat) {
        marked = (rows[i].block.key, fraction)
        marker.layer.removeAllAnimations()
        marker.alpha = 1
        layoutMarker()
        let key = rows[i].block.key
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in
            guard let self, self.marked?.key == key else { return }
            UIView.animate(withDuration: 0.3, animations: { self.marker.alpha = 0 }) { _ in
                guard self.marked?.key == key, self.marker.alpha == 0 else { return }
                self.marked = nil
                self.marker.isHidden = true
            }
        }
    }

    /// The marker beside its lines (up to three, from the one at the place), wherever its row is now.
    private func layoutMarker() {
        guard let m = marked, let i = rows.firstIndex(where: { $0.block.key == m.key }) else {
            marker.isHidden = true
            return
        }
        let pad = style.padding(rows[i].block.kind, traits: traitCollection)
        let textHeight = max(rows[i].height - pad.top - pad.bottom + rows[i].trim, 1)
        let at = max(0, m.fraction * rows[i].height - pad.top)
        var top = at, line = (style.size(traitCollection) * 1.2).rounded()
        // The line there, as the text view laid it out.
        if let c = table.cellForRow(at: IndexPath(row: i, section: 0)) as? TextCell, c.textView.textStorage.length > 0 {
            let lm = c.textView.layoutManager
            let g = lm.glyphIndex(for: CGPoint(x: 1, y: min(at, textHeight - 1)), in: c.textView.textContainer)
            let frag = lm.lineFragmentUsedRect(forGlyphAt: g, effectiveRange: nil)
            top = frag.minY
            line = frag.height
        }
        let height = max(min(textHeight - top, line * 3), min(line, textHeight))
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        marker.frame = CGRect(x: max(4, leftMargin - 14), y: rowTop(i) + pad.top + top, width: 3, height: height)
        marker.isHidden = false
        CATransaction.commit()
    }

    /// The lines the top of the view shows on their page (up to three, page points), to mark there
    /// when going back to the pages.
    func pageMark() -> (page: Int, rect: CGRect)? {
        guard let (i, f) = topPlace() else { return nil }
        let b = rows[i].block
        let lines = b.source.flatMap { s in s.rects.map { (s.page, $0) } }
        guard !lines.isEmpty else {
            return b.region.map { ($0.page, CGRect(x: $0.rect.minX, y: $0.rect.minY, width: $0.rect.width, height: min($0.rect.height, 40))) }
        }
        let at = min(Int(f * CGFloat(lines.count)), lines.count - 1)
        let page = lines[at].0
        let shown = lines[at...].prefix { $0.0 == page }.prefix(3).map(\.1)
        return (page, shown.dropFirst().reduce(shown[0]) { $0.union($1) })
    }

    /// The row at the top of the view and how far down it the top is (0...1).
    func topPlace() -> (row: Int, fraction: CGFloat)? {
        guard !rows.isEmpty else { return nil }
        let top = table.contentOffset.y + table.adjustedContentInset.top
        var y: CGFloat = 0
        for (i, r) in rows.enumerated() {
            if y + r.height > top || i == rows.count - 1 { return (i, r.height > 0 ? min(max((top - y) / r.height, 0), 1) : 0) }
            y += r.height
        }
        return nil
    }

    /// The row holding page `page` at `y` (page points), and how far down it: the first block on
    /// the page whose lines reach `y`, the line there.
    private func row(page: Int, y: CGFloat) -> (row: Int, fraction: CGFloat) {
        let onPage = rows.indices.filter { i in rows[i].block.source.contains { $0.page == page } }
        for i in onPage {
            let lines = rows[i].block.source.flatMap(\.rects)
            guard let at = rows[i].block.source.firstIndex(where: { $0.page == page }) else { continue }
            let before = rows[i].block.source[..<at].reduce(0) { $0 + $1.rects.count }
            let here = rows[i].block.source[at].rects
            if let line = here.firstIndex(where: { $0.maxY > y }) {
                // A form's first lines: from its page's number, so its note shows.
                if i == onPage.first, before + line == 0, i > 0, case .page(_, true) = rows[i - 1].block.kind, rows[i - 1].block.page == page { return (i - 1, 0) }
                return (i, lines.isEmpty ? 0 : CGFloat(before + line) / CGFloat(lines.count))
            }
        }
        if let last = onPage.last { return (last, 0) }
        return (rows.firstIndex { $0.block.page >= page } ?? 0, 0)
    }

    private func rowTop(_ i: Int) -> CGFloat { rows[..<i].reduce(0) { $0 + $1.height } }

    /// Puts row `i` (`fraction` down it) at the top of the view, at once; false when the view's
    /// top couldn't go there (too little text above or below it).
    @discardableResult
    private func scroll(toRow i: Int, fraction: CGFloat) -> Bool {
        guard rows.indices.contains(i) else { return true }
        let inset = table.adjustedContentInset
        let y = rowTop(i) + fraction * rows[i].height - inset.top
        let maxY = max(-inset.top, table.contentSize.height - table.bounds.height + inset.bottom)
        let to = min(max(y, -inset.top), maxY)
        table.contentOffset = CGPoint(x: 0, y: to)
        return abs(to - y) < 1
    }

    /// The page and point the top of the view shows (page points), from the top row's lines.
    /// The page of the line at the middle of the view; at the top of the document, its first page
    /// (a short cover puts page 2 at the middle), and at its end, its last page (one shorter than
    /// half a screen never reaches the middle).
    private func middlePage() -> Int? {
        guard !rows.isEmpty else { return nil }
        let inset = table.adjustedContentInset
        if lo == 0, table.contentOffset.y <= -inset.top + 2, let first = rows.first { return first.block.source.first?.page ?? first.block.page }
        let maxY = table.contentSize.height - table.bounds.height + inset.bottom
        if hi >= session.document.pageCount, table.contentOffset.y >= maxY - 2, let last = rows.last { return last.block.source.last?.page ?? last.block.page }
        let mid = table.contentOffset.y + inset.top + (table.bounds.height - inset.top - inset.bottom) / 2
        var y: CGFloat = 0
        for r in rows {
            defer { y += r.height }
            guard y + r.height > mid else { continue }
            let lines = r.block.source.flatMap { s in s.rects.map { _ in s.page } }
            guard !lines.isEmpty else { return r.block.page }
            let f = r.height > 0 ? min(max((mid - y) / r.height, 0), 1) : 0
            return lines[min(Int(f * CGFloat(lines.count)), lines.count - 1)]
        }
        return rows.last?.block.page
    }

    func pagePlace() -> (page: Int, point: CGPoint)? {
        guard let (i, f) = topPlace() else { return nil }
        let b = rows[i].block
        let lines = b.source.flatMap { s in s.rects.map { (s.page, $0) } }
        guard !lines.isEmpty else { return (b.page, CGPoint(x: 0, y: 0)) }
        let (page, rect) = lines[min(Int(f * CGFloat(lines.count)), lines.count - 1)]
        return (page, rect.origin)
    }

    /// Goes to page `page` (at `point` when given): scrolled there if it's flowed, else flowed there.
    func show(page: Int, point: CGPoint?) {
        let y = point?.y ?? 0
        if page >= lo, page < hi, rows.contains(where: { $0.block.page == page }) {
            let t = row(page: page, y: y)
            pending = scroll(toRow: t.row, fraction: t.fraction) ? nil : (page, y)
            loadMore()
        } else {
            start(page: page, y: y)
        }
    }

    /// Pages moved (an edit, an undo): flowed again from the document as it is, at the same page.
    func pagesMoved() {
        // The document's figures again, when the viewer next asks.
        indexing?.cancel()
        indexing = nil
        figureIndex = nil
        let place = pagePlace()
        start(page: place?.page ?? session.currentPage, y: place?.point.y ?? 0)
    }

    // MARK: Search

    /// What's searched for (none: no highlights), and the current hit: its block and which of the
    /// query's occurrences in it.
    private var query = ""
    private var current: (key: String, occurrence: Int)?

    /// The session's search changed: every occurrence in the flow highlighted, the current hit
    /// more; with `reveal`, the current hit brought into view (its pages flowed first if need be).
    func searchChanged(reveal: Bool = false) {
        let was = query
        query = session.searched ? session.query.trimmingCharacters(in: .whitespacesAndNewlines) : ""
        // Nothing searched before or now: the rows are as they are.
        if was.isEmpty, query.isEmpty, current == nil { return }
        current = nil
        if !query.isEmpty, let (page, rects) = session.currentHitRects, let first = rects.first {
            let all = session.hits(on: page).hits
            // The block the hit is in (its lines meet the hit's), and which of its occurrences it is.
            let meets = { (b: FlowBlock, r: CGRect) in b.source.contains { $0.page == page && $0.rects.contains { $0.insetBy(dx: -1, dy: -1).intersects(r) } } }
            if let i = rows.firstIndex(where: { meets($0.block, first) }) {
                let before = all.prefix { $0.first != first }.filter { h in h.first.map { meets(rows[i].block, $0) } ?? false }.count
                current = (rows[i].block.key, before)
                if reveal { revealRow(i) }
            } else if reveal {
                // Not flowed yet: flowed from its page, then shown.
                start(page: page, y: first.minY)
                return
            }
        }
        for c in table.visibleCells {
            guard let tc = c as? TextCell, let ip = table.indexPath(for: c), rows.indices.contains(ip.row) else { continue }
            tc.set(highlighted(ip.row))
        }
    }

    /// The row's text with the query's occurrences marked (the current one more).
    private func highlighted(_ i: Int) -> NSAttributedString? {
        guard let t = text(at: i), !query.isEmpty else { return text(at: i) }
        let ranges = Self.occurrences(of: query, in: t.string)
        guard !ranges.isEmpty else { return t }
        let out = NSMutableAttributedString(attributedString: t)
        let isCurrent = current?.key == rows[i].block.key
        for (k, r) in ranges.enumerated() {
            out.addAttribute(.backgroundColor, value: isCurrent && k == current?.occurrence ? Palette.currentHit : Palette.hit, range: r)
        }
        return out
    }

    private static func occurrences(of q: String, in s: String) -> [NSRange] {
        let ns = s as NSString
        var out: [NSRange] = [], from = 0
        while from < ns.length {
            let r = ns.range(of: q, options: [.caseInsensitive, .diacriticInsensitive], range: NSRange(location: from, length: ns.length - from))
            guard r.location != NSNotFound else { break }
            out.append(r)
            from = r.location + max(r.length, 1)
        }
        return out
    }

    /// Row `i`'s current hit in view (a third of the way down), unless it's in view already.
    private func revealRow(_ i: Int) {
        guard let t = text(at: i) else {
            scroll(toRow: i, fraction: 0)
            return
        }
        let ranges = Self.occurrences(of: query, in: t.string)
        let at = ranges.indices.contains(current?.occurrence ?? -1) ? ranges[current!.occurrence].location : 0
        let fraction = t.length > 0 ? CGFloat(at) / CGFloat(t.length) : 0
        let y = rowTop(i) + fraction * rows[i].height
        let top = table.contentOffset.y + table.adjustedContentInset.top, bottom = table.contentOffset.y + table.bounds.height - table.adjustedContentInset.bottom
        guard y < top + 20 || y > bottom - 60 else { return }
        let inset = table.adjustedContentInset
        let visible = table.bounds.height - inset.top - inset.bottom
        let maxY = max(-inset.top, table.contentSize.height - table.bounds.height + inset.bottom)
        table.contentOffset.y = min(max(y - inset.top - visible / 3, -inset.top), maxY)
        loadMore()
    }

    // MARK: UITableView

    func tableView(_ t: UITableView, numberOfRowsInSection section: Int) -> Int { rows.count }

    func tableView(_ t: UITableView, heightForRowAt ip: IndexPath) -> CGFloat { rows[ip.row].height }

    func tableView(_ t: UITableView, cellForRowAt ip: IndexPath) -> UITableViewCell {
        let b = rows[ip.row].block
        if rows[ip.row].inside { return t.dequeueReusableCell(withIdentifier: "e", for: ip) }
        if let l = rows[ip.row].tiles {
            let c = t.dequeueReusableCell(withIdentifier: "g", for: ip) as! GalleryCell
            let i = ip.row
            let figures = l.run.figures.map { rows[i + $0].block }
            c.show(l, origin: CGPoint(x: leftMargin, y: style.padding(.figure, traits: traitCollection).top), figures: figures,
                   keys: zip(figures, l.tiles).map { regionKey($0, size: $1.size) }, captions: l.run.captions.map { $0.flatMap { text(at: i + $0) } },
                   shared: l.run.shared.flatMap { text(at: i + $0) }, colors: colors)
            c.onOpen = { [weak self] n in self?.openViewer(figures[n]) }
            for (f, frame) in zip(figures, l.tiles) {
                if let img = regionImage(f, size: frame.size), let k = regionKey(f, size: frame.size) { c.set(img, key: k) }
                if regionKey(f, size: frame.size).flatMap({ regions.object(forKey: $0 as NSString) }) == nil { render(f, size: frame.size, draft: abs(speed) > 2500) }
            }
            return c
        }
        if case let .page(empty, form) = b.kind {
            let c = t.dequeueReusableCell(withIdentifier: "m", for: ip) as! MarkerCell
            c.show(page: b.page, empty: empty, form: form, width: textWidth, colors: colors, style: style, traits: traitCollection)
            c.onPage = { [weak self] in self?.session.showPage(b.page, point: .zero) }
            return c
        }
        let pad = style.padding(b.kind, traits: traitCollection)
        if let r = b.region {
            let c = t.dequeueReusableCell(withIdentifier: "r", for: ip) as! RegionCell
            let row = ip.row
            let grid = rows[row].asText && b.kind == .table
            let size = grid ? TableGrid.size(b, font: gridFont, width: textWidth) : regionSize(r.rect)
            // A visible caption beside it (after a figure, before a table): the name doesn't repeat it.
            let captioned = [row - 1, row + 1].contains { rows.indices.contains($0) && rows[$0].block.kind == .caption }
            c.show(b, key: regionKey(b), frame: CGRect(x: grid ? leftMargin : leftMargin + (textWidth - size.width) / 2, y: pad.top, width: grid ? textWidth : size.width, height: size.height),
                   asText: grid, gridFont: gridFont, colors: colors, captioned: captioned)
            c.onPage = { [weak self] in self?.openPage(r.page, rect: r.rect) }
            c.onAsText = { [weak self] in self?.toggleAsText(b) }
            c.onGridScroll = { [weak self] x in
                self?.gridOffset[b.key] = x
                self?.table.textChanged()
            }
            c.onOpen = b.kind == .figure ? { [weak self] in self?.openViewer(b) } : nil
            if !grid, let img = regionImage(b) { c.set(img) } else if !grid { render(b, draft: abs(speed) > 2500) }
            return c
        }
        let c = t.dequeueReusableCell(withIdentifier: "t", for: ip) as! TextCell
        let level: Int? = switch b.kind { case .title: 1; case let .heading(l): l; default: nil }
        let box = textBox(ip.row)
        let shown = query.isEmpty ? text(at: ip.row) : highlighted(ip.row)
        c.show(box.width < textWidth ? Self.centred(shown) : shown, frame: CGRect(x: box.x, y: pad.top, width: box.width, height: rows[ip.row].height - pad.top - pad.bottom + rows[ip.row].trim), colors: colors, heading: level)
        c.textView.delegate = self
        return c
    }

    func tableView(_ t: UITableView, prefetchRowsAt ips: [IndexPath]) {
        for ip in ips where rows.indices.contains(ip.row) {
            for (b, size) in shown(ip.row) { render(b, size: size, draft: abs(speed) > 2500, priority: .high) }
        }
    }

    /// A table between its page region and its cells as text: measured again, the place kept.
    private func toggleAsText(_ b: FlowBlock) {
        guard let i = rows.firstIndex(where: { $0.block.region?.page == b.region?.page && $0.block.region?.rect == b.region?.rect }) else { return }
        let place = topPlace()
        rows[i].asText.toggle()
        measure(i)
        UIView.performWithoutAnimation { table.reloadRows(at: [IndexPath(row: i, section: 0)], with: .none) }
        if let place, place.row != i { scroll(toRow: place.row, fraction: place.fraction) }
    }

    /// A figure or table opened on its page (back to the pages, there).
    private func openPage(_ page: Int, rect: CGRect) {
        session.showPage(page, point: rect.origin)
    }

    // MARK: Pictures

    /// Every figure of the document in reading order, once known; the scan finding them.
    private var figureIndex: [FigureRef]?
    private var indexing: Cancel?
    private weak var viewer: ImageViewerController?

    /// The image viewer, at figure `b`: among the document's figures once they're known, the
    /// ones flowed till then.
    private func openViewer(_ b: FlowBlock) {
        guard let r = b.region, viewer == nil, let doc = session.pagesDocument as? FfiDocument else { return }
        let list = figureIndex ?? FigureRef.list(rows.map(\.block))
        guard let at = list.firstIndex(where: { $0.matches(page: r.page, rect: r.rect) }) else { return }
        let row = rows.firstIndex { $0.block.region?.page == r.page && $0.block.region?.rect == r.rect } ?? 0
        let rtl = rows.indices.contains(row) ? (rows[leadRow(row)].tiles?.rtl ?? Self.rightToLeft(rows, near: row)) : false
        let name = session.name
        let base = (name as NSString).pathExtension.lowercased() == "pdf" ? (name as NSString).deletingPathExtension : name
        let v = ImageViewerController(document: doc, figures: list, at: at, complete: figureIndex != nil, rtl: rtl, name: base)
        v.onShowOnPage = { [weak self] f in self?.openPage(f.page, rect: f.rect) }
        v.onClose = { [weak self] f in self?.returnTo(f, opened: r) }
        present(v, animated: false)
        viewer = v
        if figureIndex == nil { indexFigures() }
    }

    /// The document's figures found off the main thread, the viewer told.
    private func indexFigures() {
        guard indexing == nil, let doc = session.pagesDocument as? FfiDocument else { return }
        let cancel = Cancel()
        indexing = cancel
        DispatchQueue.global(qos: .utility).async {
            let all = FigureRef.all(doc, cancel: cancel)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard self.indexing === cancel else { return }
                    self.indexing = nil
                    guard let all else { return }
                    self.figureIndex = all
                    self.viewer?.setFigures(all, complete: true)
                }
            }
        }
    }

    /// The row that draws row `i`: the run's first figure for one inside a run.
    private func leadRow(_ i: Int) -> Int {
        guard rows[i].inside else { return i }
        for k in stride(from: i - 1, through: max(0, i - 64), by: -1) where (rows[k].tiles?.run.end ?? 0) > i - k { return k }
        return i
    }

    /// Back from the viewer: the picture it closed on brought into view if it's flowed, and
    /// VoiceOver's focus on its tile (else on the one it opened from).
    private func returnTo(_ f: FigureRef, opened: (page: Int, rect: CGRect)) {
        if figureView(page: f.page, rect: f.rect) == nil, let i = rows.firstIndex(where: { $0.block.region.map { f.matches(page: $0.page, rect: $0.rect) } == true }) {
            scroll(toRow: leadRow(i), fraction: 0)
            table.layoutIfNeeded()
        }
        let view = figureView(page: f.page, rect: f.rect) ?? figureView(page: opened.page, rect: opened.rect)
        DispatchQueue.main.async { UIAccessibility.post(notification: .screenChanged, argument: view) }
    }

    private func figureView(page: Int, rect: CGRect) -> UIView? {
        for c in table.visibleCells {
            if let g = c as? GalleryCell, let v = g.tile(page: page, rect: rect) { return v }
            if let r = c as? RegionCell, let v = r.picture(page: page, rect: rect) { return v }
        }
        return nil
    }

    /// The page marker after (or before) the row VoiceOver is on, at the top: the Pages rotor's.
    private func nextPage(_ p: UIAccessibilityCustomRotorSearchPredicate) -> UIAccessibilityCustomRotorItemResult? {
        var v = p.currentItem.targetElement as? UIView
        while let x = v, !(x is UITableViewCell) { v = x.superview }
        let from = (v as? UITableViewCell).flatMap { table.indexPath(for: $0)?.row } ?? table.indexPathsForVisibleRows?.first?.row ?? 0
        let order = p.searchDirection == .next ? Array(rows.indices.suffix(from: min(from + 1, rows.count))) : Array(rows.indices.prefix(from).reversed())
        guard let i = order.first(where: { if case .page = rows[$0].block.kind { true } else { false } }) else { return nil }
        let ip = IndexPath(row: i, section: 0)
        table.scrollToRow(at: ip, at: .top, animated: false)
        table.layoutIfNeeded()
        return table.cellForRow(at: ip).map { UIAccessibilityCustomRotorItemResult(targetElement: $0, targetRange: nil) }
    }

    // MARK: Links and footnotes

    func textView(_ textView: UITextView, primaryActionFor textItem: UITextItem, defaultAction: UIAction) -> UIAction? {
        guard case let .link(url) = textItem.content else { return defaultAction }
        switch url.scheme {
        case "note":
            let range = textItem.range
            return UIAction { [weak self, weak textView] _ in
                guard let self, let textView, let n = Int(url.absoluteString.dropFirst(5)) else { return }
                self.showNote(n, from: textView, range: range)
            }
        case "page":
            let parts = url.absoluteString.split(separator: ":")
            guard parts.count == 3, let p = Int(parts[1]) else { return nil }
            let top = CGFloat(Int(parts[2]) ?? 0)
            return UIAction { [weak self] _ in self?.session.go(to: .page(p, CGPoint(x: 0, y: top))) }
        default:
            // Checked again as it's opened (links are checked as they're read).
            return LinkPolicy.allowed(url.absoluteString) ? defaultAction : nil
        }
    }

    /// Footnote `n` in a popover by its mark (VoiceOver opening it in a text view).
    private func showNote(_ n: Int, from textView: UITextView, range: NSRange) {
        let glyphs = textView.layoutManager.glyphRange(forCharacterRange: range, actualCharacterRange: nil)
        let rect = textView.layoutManager.boundingRect(forGlyphRange: glyphs, in: textView.textContainer)
        showNote(n, at: textView.convert(rect, to: table))
    }

    /// Footnote `n` in a popover by its mark (`rect`, in the table): the note as the flow sets it.
    private func showNote(_ n: Int, at rect: CGRect) {
        guard let i = rows.firstIndex(where: { if case let .footnote(m, _) = $0.block.kind { return m == n } else { return false } }), let text = text(at: i) else { return }
        let note = NoteController(text: text, colors: colors, width: min(textWidth, 360))
        note.modalPresentationStyle = .popover
        note.overrideUserInterfaceStyle = overrideUserInterfaceStyle
        if let p = note.popoverPresentationController {
            p.sourceView = table
            p.sourceRect = rect.insetBy(dx: -6, dy: -6)
            p.permittedArrowDirections = [.up, .down]
            p.delegate = self
        }
        present(note, animated: false)
    }

    func adaptivePresentationStyle(for controller: UIPresentationController, traitCollection: UITraitCollection) -> UIModalPresentationStyle { .none }

    func scrollViewDidScroll(_ s: UIScrollView) {
        guard shown, !adjusting else { return }
        let now = CACurrentMediaTime(), y = table.contentOffset.y
        if let l = lastScroll, now - l.t > 0.004 { speed = min(max(speed * 0.5 + (y - l.y) / CGFloat(now - l.t) * 0.5, -20000), 20000) }
        lastScroll = (y, now)
        renderAhead()
        if marked != nil { layoutMarker() }
        // A figure or table on screen still waiting for its pixels.
        if table.visibleCells.contains(where: { ($0 as? RegionCell)?.waiting ?? false }) { Perf.blankFrames += 1 }
        // The title's page: the page at the middle of the view, as the pages' title has it (the
        // place kept is still the top line's).
        if let p = middlePage(), p != session.currentPage { session.currentPage = p }
        loadMore()
    }

    func scrollViewWillBeginDragging(_ s: UIScrollView) {
        pending = nil
        hitches.start()
    }

    func scrollViewDidEndDecelerating(_ s: UIScrollView) { scrollEnded() }
    func scrollViewDidEndDragging(_ s: UIScrollView, willDecelerate d: Bool) { if !d { scrollEnded() } }

    private func scrollEnded() {
        speed = 0
        lastScroll = nil
        sharpenVisible()
        hitches.stop("flow \(hi - lo)p \(rows.count)r")
        Perf.memory("flow")
        session.pageSettled()
    }
}

/// Measures text as the cells' text views lay it out (TextKit 1, no padding, no insets); one a
/// thread (a window's rows are measured off the main thread with their own).
private final class Sizer {
    private let storage = NSTextStorage()
    private let layout = NSLayoutManager()
    private let container = NSTextContainer(size: .zero)

    init() {
        container.lineFragmentPadding = 0
        layout.addTextContainer(container)
        storage.addLayoutManager(layout)
    }

    func height(_ s: NSAttributedString, width: CGFloat) -> CGFloat {
        container.size = CGSize(width: width, height: .greatestFiniteMagnitude)
        storage.setAttributedString(s)
        layout.ensureLayout(for: container)
        return ceil(layout.usedRect(for: container).height)
    }
}

/// A block's text: a text view (selectable, its links and footnote marks tappable, read by
/// VoiceOver), laid out as the sizer measured it.
final class TextCell: UITableViewCell {
    let textView = UITextView(usingTextLayoutManager: false)

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        selectionStyle = .none
        textView.isEditable = false
        textView.isSelectable = true
        // The flow's table selects across blocks and opens links: VoiceOver still reads (and
        // opens) this text, but touches go to the table.
        textView.isUserInteractionEnabled = false
        textView.isScrollEnabled = false
        textView.textContainerInset = .zero
        textView.textContainer.lineFragmentPadding = 0
        textView.backgroundColor = .clear
        textView.dataDetectorTypes = []
        contentView.addSubview(textView)
    }

    required init?(coder: NSCoder) { fatalError() }

    private weak var shown: NSAttributedString?

    func set(_ text: NSAttributedString?) {
        textView.attributedText = text
        shown = text
        textView.accessibilityValue = Self.spoken(text)
    }

    /// The text as VoiceOver says it: a footnote's mark as "Footnote" and the mark ("Footnote 4"), and what's
    /// marked `spokenAs` (a footnote's own mark, a list's bullet) as that; nil when it has neither
    /// (the text as it is).
    static func spoken(_ t: NSAttributedString?) -> String? {
        guard let t, t.length > 0 else { return nil }
        var out = "", changed = false
        let ns = t.string as NSString
        t.enumerateAttribute(.link, in: NSRange(location: 0, length: t.length)) { v, range, _ in
            if let u = v as? URL, u.scheme == "note" {
                out += " " + Strings.footnote(ns.substring(with: range).trimmingCharacters(in: .whitespaces)) + " "
                changed = true
                return
            }
            t.enumerateAttribute(.spokenAs, in: range) { s, r, _ in
                if let s = s as? String {
                    out += s
                    changed = true
                } else {
                    out += ns.substring(with: r)
                }
            }
        }
        return changed ? out : nil
    }

    /// `heading`: a title or heading's level, for VoiceOver's headings (the rotor moves between them).
    func show(_ text: NSAttributedString?, frame: CGRect, colors: ReadingStyle.Colors, heading: Int? = nil) {
        // The same text at the same size (a reload): left as it's laid out.
        if text == nil || text !== shown || textView.frame.size != frame.size { set(text) }
        textView.accessibilityTraits = heading == nil ? [] : .header
        textView.frame = frame
        textView.linkTextAttributes = [.foregroundColor: colors.ink, .underlineStyle: NSUnderlineStyle.single.rawValue]
    }
}

/// Between pages: the next page's number, small, between two hairlines.
final class MarkerCell: UITableViewCell {
    private let label = UILabel()
    private let left = UIView(), right = UIView()
    /// A page that's mostly a form: a note under its number, and Show on page.
    private let banner = UIView()
    private let bannerText = UILabel()
    private let pageButton = UIButton(type: .system)
    private var width: CGFloat = 0
    var onPage: (() -> Void)?

    nonisolated static func font(_ traits: UITraitCollection) -> UIFont {
        UIFontMetrics(forTextStyle: .caption2).scaledFont(for: .monospacedDigitSystemFont(ofSize: 11, weight: .regular), compatibleWith: traits)
    }

    nonisolated static func bannerFont(_ traits: UITraitCollection) -> UIFont {
        UIFontMetrics(forTextStyle: .footnote).scaledFont(for: .systemFont(ofSize: 13), compatibleWith: traits)
    }

    nonisolated private static func lineHeight(_ traits: UITraitCollection) -> CGFloat { ceil(font(traits).lineHeight) + 28 }
    nonisolated private static let inset: CGFloat = 12

    /// The row's height: the page's number between its rules, and for a form the note (the text's
    /// `width`) with Show on page under it.
    nonisolated static func height(_ style: ReadingStyle, traits: UITraitCollection, form: Bool = false, width: CGFloat = 0) -> CGFloat {
        guard form else { return lineHeight(traits) }
        let text = (Strings.pageForm as NSString).boundingRect(with: CGSize(width: max(width - 2 * inset, 1), height: .greatestFiniteMagnitude), options: .usesLineFragmentOrigin, attributes: [.font: bannerFont(traits)], context: nil)
        return lineHeight(traits) + inset + ceil(text.height) + RegionCell.controls + inset
    }

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        selectionStyle = .none
        label.textAlignment = .center
        label.adjustsFontForContentSizeCategory = true
        banner.layer.cornerRadius = 10
        bannerText.numberOfLines = 0
        bannerText.adjustsFontForContentSizeCategory = true
        pageButton.titleLabel?.adjustsFontForContentSizeCategory = true
        pageButton.contentHorizontalAlignment = .leading
        pageButton.addAction(UIAction { [weak self] _ in self?.onPage?() }, for: .primaryActionTriggered)
        banner.addSubview(bannerText)
        banner.addSubview(pageButton)
        for v in [left, right, label, banner] { contentView.addSubview(v) }
        isAccessibilityElement = true
    }

    required init?(coder: NSCoder) { fatalError() }

    func show(page: Int, empty: Bool, form: Bool = false, width: CGFloat = 0, colors: ReadingStyle.Colors, style: ReadingStyle, traits: UITraitCollection) {
        // Scaled fonts (not fixed to these traits), so they follow Dynamic Type as it changes.
        label.font = UIFontMetrics(forTextStyle: .caption2).scaledFont(for: .monospacedDigitSystemFont(ofSize: 11, weight: .regular))
        label.textColor = colors.faint
        label.text = empty ? "\(page + 1) · " + Strings.pageNoText : "\(page + 1)"
        left.backgroundColor = colors.line
        right.backgroundColor = colors.line
        let name = empty ? Strings.page(page + 1) + ", " + Strings.pageNoText : Strings.page(page + 1)
        accessibilityLabel = name
        banner.isHidden = !form
        self.width = width
        // A form's row: VoiceOver reads the number, the note, then Show on page.
        isAccessibilityElement = !form
        accessibilityElements = form ? [label, bannerText, pageButton] : nil
        label.isAccessibilityElement = form
        label.accessibilityLabel = name
        if form {
            banner.backgroundColor = colors.line.withAlphaComponent(0.08)
            bannerText.font = UIFontMetrics(forTextStyle: .footnote).scaledFont(for: .systemFont(ofSize: 13))
            bannerText.textColor = colors.muted
            bannerText.text = Strings.pageForm
            let font = UIFontMetrics(forTextStyle: .footnote).scaledFont(for: .systemFont(ofSize: 13, weight: .medium), compatibleWith: traits)
            pageButton.setAttributedTitle(NSAttributedString(string: Strings.showOnPage, attributes: [.font: font, .foregroundColor: colors.ink, .underlineStyle: NSUnderlineStyle.single.rawValue]), for: .normal)
        }
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        let b = contentView.bounds
        let w = min(b.width - 40, 680)
        let x = (b.width - w) / 2
        let top = CGRect(x: 0, y: 0, width: b.width, height: banner.isHidden ? b.height : Self.lineHeight(traitCollection))
        let size = label.sizeThatFits(CGSize(width: w, height: top.height))
        label.frame = CGRect(x: (b.width - size.width) / 2, y: (top.height - size.height) / 2, width: size.width, height: size.height)
        if !banner.isHidden {
            let i = Self.inset, bw = width > 0 ? width : w
            banner.frame = CGRect(x: (b.width - bw) / 2, y: top.height, width: bw, height: b.height - top.height - i)
            let t = bannerText.sizeThatFits(CGSize(width: bw - 2 * i, height: .greatestFiniteMagnitude))
            bannerText.frame = CGRect(x: i, y: i, width: bw - 2 * i, height: ceil(t.height))
            pageButton.frame = CGRect(x: i, y: bannerText.frame.maxY, width: max(pageButton.sizeThatFits(.zero).width, 44), height: RegionCell.controls)
        }
        let scale = window?.screen.scale ?? 2
        left.frame = CGRect(x: x, y: top.midY, width: max(0, label.frame.minX - 8 - x), height: 1 / scale)
        right.frame = CGRect(x: label.frame.maxX + 8, y: top.midY, width: max(0, x + w - label.frame.maxX - 8), height: 1 / scale)
    }
}

/// A region's pixels, for the cache.
final class RegionImage {
    let image: RenderedImage
    /// Drawn at one pixel a point while the view flew past.
    let draft: Bool
    init(_ image: RenderedImage, draft: Bool = false) {
        self.image = image
        self.draft = draft
    }
}

/// A figure or a table: its page region drawn at screen size (a tap opens the page there), or a
/// table's cells as text; a table's `As text` (or `As on the page`) and `Show on page` under it.
final class RegionCell: UITableViewCell {
    nonisolated static let controls: CGFloat = 44
    private let picture = UIView()
    private var grid: TableGrid?
    private let asTextButton = UIButton(type: .system), pageButton = UIButton(type: .system)
    private(set) var key: String?
    /// Shown as its page region with no pixels yet.
    var waiting: Bool { !picture.isHidden && picture.layer.contents == nil }
    var onPage: (() -> Void)?
    var onAsText: (() -> Void)?
    /// A table as text scrolled sideways (its cells' places in the selection move).
    var onGridScroll: ((CGFloat) -> Void)?
    /// A figure: a tap opens the image viewer (else the page, there).
    var onOpen: (() -> Void)?
    private var region: (page: Int, rect: CGRect)?

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        selectionStyle = .none
        picture.layer.contentsGravity = .resize
        picture.isAccessibilityElement = true
        picture.accessibilityTraits = [.image, .button]
        picture.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped)))
        contentView.addSubview(picture)
        for b in [asTextButton, pageButton] {
            b.titleLabel?.adjustsFontForContentSizeCategory = true
            contentView.addSubview(b)
        }
        asTextButton.addAction(UIAction { [weak self] _ in self?.onAsText?() }, for: .primaryActionTriggered)
        pageButton.addAction(UIAction { [weak self] _ in self?.onPage?() }, for: .primaryActionTriggered)
    }

    required init?(coder: NSCoder) { fatalError() }

    @objc private func tapped() { (onOpen ?? onPage)?() }

    /// Its picture, if it shows the figure at `rect` of `page`.
    func picture(page: Int, rect: CGRect) -> UIView? {
        guard !picture.isHidden, let r = region, r.page == page, abs(r.rect.minX - rect.minX) < 1, abs(r.rect.minY - rect.minY) < 1 else { return nil }
        return picture
    }

    /// `captioned`: a visible caption beside it, so its name is only "Figure, page 3" (the alt text
    /// only where there's no caption to read).
    func show(_ b: FlowBlock, key: String?, frame: CGRect, asText: Bool, gridFont: UIFont, colors: ReadingStyle.Colors, captioned: Bool = false) {
        self.key = key
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        picture.layer.contents = nil
        picture.backgroundColor = colors.line
        picture.frame = frame
        picture.isHidden = asText
        CATransaction.commit()
        let page = (b.region?.page ?? b.page) + 1
        let alt = b.alt.flatMap { $0.isEmpty || $0 == "Figure" ? nil : $0 }
        picture.accessibilityLabel = (b.kind == .table ? Strings.tablePage(page) : Strings.figurePage(page)) + (captioned || b.kind == .table ? "" : alt.map { ", " + $0 } ?? "")
        picture.accessibilityHint = b.kind == .figure ? Strings.openImage : Strings.showOnPage
        region = b.region
        grid?.removeFromSuperview()
        grid = nil
        if asText {
            let g = TableGrid(b, font: gridFont, colors: colors, width: frame.width)
            g.frame = frame
            g.onScroll = { [weak self] x in self?.onGridScroll?(x) }
            contentView.addSubview(g)
            grid = g
        }
        let isTable = b.kind == .table
        asTextButton.isHidden = !isTable
        pageButton.isHidden = !isTable
        guard isTable else { return }
        let font = UIFontMetrics(forTextStyle: .footnote).scaledFont(for: .systemFont(ofSize: 13, weight: .medium))
        for (btn, title) in [(asTextButton, asText ? Strings.asOnPage : Strings.asText), (pageButton, Strings.showOnPage)] {
            btn.setAttributedTitle(NSAttributedString(string: title, attributes: [.font: font, .foregroundColor: colors.muted, .underlineStyle: NSUnderlineStyle.single.rawValue]), for: .normal)
        }
        let y = frame.maxY
        let w1 = asTextButton.sizeThatFits(.zero).width, w2 = pageButton.sizeThatFits(.zero).width
        asTextButton.frame = CGRect(x: frame.minX, y: y, width: max(w1, 44), height: Self.controls)
        pageButton.frame = CGRect(x: asTextButton.frame.maxX + 16, y: y, width: max(w2, 44), height: Self.controls)
    }

    /// The region's pixels, at once.
    func set(_ img: RegionImage) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        picture.layer.contents = img.image.image
        picture.backgroundColor = img.image.solid.map { UIColor(cgColor: $0) } ?? .white
        CATransaction.commit()
    }
}

/// A table's cells as text: a grid, one line a cell, scrolling sideways when it's wider than the
/// text; header rows in bold.
final class TableGrid: UIScrollView {
    /// A text table set out: each of the core's cells (a merged one over its columns and rows), its
    /// text and frame, and the whole size.
    struct Layout {
        var cells: [(row: Int, text: String, frame: CGRect)] = []
        var size: CGSize = .zero
        var rtl = false
    }

    nonisolated private static let hpad: CGFloat = 16, vpad: CGFloat = 10

    nonisolated private static func bold(_ font: UIFont) -> UIFont { .systemFont(ofSize: font.pointSize, weight: .semibold) }

    nonisolated private static func textHeight(_ t: String, font: UIFont, width: CGFloat) -> CGFloat {
        guard !t.isEmpty else { return ceil(font.lineHeight) }
        return ceil((t as NSString).boundingRect(with: CGSize(width: max(width, 1), height: .greatestFiniteMagnitude), options: [.usesLineFragmentOrigin], attributes: [.font: font], context: nil).height) + 1
    }

    /// The core's grid (`cells` over its kept columns) measured: columns as wide as their longest
    /// cell when they all fit `width`; otherwise long cells wrap, each column giving up width in
    /// proportion to what it can spare down to its longest word (a word at most half the width:
    /// longer ones break). Only when the longest words alone are too wide does the table scroll
    /// sideways.
    nonisolated static func layout(_ b: FlowBlock, font: UIFont, width: CGFloat) -> Layout {
        let ncols = b.keptColumns, cells = b.cells.filter { $0.at < b.keptColumns }
        let nrows = cells.map { $0.row + $0.rows }.max() ?? 0
        guard nrows > 0, ncols > 0 else { return Layout() }
        let bold = Self.bold(font)
        func fontOf(_ r: Int) -> UIFont { r < b.headerRows ? bold : font }
        func cols(_ c: (row: Int, rows: Int, at: Int, cols: Int, text: String)) -> Range<Int> { c.at..<min(c.at + c.cols, ncols) }
        let cap = max(width * 0.5, 80)
        func one(_ t: String, _ f: UIFont) -> CGFloat { ceil((t as NSString).size(withAttributes: [.font: f]).width) }
        // The longest run a line can't break inside: lines break at spaces and after a dash or slash.
        func longestWord(_ t: String, _ f: UIFont) -> CGFloat {
            var longest: CGFloat = 0, run = ""
            for ch in t {
                if ch.isWhitespace {
                    longest = max(longest, one(run, f))
                    run = ""
                } else {
                    run.append(ch)
                    if "-–—/".contains(ch) {
                        longest = max(longest, one(run, f))
                        run = ""
                    }
                }
            }
            return min(max(longest, one(run, f)), cap)
        }
        // Each column: its longest cell on one line, and its longest word.
        var natural = [CGFloat](repeating: 0, count: ncols), least = natural
        for c in cells where c.cols == 1 && !c.text.isEmpty {
            natural[c.at] = max(natural[c.at], one(c.text, fontOf(c.row)))
            least[c.at] = max(least[c.at], longestWord(c.text, fontOf(c.row)))
        }
        // A merged cell's columns together hold its longest word, and its line where there's room.
        for c in cells where cols(c).count > 1 {
            let span = cols(c), gaps = hpad * CGFloat(span.count - 1)
            let need = longestWord(c.text, fontOf(c.row)) - (span.map { least[$0] }.reduce(0, +) + gaps)
            if need > 0 { for i in span { least[i] += need / CGFloat(span.count) } }
            let line = one(c.text, fontOf(c.row)) - (span.map { natural[$0] }.reduce(0, +) + gaps)
            if line > 0 { for i in span { natural[i] += line / CGFloat(span.count) } }
        }
        for c in 0..<ncols { natural[c] = max(natural[c], least[c]) }
        let room = width - hpad * CGFloat(ncols), most = natural.reduce(0, +), fewest = least.reduce(0, +)
        let w: [CGFloat]
        if most <= room {
            w = natural
        } else if fewest >= room {
            w = least
        } else {
            let k = (room - fewest) / (most - fewest)
            w = zip(least, natural).map { floor($0 + ($1 - $0) * k) }
        }
        var xs = [CGFloat](repeating: 0, count: ncols + 1)
        for c in 0..<ncols { xs[c + 1] = xs[c] + w[c] + hpad }
        func cellWidth(_ span: Range<Int>) -> CGFloat { max(xs[span.upperBound] - xs[span.lowerBound] - hpad, 0) }
        // Rows as tall as their tallest cell; a cell over several rows makes its last one taller if it needs to.
        var heights = [CGFloat](repeating: ceil(font.lineHeight) + vpad, count: nrows)
        for c in cells where c.rows == 1 {
            heights[c.row] = max(heights[c.row], textHeight(c.text, font: fontOf(c.row), width: cellWidth(cols(c))) + vpad)
        }
        for c in cells where c.rows > 1 {
            let last = min(c.row + c.rows, nrows)
            let need = textHeight(c.text, font: fontOf(c.row), width: cellWidth(cols(c))) + vpad - heights[c.row..<last].reduce(0, +)
            if need > 0 { heights[last - 1] += need }
        }
        var ys = [CGFloat](repeating: 0, count: nrows + 1)
        for r in 0..<nrows { ys[r + 1] = ys[r] + heights[r] }
        var out = Layout(size: CGSize(width: xs[ncols], height: ys[nrows]))
        // A right-to-left table's columns are in reading order: its first at the right.
        let rtl = ReadingStyle.rightToLeft(b.rows.joined().joined(separator: " "))
        out.rtl = rtl
        for c in cells {
            let span = cols(c), x = rtl ? xs[ncols] - xs[span.upperBound] : xs[span.lowerBound]
            out.cells.append((c.row, c.text, CGRect(x: x, y: ys[c.row], width: xs[span.upperBound] - xs[span.lowerBound], height: ys[min(c.row + c.rows, nrows)] - ys[c.row])))
        }
        return out
    }

    nonisolated static func size(_ b: FlowBlock, font: UIFont, width: CGFloat) -> CGSize { layout(b, font: font, width: width).size }

    private var rtl = false
    private var started = false
    /// Scrolled sideways: where to.
    var onScroll: ((CGFloat) -> Void)?

    override var contentOffset: CGPoint {
        didSet { if contentOffset.x != oldValue.x { onScroll?(contentOffset.x) } }
    }

    /// The cells that hold something, in the core's piece order (row by row, a merged cell where
    /// it starts), each its text (trimmed, as the core's) and its text's box in the grid.
    nonisolated static func texts(_ b: FlowBlock, layout: Layout, font: UIFont, color: UIColor) -> [(text: NSAttributedString, box: CGRect)] {
        let bold = Self.bold(font)
        return layout.cells.compactMap { cell in
            let t = cell.text.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !t.isEmpty else { return nil }
            let f = cell.row < b.headerRows ? bold : font
            let inner = cell.frame.width - hpad
            let p = NSMutableParagraphStyle()
            p.lineBreakMode = .byWordWrapping
            if layout.rtl {
                p.alignment = .right
                p.baseWritingDirection = .rightToLeft
            }
            let text = NSAttributedString(string: t, attributes: [.font: f, .foregroundColor: color, .paragraphStyle: p])
            return (text, CGRect(x: cell.frame.minX + hpad / 2, y: cell.frame.minY + vpad / 2, width: inner, height: textHeight(t, font: f, width: inner)))
        }
    }

    init(_ b: FlowBlock, font: UIFont, colors: ReadingStyle.Colors, width: CGFloat) {
        super.init(frame: .zero)
        showsHorizontalScrollIndicator = true
        let layout = Self.layout(b, font: font, width: width)
        rtl = layout.rtl
        // Each cell's text from the layout the selection measures (CellText), where it finds it.
        for (text, box) in Self.texts(b, layout: layout, font: font, color: colors.ink) {
            let v = CellText(frame: box)
            v.set(text, width: box.width)
            v.frame.size.height = max(box.height, v.layout?.height ?? 0)
            addSubview(v)
        }
        for cell in layout.cells {
            let line = UIView(frame: CGRect(x: cell.frame.minX, y: cell.frame.maxY - 0.5, width: cell.frame.width, height: 0.5))
            line.backgroundColor = colors.line
            addSubview(line)
        }
        contentSize = layout.size
        accessibilityContainerType = .dataTable
    }

    required init?(coder: NSCoder) { fatalError() }

    // Sideways, a right-to-left table starts at its first column, at the right. One that fits the
    // column doesn't scroll (its cells are text to select, from a long press in them).
    override func layoutSubviews() {
        super.layoutSubviews()
        let wide = contentSize.width > bounds.width + 0.5
        if isScrollEnabled != wide { isScrollEnabled = wide }
        if rtl, !started, bounds.width > 0 {
            started = true
            contentOffset.x = max(0, contentSize.width - bounds.width)
        }
    }
}

/// A footnote by its mark, in a popover: the note as the flow sets it.
final class NoteController: UIViewController {
    private let textView = UITextView(usingTextLayoutManager: false)

    init(text: NSAttributedString, colors: ReadingStyle.Colors, width: CGFloat) {
        super.init(nibName: nil, bundle: nil)
        textView.attributedText = text
        textView.isEditable = false
        textView.backgroundColor = .clear
        textView.textContainerInset = UIEdgeInsets(top: 14, left: 16, bottom: 14, right: 16)
        let fits = textView.sizeThatFits(CGSize(width: width, height: .greatestFiniteMagnitude))
        preferredContentSize = CGSize(width: width, height: min(fits.height, 360))
        view.backgroundColor = colors.background
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        textView.frame = view.bounds
        textView.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(textView)
    }
}

/// The flow in SwiftUI, over the pages.
struct FlowSurface: UIViewControllerRepresentable {
    let session: ReaderSession
    let style: ReadingStyle
    /// The file notices' and search's room under the top bar.
    var top: CGFloat = 0
    func makeUIViewController(context: Context) -> FlowController { FlowController(session: session) }
    func updateUIViewController(_ c: FlowController, context: Context) {
        c.setStyle(style)
        c.setStrip(top)
    }
}


// MARK: Selection

extension FlowController: FlowSelectionSource {
    /// The texts on the rows flowed, in reading order, where they're drawn: each block's text, a
    /// table's cells (shown as text, at its sideways scroll), a run of tiles' captions.
    func selectionUnits() -> [SelectionUnit] {
        var out: [SelectionUnit] = []
        var y: CGFloat = 0
        for i in rows.indices {
            let h = rows[i].height
            defer { y += h }
            if rows[i].inside { continue }
            let b = rows[i].block
            if let l = rows[i].tiles {
                let top = y + style.padding(.figure, traits: traitCollection).top
                func caption(_ o: Int, _ f: CGRect) {
                    guard let t = text(at: i + o) else { return }
                    let c = rows[i + o].block
                    out.append(SelectionUnit(key: c.key, text: t, frame: CGRect(x: leftMargin + f.minX, y: top + f.minY, width: f.width, height: f.height), pieces: ReadingStyle.pieces(c), block: c.flow))
                }
                for (n, o) in l.run.captions.enumerated() { if let o, let f = l.captions[n] { caption(o, f) } }
                if let o = l.run.shared, let f = l.shared { caption(o, f) }
                continue
            }
            if case .table = b.kind {
                guard rows[i].asText else { continue }
                let grid = TableGrid.layout(b, font: gridFont, width: textWidth)
                let x = leftMargin - (gridOffset[b.key] ?? (grid.rtl ? max(0, grid.size.width - textWidth) : 0))
                let top = y + style.padding(.table, traits: traitCollection).top
                for (n, cell) in TableGrid.texts(b, layout: grid, font: gridFont, color: colors.ink).enumerated() {
                    out.append(SelectionUnit(key: b.key + "#\(n)", text: cell.text, frame: cell.box.offsetBy(dx: x, dy: top), pieces: [(0, cell.text.length, n)], block: b.flow))
                }
                continue
            }
            guard b.region == nil, let t = text(at: i), t.length > 0 else { continue }
            let pad = style.padding(b.kind, traits: traitCollection)
            let box = textBox(i)
            out.append(SelectionUnit(key: b.key, text: box.width < textWidth ? Self.centred(t) ?? t : t, frame: CGRect(x: box.x, y: y + pad.top, width: box.width, height: h - pad.top - pad.bottom + rows[i].trim),
                                     pieces: ReadingStyle.pieces(b), block: b.flow))
        }
        return out
    }

    /// Copy as every platform copies it (reader_flow_copy), off the main thread: the plain text and
    /// the HTML (tables and lists kept, pasted into Pages, Word or Notes) on the pasteboard together.
    func copyText(from: ReaderFlowPlace, to: ReaderFlowPlace) {
        guard let doc = session.pagesDocument as? FfiDocument else { return }
        DispatchQueue.global(qos: .userInitiated).async {
            var t: OpaquePointer?, h: OpaquePointer?
            guard reader_flow_copy(doc.handle, from, to, nil, &t, &h) == READER_STATUS_OK else { return }
            func string(_ s: OpaquePointer?) -> String? {
                guard let s else { return nil }
                defer { reader_string_free(s) }
                var n = 0
                guard let p = reader_string_utf8(s, &n) else { return nil }
                return String(decoding: UnsafeBufferPointer(start: p, count: n), as: UTF8.self)
            }
            let text = string(t), html = string(h)
            DispatchQueue.main.async {
                var item: [String: Any] = [:]
                if let text, !text.isEmpty { item[UTType.utf8PlainText.identifier] = text }
                if let html, !html.isEmpty { item[UTType.html.identifier] = html }
                if !item.isEmpty { UIPasteboard.general.items = [item] }
            }
        }
    }

    /// A link tapped in the text: a footnote's mark opens the note by it, a page link goes there, a
    /// web address opens (checked again as it's opened).
    func open(link url: URL, at rect: CGRect) {
        switch url.scheme {
        case "note":
            if let n = Int(url.absoluteString.dropFirst(5)) { showNote(n, at: rect) }
        case "page":
            let parts = url.absoluteString.split(separator: ":")
            guard parts.count == 3, let p = Int(parts[1]) else { return }
            session.go(to: .page(p, CGPoint(x: 0, y: CGFloat(Int(parts[2]) ?? 0))))
        default:
            if LinkPolicy.allowed(url.absoluteString) { UIApplication.shared.open(url) }
        }
    }
}
