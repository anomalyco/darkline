import UIKit
import UniformTypeIdentifiers

/// The page surface: a UIKit scroll view whose content holds the pages, laid out from their sizes
/// before any pixel exists (`PageLayout`: one column, or a spread where the view is wide enough).
/// Each page shows a cheap preview at once and sharp tiles for the zoom on top; a pinch or a new
/// layout scales what's there until the sharp tiles cover the view, and only then are the old ones
/// let go, so nothing goes blank or flashes. Rendering runs on `TileStore`'s workers; page views
/// are pooled, so a thousand-page document costs what a screen does.
@MainActor
final class ReaderController: UIViewController, UIScrollViewDelegate, UIGestureRecognizerDelegate, UIPointerInteractionDelegate {
    let session: ReaderSession
    private var doc: PdfDocument { session.document }
    private var sizes: [CGSize]
    private let scroll = PageScrollView()
    private let content = UIView()
    /// Where the reader came back from reading mode, marked in the margin for a moment.
    private let placeMarker = UIView()
    private var pageLayout = PageLayout.empty
    /// Each page's frame in the content at zoom 1.
    private var frames: [CGRect] { pageLayout.frames }
    /// Content points a page point at zoom 1.
    private var fit: CGFloat { pageLayout.zoom }
    private var laidOut: CGSize = .zero
    private(set) var pageTheme: PageTheme
    /// Darkens what's under it without changing its colours (Dim pages).
    private let dimmer = UIView()
    private static let dimming: CGFloat = 0.4
    private var views: [Int: PageView] = [:]
    private var spare: [PageView] = []
    private var store: TileStore { session.store }
    /// The sharp tiles' scale, in 1/64 pixels a page point.
    private var level = 0
    private var zooming = false
    private let hitches = HitchMeter()
    /// Pages' text and links read from the core, the most recently read kept (`remember`).
    private var texts: [Int: PageText] = [:]
    private var links: [Int: [PageLink]] = [:]
    private var textOrder: [Int] = []
    private var linkOrder: [Int] = []
    private static let textsKept = 16
    private static let linksKept = 32
    private lazy var selection = SelectionDriver(host: self, document: doc)
    private lazy var markup = MarkupDriver(host: self)
    /// Notes' markers and bubbles.
    private(set) lazy var notes = NoteDriver(host: self)
    private let fieldTap = UITapGestureRecognizer()
    private lazy var fieldEditor = FieldEditor(host: self)
    private lazy var textEditor = TextEditor(host: self)
    /// Text boxes typed where they sit.
    lazy var textBox = TextBoxEditor(host: self)
    /// Pages' video and sound: their badges, the video playing, full screen.
    private(set) lazy var media = MediaDriver(host: self)
    /// The pages' 3D models: their pills, and the viewer they open.
    private(set) lazy var models = Model3DDriver(host: self)
    private var firstPixels = false
    private var firstSharp = false
    private var initialPage: Int?
    /// The picker's delegate while a document link's file is being chosen.
    private var remotePicker: RemotePicker?
    /// A presentation being made ready (its first page rendering): another isn't started.
    private var presenting = false


    init(session: ReaderSession) {
        self.session = session
        pageTheme = PageThemePrefs.resolve(override: session.pageThemeOverride,
                                           appDark: PageThemePrefs.appDark(systemDark: UITraitCollection.current.userInterfaceStyle == .dark))
        sizes = session.sizes
        initialPage = session.currentPage
        super.init(nibName: nil, bundle: nil)
        dimmer.isHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = canvasColour
        scroll.frame = view.bounds
        scroll.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        scroll.delegate = self
        scroll.minimumZoomScale = 1
        scroll.maximumZoomScale = 8
        scroll.contentInsetAdjustmentBehavior = .automatic
        scroll.showsHorizontalScrollIndicator = false
        scroll.backgroundColor = canvasColour
        // The system's hard edge under the top bar: its words stay legible over a white page in dark.
        scroll.topEdgeEffect.style = .hard
        scroll.addSubview(content)
        view.addSubview(scroll)
        // Pages read left to right whatever the interface's direction.
        content.semanticContentAttribute = .forceLeftToRight
        scroll.onAccessibilityScroll = { [weak self] in self?.voiceOverScroll($0) ?? false }
        // VoiceOver's rotor: Pages, a page at a time, landing on its name.
        scroll.accessibilityCustomRotors = [UIAccessibilityCustomRotor(name: Strings.pages) { [weak self] search in
            MainActor.assumeIsolated {
                guard let self else { return nil }
                self.turn(search.searchDirection == .next ? 1 : -1)
                self.announced = self.session.currentPage
                guard let v = self.views[self.session.currentPage] else { return nil }
                return UIAccessibilityCustomRotorItemResult(targetElement: v.headingElement, targetRange: nil)
            }
        }]
        scroll.addInteraction(UIPointerInteraction(delegate: self))

        let double = UITapGestureRecognizer(target: self, action: #selector(doubleTap(_:)))
        double.numberOfTapsRequired = 2
        let single = UITapGestureRecognizer(target: self, action: #selector(singleTap(_:)))
        single.require(toFail: double)
        // A form's field takes its tap at once: no wait for a second tap, no zoom on it.
        fieldTap.addTarget(self, action: #selector(fieldTapped(_:)))
        for g in [double, single, fieldTap] as [UIGestureRecognizer] {
            g.delegate = self
            scroll.addGestureRecognizer(g)
        }
        // Over the pages and the canvas, under the selection's handles; touches go through.
        dimmer.backgroundColor = .black
        dimmer.alpha = Self.dimming
        dimmer.isUserInteractionEnabled = false
        dimmer.frame = view.bounds
        dimmer.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        view.addSubview(dimmer)
        selection.install(in: view, scroll: scroll)
        markup.install(in: view, scroll: scroll)
        markup.changed(scroll: scroll)

        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(memoryWarning), name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardChanged(_:)), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        center.addObserver(self, selector: #selector(backgrounded), name: UIApplication.didEnterBackgroundNotification, object: nil)
        center.addObserver(self, selector: #selector(voiceOverChanged), name: UIAccessibility.voiceOverStatusDidChangeNotification, object: nil)
        store.onReady = { [weak self] in self?.deliver($0) }
        session.surface = self
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        focus()
        // Back from the full-screen player.
        media.fullScreenEnded()
    }

    /// Fit page rather than fit width.
    private var fitPage = PageLayout.fitsPage

    /// The zoom an iPad tab opens at (its own, kept with it), until the pages are moved.
    private lazy var startZoom: CGFloat? = session.startZoom.flatMap { $0 > 1.01 ? min(CGFloat($0), scroll.maximumZoomScale) : nil }

    /// Fit width or Fit page: laid out again at once, the reading place kept.
    func setFitPage(_ on: Bool) {
        guard on != fitPage else { return }
        fitPage = on
        guard laidOut.width > 0 else { return }
        let anchor = readingAnchor()
        layout()
        if let anchor { restore(anchor) }
    }

    private var canvasColour: UIColor {
        pageTheme.isDark ? Palette.canvas.resolvedColor(with: UITraitCollection(userInterfaceStyle: .dark)) : Palette.canvas
    }

    func setPageColours(theme: PageTheme, dimmed: Bool) {
        dimmer.isHidden = theme.isDark || !dimmed
        guard theme != pageTheme else { return }
        pageTheme = theme
        store.purge { $0.theme == theme }
        guard isViewLoaded else { return }
        view.backgroundColor = canvasColour
        scroll.backgroundColor = canvasColour
        for v in views.values { v.setPageTheme(theme) }
        selection.setPageTheme(theme)
        fieldEditor.pageColoursChanged()
        textEditor.pageColoursChanged()
        textBox.pageColoursChanged()
        update()
    }

    /// Native editor previews only: keep dark ink legible without changing the field or box style.
    func editorInk(_ rgb: (Float, Float, Float)) -> (Float, Float, Float) {
        guard pageTheme.isDark else { return rgb }
        let lift = max(0, 0.91 - max(rgb.0, rgb.1, rgb.2))
        return (rgb.0 + lift, rgb.1 + lift, rgb.2 + lift)
    }

    /// The pages take the keyboard: arrows, space and Page Up and Down move through them.
    func focus() { scroll.becomeFirstResponder() }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        let size = view.bounds.size
        guard size.width > 0, size != laidOut else { return }
        // A new size (rotation, Split View, Stage Manager) keeps the line under the bars where it was.
        let anchor = laidOut.width > 0 ? readingAnchor() : nil
        layout()
        // A tab's zoom, kept with its place through the first layouts, until the pages are moved.
        if let z = startZoom {
            scroll.zoomScale = z
            level = levelFor(zoom: z)
        }
        if let anchor {
            restore(anchor)
        } else if let page = initialPage, let y = session.startOffset {
            restore(Anchor(page: page, y: CGFloat(y)))
        } else {
            show(page: initialPage ?? 0, point: nil)
        }
        initialPage = nil
    }

    // MARK: Layout

    private func layout() {
        laidOut = view.bounds.size
        let size = view.bounds.size
        let rot = PageLayout.normalizedRotation(session.viewRotation)
        let perRow = PageLayout.perRow(sizes, view: size, hints: doc.layoutHints, rotation: rot)
        let inset = scroll.adjustedContentInset
        scroll.zoomScale = 1
        // Without the room made while typing (makeTypingRoom): the pages fit the view, not what the keyboard leaves.
        let viewHeight = size.height - inset.top - inset.bottom + scroll.contentInset.bottom
        pageLayout = PageLayout(sizes: sizes, zoom: PageLayout.fitZoom(sizes, width: size.width, perRow: perRow, height: fitPage ? viewHeight : nil, rotation: rot),
                                viewport: CGSize(width: size.width, height: viewHeight),
                                scale: screenScale, arrange: PageLayout.arrange(perRow: perRow, hints: doc.layoutHints), rotation: rot)
        content.frame = CGRect(origin: .zero, size: pageLayout.size)
        scroll.contentSize = pageLayout.size
        // Pages on screen stay, their tiles scaled, until the sharp ones for the new size arrive.
        for (i, v) in views {
            let pageSize: CGSize? = sizes.indices.contains(i) ? sizes[i] : nil
            v.resize(frame: frames[i], scale: fit, rotation: rot, pageSize: pageSize)
            applyHighlights(v)
        }
        level = levelFor(zoom: 1)
        update()
    }

    /// The whole-document view rotation changed: the page point under the viewport's centre stays
    /// at the centre after the layout, clamped to what the scroll view can reach.
    func viewRotationChanged() {
        guard isViewLoaded, laidOut.width > 0, !frames.isEmpty else { return }
        let anchor = centerAnchor()
        layout()
        if let anchor { restore(anchor) }
        selection.placeHandles()
        markup.place()
        fieldEditor.place()
        textEditor.place()
        textBox.place()
    }

    private struct RotationAnchor {
        let page: Int
        let point: CGPoint
    }

    private func centerAnchor() -> RotationAnchor? {
        guard !frames.isEmpty else { return nil }
        let vis = visibleRect
        let center = CGPoint(x: vis.midX, y: vis.midY)
        let page = pageLayout.pageAt(center)
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return nil }
        let f = frames[page]
        let p = CGPoint(x: min(max(center.x, f.minX), f.maxX), y: min(max(center.y, f.minY), f.maxY))
        let display = CGPoint(x: (p.x - f.minX) / fit, y: (p.y - f.minY) / fit)
        return RotationAnchor(page: page, point: PageLayout.displayToPage(display, size: sizes[page], rotation: pageLayout.rotation))
    }

    private func restore(_ a: RotationAnchor) {
        guard frames.indices.contains(a.page), sizes.indices.contains(a.page) else { return }
        let f = frames[a.page]
        let d = PageLayout.pageToDisplay(a.point, size: sizes[a.page], rotation: pageLayout.rotation)
        let c = CGPoint(x: f.minX + d.x * fit, y: f.minY + d.y * fit)
        let p = content.convert(c, to: scroll)
        let inset = scroll.adjustedContentInset
        let x = scroll.contentOffset.x + p.x - scroll.bounds.midX
        let y = scroll.contentOffset.y + p.y - scroll.bounds.midY
        let maxX = max(0, scroll.contentSize.width - scroll.bounds.width)
        let minY = -inset.top
        let maxY = max(minY, scroll.contentSize.height - scroll.bounds.height + inset.bottom)
        scroll.contentOffset = CGPoint(x: min(max(x, 0), maxX), y: min(max(y, minY), maxY))
        update()
    }

    /// Pages were added, removed or moved (an edit, or its undo): every page drawn again from the
    /// document as edited, its text and links read again, laid out at the session's page.
    /// `map` says, for each page now, the page it was (nil: new); the reader stays where it was:
    /// on the same page, as far down it, as a share of its height (a turned page's height
    /// changes), the space above a page's top kept as it was.
    func pagesMoved(_ map: [Int?]) {
        let place = readingPlace()
        let fallback = session.currentPage
        textEditor.close()
        textEditor.placeLeaving()
        markup.unpick()
        selection.reset(document: doc)
        session.media.pagesMoved(map)
        store.purge { _ in false }
        for v in views.values { recycle(v) }
        views = [:]
        texts = [:]
        links = [:]
        textOrder = []
        linkOrder = []
        sizes = session.sizes
        // Laying out reads the page under the old offset in the new layout (another page now):
        // the place is put back after it.
        layout()
        if let place, let now = map.firstIndex(where: { $0 == place.page }) {
            restore(page: now, share: place.share, above: place.above)
        } else {
            show(page: fallback, point: nil)
        }
    }

    /// The page under the top bar, how far down it as a share of its height, and how far above
    /// its top (in the gap before it, content points), at zoom 1.
    private func readingPlace() -> (page: Int, share: CGFloat, above: CGFloat)? {
        guard !frames.isEmpty else { return nil }
        let top = (scroll.contentOffset.y + scroll.adjustedContentInset.top) / scroll.zoomScale
        let page = pageLayout.pageAt(y: top)
        let f = frames[page]
        return (page, max(0, top - f.minY) / max(f.height, 1), min(0, top - f.minY))
    }

    private func restore(page: Int, share: CGFloat, above: CGFloat) {
        guard frames.indices.contains(page) else { return }
        let f = frames[page], inset = scroll.adjustedContentInset
        let y = f.minY + above + share * f.height - inset.top
        scroll.contentOffset = CGPoint(x: 0, y: min(max(y, -inset.top), max(-inset.top, scroll.contentSize.height - scroll.bounds.height + inset.bottom)))
        update()
    }

    /// The pages' exact sizes came (a long document's): laid out again, the reading place kept.
    func sizesChanged() {
        let anchor = readingAnchor()
        sizes = session.sizes
        layout()
        if let anchor { restore(anchor) }
    }

    /// Where the reader is: the page under the top bar, and the page point there.
    private struct Anchor {
        let page: Int
        let y: CGFloat
    }

    /// Where the reader is, to open there next time.
    var readingPosition: (page: Int, offset: Double)? {
        readingAnchor().map { ($0.page, Double($0.y)) }
    }

    private func readingAnchor() -> Anchor? {
        guard !frames.isEmpty else { return nil }
        let z = scroll.zoomScale
        let top = (scroll.contentOffset.y + scroll.adjustedContentInset.top) / z
        let page = pageLayout.pageAt(y: top)
        return Anchor(page: page, y: (top - frames[page].minY) / fit)
    }

    private func restore(_ a: Anchor) {
        guard frames.indices.contains(a.page) else { return }
        let inset = scroll.adjustedContentInset, z = scroll.zoomScale
        let y = (frames[a.page].minY + a.y * fit) * z - inset.top
        // Zoomed in (a tab's zoom), the page's middle.
        let x = z > 1.01 ? max(0, (frames[a.page].midX * z - scroll.bounds.width / 2)) : 0
        scroll.contentOffset = CGPoint(x: min(x, max(0, scroll.contentSize.width - scroll.bounds.width)), y: min(max(y, -inset.top), max(-inset.top, scroll.contentSize.height - scroll.bounds.height + inset.bottom)))
        update()
    }

    /// Where the pages are, for the iPad's tabs: the page under the top bar, how far down it
    /// (0..1), and the zoom (1: fit).
    var camera: Tabs.Camera? {
        guard let a = readingAnchor(), sizes.indices.contains(a.page) else { return nil }
        let h = PageLayout.rotatedSize(sizes[a.page], rotation: pageLayout.rotation).height
        let share = min(max(a.y / max(h, 1), 0), 1)
        return Tabs.Camera(page: UInt32(a.page), offset: Float(share), zoom: Float(scroll.zoomScale))
    }

    /// Every page in view has its image (a tab shown again: its first frame is right).
    var drawn: Bool {
        !frames.isEmpty && pages(meeting: visibleRect).allSatisfy { views[$0]?.hasPreview == true }
    }

    /// What's under the top bar (its height; 0 without it): the iPad's tab strip and the file notices
    /// (`FileNotices`). The pages start under it, the line read under the bars staying where it was
    /// as it comes and goes.
    func setStrip(_ height: CGFloat) {
        let delta = height - additionalSafeAreaInsets.top
        guard delta != 0 else { return }
        additionalSafeAreaInsets.top = height
        guard laidOut.width > 0 else { return }
        view.layoutIfNeeded()
        scroll.contentOffset.y -= delta
        update()
    }

    private var screenScale: CGFloat { view.window?.screen.scale ?? traitCollection.displayScale }

    private func levelFor(zoom: CGFloat) -> Int { Tiles.level(fit: fit, screenScale: screenScale, zoom: zoom) }

    private var previewScale: CGFloat { Tiles.previewScale(fit: fit, screenScale: screenScale) }

    /// The pages whose rows meet `rect` (content, zoom 1).
    private func pages(meeting rect: CGRect) -> Range<Int> { pageLayout.range(rect.minY, rect.maxY) }

    private var visibleRect: CGRect { scroll.convert(scroll.bounds, to: content) }

    // MARK: Pages and tiles

    private func update() {
        guard !frames.isEmpty else { return }
        let vis = visibleRect
        let near = vis.insetBy(dx: 0, dy: -vis.height)
        let range = pages(meeting: near)
        for (i, v) in views where !range.contains(i) {
            recycle(v)
            views[i] = nil
        }
        wants.removeAll(keepingCapacity: true)
        var added = false
        for i in range {
            let v = views[i] ?? dequeue()
            if views[i] == nil {
                v.setPageTheme(pageTheme)
                v.show(page: i, frame: frames[i], scale: fit, count: frames.count, rotation: pageLayout.rotation, pageSize: sizes[i])
                views[i] = v
                applyHighlights(v)
                added = true
            }
            // Previews come before sharp tiles: by distance alone, at a tenth of it.
            let rev = session.revision(of: i)
            if !v.hasPreview || v.previewRev != rev {
                wants.append(.init(key: Tiles.previewKey(i, rev: rev, theme: pageTheme), priority: distance(frames[i], vis) / 10))
            }
        }
        if added {
            pagesChanged()
            selection.refresh()
            for i in range { session.loadFields(i) }
        }
        if !zooming {
            // A tile's layer holds its image whatever the store's budget: zoomed in, panning about a
            // page mounted every tile it passed (8x on an iPad: hundreds of megabytes the store's
            // eviction and a memory warning's trim couldn't reach). Those a screen or more away go.
            unmountTiles(outside: vis.insetBy(dx: -vis.width, dy: -vis.height))
            let sharp = vis.insetBy(dx: 0, dy: -vis.height / 2)
            for i in pages(meeting: sharp) {
                guard let v = views[i] else { continue }
                for key in neededTiles(i, in: sharp) where v.tiles[key] == nil {
                    let r = contentRect(local: Tiles.frame(key, sizes[i], fit: fit), page: i)
                    wants.append(.init(key: key, priority: distance(r, vis)))
                }
            }
        }
        let kept = store.sync(wants) { work($0) }
        if !kept.isEmpty { show(kept) }
        media.scrolled(visible: vis)
        layoutNotes()
        trackPage(vis)
        if scroll.isDragging || scroll.isDecelerating, pages(meeting: vis).contains(where: { views[$0].map { !$0.hasPreview } ?? true }) {
            Perf.blankFrames += 1
        }
    }

    /// When the last scroll stopped, until every page in view is sharp (a perf line).
    private var landed: CFTimeInterval?

    private func checkLanded() {
        guard let t0 = landed else { return }
        let vis = visibleRect
        for i in pages(meeting: vis) {
            guard let v = views[i], neededTiles(i, in: vis).allSatisfy({ v.tiles[$0] != nil }) else { return }
        }
        landed = nil
        Perf.report("landed sharp-ms=\(String(format: "%.1f", (CACurrentMediaTime() - t0) * 1000))")
    }

    /// What's wanted this frame (kept between frames, so asking allocates nothing).
    private var wants: [TileStore.Want] = []

    /// The render for `key`: a page's preview, or a tile at its level.
    /// Renders come from the document as edited (`pagesDocument`); text, links and selections
    /// from the one opened (an annotation doesn't change the text).
    private func work(_ key: TileStore.Key) -> TileStore.Work {
        Tiles.work(session.pagesDocument, key, sizes[key.page], previewScale: previewScale)
    }

    /// Finished renders, a batch at a time.
    private func deliver(_ batch: [(TileStore.Key, RenderedImage)]) {
        Perf.measure { show(batch) }
    }

    /// Puts images on their pages in one transaction; each page touched settles once.
    private func show(_ images: [(TileStore.Key, RenderedImage)]) {
        var touched = Set<Int>()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (key, image) in images {
            guard let v = views[key.page], v.page == key.page else { continue }
            guard key.theme == pageTheme, key.rev == session.revision(of: key.page) else { continue }
            if key.level == TileStore.preview {
                guard !v.hasPreview || v.previewRev != key.rev else { continue }
                v.setPreview(image, rev: key.rev)
                if !firstPixels, frames[key.page].intersects(visibleRect) {
                    firstPixels = true
                    Perf.firstPage(sharp: false, opened: session.opened, pages: frames.count)
                }
            } else if key.level == level {
                v.addTile(key, image: image, frame: Tiles.frame(key, sizes[key.page], fit: fit), z: 2)
                touched.insert(key.page)
            }
        }
        // Settled in the same transaction: what the tiles replace (a field's text view) goes with them.
        for p in touched { settle(p) }
        CATransaction.commit()
        checkLanded()
    }

    private func dequeue() -> PageView {
        let v = spare.popLast() ?? PageView(frame: .zero)
        content.addSubview(v)
        return v
    }

    private func recycle(_ v: PageView) {
        v.removeFromSuperview()
        v.removeTiles { _ in true }
        spare.append(v)
    }

    /// The tiles mounted on the pages in view that don't meet `area` (content, zoom 1) go.
    private func unmountTiles(outside area: CGRect) {
        for (i, v) in views where frames.indices.contains(i) && !v.tiles.isEmpty {
            let size = sizes[i]
            v.removeTiles { !contentRect(local: Tiles.frame($0, size, fit: fit), page: i).intersects(area) }
        }
    }

    /// The tiles at the current level covering `area`'s part of page `i`.
    private func neededTiles(_ i: Int, in area: CGRect) -> [TileStore.Key] {
        Tiles.needed(i, page: frames[i], size: sizes[i], level: level, fit: fit, in: area, rev: session.revision(of: i), theme: pageTheme, rotation: pageLayout.rotation)
    }

    /// A page view's local rectangle (unrotated page points at `fit`) in the content at zoom 1.
    private func contentRect(local r: CGRect, page: Int) -> CGRect {
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return .null }
        let raw = CGRect(x: r.minX / fit, y: r.minY / fit, width: r.width / fit, height: r.height / fit)
        let d = PageLayout.rectToDisplay(raw, size: sizes[page], rotation: pageLayout.rotation)
        let f = frames[page]
        return CGRect(x: f.minX + d.minX * fit, y: f.minY + d.minY * fit, width: d.width * fit, height: d.height * fit)
    }

    /// An edit redrew these parts of pages (their revisions just went up): the kept tiles they
    /// don't touch go on under the new revision; those they touch, and the pages' previews, are
    /// rendered again from the edited document, the old ones shown until the new ones cover them.
    func redraw(_ dirty: [DocumentEdit.Dirty]) {
        for (page, parts) in Dictionary(grouping: dirty, by: \.page) where sizes.indices.contains(page) {
            let rev = session.revision(of: page), size = sizes[page]
            let whole = parts.contains { $0.whole }
            let carry = { (k: TileStore.Key) -> TileStore.Key? in
                guard k.rev == rev - 1, k.level != TileStore.preview, !whole else { return nil }
                let r = Tiles.pageRect(k, size)
                guard !parts.contains(where: { $0.rect.insetBy(dx: -2, dy: -2).intersects(r) }) else { return nil }
                var carried = k
                carried.rev = rev
                return carried
            }
            store.rekey(page: page, carry)
            views[page]?.rekeyTiles(carry)
        }
        update()
        for p in Set(dirty.map(\.page)) { settle(p) }
        markup.refresh()
    }

    /// The layers changed (every page's revision just went up): the kept images, all of the old
    /// state, go; each page shown keeps its old tiles and preview until the new ones cover them (no
    /// blank frame). The text and links are read again (a hidden layer's words and links are gone).
    func layersChanged() {
        texts = [:]
        textOrder = []
        links = [:]
        linkOrder = []
        store.purge { _ in false }
        for v in views.values { v.forgetDescription() }
        update()
        pagesChanged()
        selection.refresh()
    }

    func pageView(_ page: Int) -> PageView? { views[page] }

    /// Settles page `page` if its tiles for the current revision cover the view already.
    func settleNow(_ page: Int) { settle(page) }

    /// Draw on or off, another tool picked up, or Highlight on or off.
    func markupChanged() {
        markup.changed(scroll: scroll)
        selection.setHighlighting(session.highlighting)
    }

    /// An edit brought last time's unsaved edits back instead of being made: said, until dismissed,
    /// over whatever is presented (a sheet the edit came from included).
    func sayRestoredFirst() {
        var top: UIViewController = self
        while let p = top.presentedViewController, !p.isBeingDismissed { top = p }
        let a = UIAlertController(title: nil, message: Strings.restoredFirst, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: Strings.ok, style: .default))
        top.present(a, animated: true)
    }

    /// Marks the text selected, if there is any (Highlight with a selection).
    func markSelection(_ kind: DocumentEdit.Kind) -> Bool { selection.markNow(kind) }

    /// Text is selected (the selection's commands are offered).
    var hasSelection: Bool { selection.isActive }

    /// Edit text: the paragraph or line where the selection starts (`area`, page points, of `page`)
    /// changed in place; `shown` hears when it's on screen.
    func editText(page: Int, area: CGRect, shown: (@MainActor () -> Void)? = nil) { textEditor.begin(page: page, area: area, shown: shown) }

    /// Edit text with the selection's line, if text is selected (the command).
    func editSelectedText() -> Bool { selection.editText() }

    /// Edit text's Done: the line set, or the bar's message dismissed.
    func finishTextEdit() { textEditor.finish() }

    /// Edit text ended for something else to be typed in (TextEditor.end).
    func endTextEdit() { textEditor.end() }

    /// The bar's other answers while a paragraph is changed.
    enum TextEditorAction { case fit, overlap, cancel, oneLine, split, join }

    func textEditorAction(_ a: TextEditorAction) {
        switch a {
        case .fit: textEditor.fitParagraph()
        case .overlap: textEditor.overlapParagraph()
        case .cancel: textEditor.close()
        case .oneLine: textEditor.oneLine()
        case .split: textEditor.split()
        case .join: textEditor.join()
        }
    }

    /// A note's or text box's text changed: the picked one's frame follows.
    func annotationChanged() { markup.refresh() }

    /// The topmost annotation of `kind` on `page` (one just placed) picked.
    func pickNewest(page: Int, kind: DocumentEdit.Kind) { markup.pickNewest(page: page, kind: kind) }

    /// Annotation `id` of `page` picked (a text box just typed in).
    func pickAnnotation(page: Int, id: UInt64) { markup.pick(page: page, id: id) }

    /// The image just put on `page` picked, to move.
    func pickNewestImage(page: Int) { markup.pickNewestImage(page: page) }

    /// Once the current level covers the visible part of page `i`, earlier levels' tiles go.
    private func settle(_ i: Int) {
        guard let v = views[i] else { return }
        let vis = visibleRect
        let needed = neededTiles(i, in: vis)
        guard needed.allSatisfy({ v.tiles[$0] != nil }) else { return }
        let level = self.level, rev = session.revision(of: i)
        v.removeTiles { $0.level != level || $0.rev != rev }
        v.dropOverlays(through: rev)
        fieldEditor.settled(page: i, revision: rev)
        textEditor.settled(page: i, revision: rev)
        textBox.settled(page: i, revision: rev)
        if !firstSharp, !needed.isEmpty {
            firstSharp = true
            Perf.firstPage(sharp: true, opened: session.opened, pages: frames.count)
            Perf.memory("first-page")
            session.firstPageShown()
        }
    }

    private func distance(_ r: CGRect, _ vis: CGRect) -> Double {
        let dy = max(0, max(r.minY - vis.maxY, vis.minY - r.maxY))
        let dx = max(0, max(r.minX - vis.maxX, vis.minX - r.maxX))
        return Double(dx + dy) + Double(abs(r.midY - vis.midY)) / 100
    }

    private func trackPage(_ vis: CGRect) {
        guard !frames.isEmpty else { return }
        let top = pageLayout.pageAt(y: vis.minY)
        let probe = vis.minY + min(vis.height * 0.3, frames[top].height * 0.5)
        let p = pageLayout.pageAt(y: probe)
        if p != session.currentPage { session.currentPage = p }
    }

    @objc private func memoryWarning() {
        // A tab out of sight trims as its tabs say (`trimHidden`).
        guard !hiddenTab else { return }
        trim()
        Perf.memory("warning")
    }

    /// The iPad's tab these pages are is out of sight (its pages kept for showing it again).
    var hiddenTab = false {
        didSet { if !hiddenTab, oldValue { update() } }
    }

    /// Memory is short and this tab is out of sight: every sharp tile goes, with the text and links
    /// read; the pages in view keep their previews (in their views), so showing it again is never
    /// blank. Its document and edits stay.
    func trimHidden() {
        for v in views.values { v.removeTiles { _ in true } }
        store.purge { _ in false }
        texts = [:]
        textOrder = []
        links = [:]
        linkOrder = []
        session.media.trim(keeping: shownPages)
        models.trim(keeping: shownPages)
    }

    /// In the background only what's on screen stays (the system's snapshot shows it).
    @objc private func backgrounded() {
        session.media.backgrounded()
        trim()
        // Once the trim (off the main thread) has let go.
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { Perf.memory("background") }
    }

    /// Lets go of every tile not on screen, the text and links read, and (`core`) the core's caches.
    func trim(core: Bool = true) {
        // Only what's on screen stays mounted (and so kept): the rest would hold its images.
        if !frames.isEmpty { unmountTiles(outside: visibleRect) }
        let shown = Set(views.flatMap { $0.value.tiles.keys })
        store.purge { shown.contains($0) }
        texts = [:]
        textOrder = []
        links = [:]
        linkOrder = []
        session.media.trim(keeping: shownPages)
        models.trim(keeping: shownPages)
        if core { Core.trim() }
    }

    // MARK: Moving

    /// Puts page `page` (at `point`, page points, when given) at the top of the view, at once.
    /// Lines `rect` (page points) on page `page` marked in the margin beside them for 2 s (shown
    /// at once, then faded): where reading mode's view was.
    func markPlace(page: Int, rect: CGRect) {
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return }
        let f = frames[page], z = max(scroll.zoomScale, 0.01)
        if placeMarker.superview == nil {
            placeMarker.backgroundColor = Palette.accent
            placeMarker.layer.zPosition = 10
            placeMarker.isAccessibilityElement = false
            content.addSubview(placeMarker)
        }
        placeMarker.layer.removeAllAnimations()
        placeMarker.alpha = 1
        placeMarker.isHidden = false
        // In the page's margin, just left of the lines (the content view is zoomed: 3 points wide on screen).
        let d = PageLayout.rectToDisplay(rect, size: sizes[page], rotation: pageLayout.rotation)
        let r = CGRect(x: f.minX + d.minX * fit, y: f.minY + d.minY * fit, width: d.width * fit, height: d.height * fit)
        placeMarker.frame = CGRect(x: max(f.minX + 2 / z, r.minX - 9 / z), y: r.minY, width: 3 / z, height: max(r.height, 12 / z))
        placeMarker.layer.cornerRadius = 1.5 / z
        let at = placeMarker.frame
        DispatchQueue.main.asyncAfter(deadline: .now() + 2) { [weak self] in
            guard let self, self.placeMarker.frame == at else { return }
            UIView.animate(withDuration: 0.3, animations: { self.placeMarker.alpha = 0 }) { _ in
                if self.placeMarker.frame == at, self.placeMarker.alpha == 0 { self.placeMarker.isHidden = true }
            }
        }
    }

    func show(page: Int, point: CGPoint?) {
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return }
        let z = scroll.zoomScale
        let f = frames[page]
        let inset = scroll.adjustedContentInset
        let d = point.map { PageLayout.pageToDisplay($0, size: sizes[page], rotation: pageLayout.rotation) }
        var y = (f.minY + (d?.y ?? 0) * fit) * z - inset.top - (point == nil ? PageLayout.gap : 24)
        y = min(max(y, -inset.top), max(-inset.top, scroll.contentSize.height - scroll.bounds.height + inset.bottom))
        var x = scroll.contentOffset.x
        if let d, z > 1.01 {
            x = min(max(0, (f.minX + d.x * fit) * z - 24), scroll.contentSize.width - scroll.bounds.width)
        }
        scroll.contentOffset = CGPoint(x: x, y: y)
        update()
        announcePage()
    }

    /// The next or previous row's first page, at the top, at once (keys, VoiceOver).
    func turn(_ by: Int) {
        guard !frames.isEmpty else { return }
        let row = pageLayout.row(of: session.currentPage)
        let target = by > 0 ? row.upperBound : pageLayout.row(of: max(row.lowerBound - 1, 0)).lowerBound
        show(page: min(max(target, 0), frames.count - 1), point: nil)
    }

    enum Zoom { case zoomIn, zoomOut, fit }

    /// Zooms about the middle of the view (the menu bar's and the keyboard's zoom).
    func zoom(_ z: Zoom) {
        let target: CGFloat = switch z {
        case .zoomIn: min(scroll.zoomScale * 1.25, scroll.maximumZoomScale)
        case .zoomOut: max(scroll.zoomScale / 1.25, 1)
        case .fit: 1
        }
        let vis = visibleRect
        let w = scroll.bounds.width / target, h = scroll.bounds.height / target
        scroll.zoom(to: CGRect(x: vis.midX - w / 2, y: vis.midY - h / 2, width: w, height: h), animated: true)
    }

    // MARK: Presentation

    /// Presentation from the page in view, over everything, once its first page is drawn (the
    /// pages stay as they are meanwhile); back at the page it reached.
    func startPresentation() {
        guard !presenting, presentedViewController == nil, let window = view.window else { return }
        presenting = true
        let start = session.readingText ? session.flow?.pagePlace()?.page ?? session.currentPage : presentationStart
        PresentationController.prepare(session: session, page: start, window: window, onExit: { [weak self] page, then in
            guard let self else { return }
            self.session.land(on: page)
            self.focus()
            then?()
        }, then: { [weak self] c in
            // Not presenting any more (dismissPresentation): its document closed while it got ready.
            guard let self, self.presenting else { return }
            self.presenting = false
            guard self.view.window != nil, self.presentedViewController == nil else { return }
            self.present(c, animated: false)
        })
    }

    /// The presentation ended at once, without landing anywhere: its document is closing.
    func dismissPresentation() {
        presenting = false
        guard let p = presentedViewController as? PresentationController else { return }
        p.end()
        dismiss(animated: false)
    }

    /// The page read: the one at the line under the top bar, or the next once less than half of it
    /// is left below that line (the page counter's page is the one nearest the middle).
    private var presentationStart: Int {
        guard let a = readingAnchor() else { return session.currentPage }
        let height = frames[a.page].height / fit
        return a.y > height / 2 && a.page + 1 < frames.count ? a.page + 1 : a.page
    }

    // MARK: Links to other documents

    /// A document link's file, on a platform that reaches only what the person picks: the question
    /// naming it, and its answer, the picker (at the document's folder), the file chosen opened at
    /// the link's destination.
    func askRemote(_ target: RemoteDestination) {
        var top: UIViewController = self
        while let p = top.presentedViewController { top = p }
        let a = UIAlertController(title: Strings.gotorSandboxedTitle(target.fileName), message: Strings.gotorSandboxedBody, preferredStyle: .alert)
        a.addAction(UIAlertAction(title: Strings.cancel, style: .cancel))
        let pick = UIAlertAction(title: Strings.gotorSandboxedPick, style: .default) { [weak self] _ in self?.pickRemote(target) }
        a.addAction(pick)
        a.preferredAction = pick
        // The theme's accent, not the app's neutral accent colour.
        a.view.tintColor = Palette.adaptiveAccent
        top.present(a, animated: true)
    }

    private func pickRemote(_ target: RemoteDestination) {
        let picker = UIDocumentPickerViewController(forOpeningContentTypes: FileName.openPdfTypes)
        picker.allowsMultipleSelection = false
        picker.directoryURL = session.url.deletingLastPathComponent()
        let delegate = RemotePicker { [weak self] url in
            guard let self else { return }
            self.remotePicker = nil
            if let url { self.session.onOpenRemote?(url, target) }
        }
        remotePicker = delegate
        picker.delegate = delegate
        var top: UIViewController = self
        while let p = top.presentedViewController { top = p }
        top.present(picker, animated: true)
    }

    // MARK: Keys

    override var keyCommands: [UIKeyCommand]? {
        let keys: [(String, UIKeyModifierFlags, Selector)] = [
            (UIKeyCommand.inputRightArrow, [], #selector(nextPage)),
            (UIKeyCommand.inputLeftArrow, [], #selector(previousPage)),
            // ⌘= as well as ⌘+ (the View menu's), as on a keyboard without Shift.
            ("=", .command, #selector(zoomInKey)),
            (UIKeyCommand.inputEscape, [], #selector(escape)),
        ]
        var commands = keys.map { input, flags, action in
            let k = UIKeyCommand(input: input, modifierFlags: flags, action: action)
            k.wantsPriorityOverSystemBehavior = true
            return k
        }
        // The iPad's tabs: ⌃Tab and ⌃⇧Tab, as well as the View menu's ⇧⌘] and ⇧⌘[ (Tab moves the focus,
        // so these keys need the pages' priority over it).
        if session.onStepTab != nil {
            let tabKeys: [(UIKeyModifierFlags, String, Selector)] = [(.control, Strings.showNextTab, #selector(nextTab)), ([.control, .shift], Strings.showPreviousTab, #selector(previousTab))]
            for (flags, title, action) in tabKeys {
                let k = UIKeyCommand(title: title, action: action, input: "\t", modifierFlags: flags)
                k.wantsPriorityOverSystemBehavior = true
                commands.append(k)
            }
        }
        return commands
    }

    @objc private func nextTab() { session.onStepTab?(1) }
    @objc private func previousTab() { session.onStepTab?(-1) }

    @objc private func nextPage() { turn(1) }
    @objc private func previousPage() { turn(-1) }
    @objc private func zoomInKey() { zoom(.zoomIn) }

    @objc private func escape() {
        if textEditor.isEditing {
            textEditor.close()
        } else if session.tool != nil || session.highlighting {
            session.endTools()
        } else if markup.picked != nil {
            markup.unpick()
        } else if selection.isActive {
            selection.clear()
        } else if session.media.clip != nil {
            session.media.stop()
        } else if session.searchShown {
            session.searchShown = false
        } else if session.readingText {
            // Reading mode: back to the page (the desktop's key).
            session.setReadingText(false)
        }
    }

    // MARK: VoiceOver

    /// VoiceOver's three-finger scroll: a row at a time, saying which page.
    private func voiceOverScroll(_ d: UIAccessibilityScrollDirection) -> Bool {
        switch d {
        case .up, .previous: turn(-1)
        case .down, .next: turn(1)
        default: return false
        }
        UIAccessibility.post(notification: .pageScrolled, argument: Strings.pageOfCount(session.currentPage + 1, frames.count))
        announced = session.currentPage
        return true
    }

    /// The page last said to VoiceOver.
    private var announced = -1

    /// Says the page the reader is on, once it's settled on a new one (VoiceOver only).
    private func announcePage() {
        guard UIAccessibility.isVoiceOverRunning, session.currentPage != announced else { return }
        announced = session.currentPage
        UIAccessibility.post(notification: .announcement, argument: Strings.pageOfCount(session.currentPage + 1, frames.count))
    }

    @objc private func voiceOverChanged() { pagesChanged() }

    /// The pages on screen changed: VoiceOver gets them in order, each with its lines and links.
    private func pagesChanged() {
        guard UIAccessibility.isVoiceOverRunning else { return }
        let shown = views.keys.sorted().compactMap { views[$0] }
        content.accessibilityElements = shown
        for v in shown where !v.described { describe(v) }
        UIAccessibility.post(notification: .layoutChanged, argument: nil)
    }

    private func describe(_ v: PageView) {
        let page = v.page
        withText(page) { [weak self] t in
            self?.withLinks(page) { links in
                guard let self, v.page == page, !v.described else { return }
                v.describe(lines: Self.lines(t), links: links.map { l in
                    (self.label(l, t), l.rect, { @MainActor [weak self] in self?.session.follow(l) })
                })
            }
        }
    }

    /// A page's text a line at a time, with each line's area.
    private static func lines(_ t: PageText) -> [(String, CGRect)] {
        var out: [(String, CGRect)] = []
        var start = 0
        for i in t.words.indices where i == t.words.count - 1 || t.words[i + 1].line != t.words[i].line {
            let words = t.words[start...i]
            let rect = words.dropFirst().reduce(words.first!.rect) { $0.union($1.rect) }
            let text = t.string(words.first!.chars.lowerBound..<words.last!.chars.upperBound)
            if !text.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty { out.append((text, rect)) }
            start = i + 1
        }
        return out
    }

    /// What a link says: the text under it, else where it goes.
    private func label(_ l: PageLink, _ t: PageText) -> String {
        let under = t.words.filter { $0.rect.intersects(l.rect) }
        if let first = under.first, let last = under.last {
            let s = t.string(first.chars.lowerBound..<last.chars.upperBound).trimmingCharacters(in: .whitespacesAndNewlines)
            if !s.isEmpty { return s }
        }
        return switch l.destination {
        case let .page(p, _): Strings.linkToPage(p + 1)
        case let .url(u): Strings.linkToSite(u.host() ?? u.absoluteString)
        case .model: Strings.scene3dOpen
        case let .named(a): a.name
        case let .remote(r): r.file
        case let .disallowedUri(u): u
        case let .submit(s): s.host
        case let .launch(t): t
        }
    }

    // MARK: Pointer

    func pointerInteraction(_ interaction: UIPointerInteraction, regionFor request: UIPointerRegionRequest, defaultRegion: UIPointerRegion) -> UIPointerRegion? {
        guard let (page, point) = pagePoint(request.location) else { return nil }
        if let l = links[page]?.first(where: { $0.rect.contains(point) }) {
            return UIPointerRegion(rect: viewRect(l.rect, page), identifier: "link \(page) \(l.rect)")
        }
        if links[page] == nil { withLinks(page) { _ in } }
        guard let t = texts[page] else {
            withText(page) { _ in }
            return nil
        }
        guard let w = t.words.first(where: { $0.rect.insetBy(dx: -2, dy: -2).contains(point) }) else { return nil }
        return UIPointerRegion(rect: viewRect(w.rect, page), identifier: "text \(page) \(w.line)")
    }

    func pointerInteraction(_ interaction: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        guard let id = region.identifier as? String else { return nil }
        if id.hasPrefix("link") { return UIPointerStyle(shape: .roundedRect(region.rect, radius: 4)) }
        return UIPointerStyle(shape: .verticalBeam(length: region.rect.height), constrainedAxes: [])
    }

    /// A page-space rectangle in the content at zoom 1, in its displayed orientation.
    func pageRectInContent(_ r: CGRect, page: Int) -> CGRect {
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return .null }
        let d = PageLayout.rectToDisplay(r, size: sizes[page], rotation: pageLayout.rotation)
        let f = frames[page]
        return CGRect(x: f.minX + d.minX * fit, y: f.minY + d.minY * fit, width: d.width * fit, height: d.height * fit)
    }

    /// A page-space rectangle in the scroll view's coordinates.
    private func viewRect(_ r: CGRect, _ page: Int) -> CGRect {
        let c = pageRectInContent(r, page: page)
        return c.isNull ? .null : content.convert(c, to: scroll)
    }

    /// Makes the current search hit visible if it isn't.
    func revealCurrentHit() {
        // While reading, the flow shows it.
        if session.readingText, let flow = session.flow { return flow.searchChanged(reveal: true) }
        guard let (page, rects) = session.currentHitRects, let first = rects.first else { return }
        let r = pageRectInContent(first, page: page)
        if !r.isNull, !visibleRect.insetBy(dx: 0, dy: 40).contains(r) {
            let d = PageLayout.rectToDisplay(first, size: sizes[page], rotation: pageLayout.rotation)
            let at = PageLayout.displayToPage(CGPoint(x: d.minX, y: max(0, d.minY - 60)), size: sizes[page], rotation: pageLayout.rotation)
            show(page: page, point: at)
        }
        updateHighlights()
    }

    /// Page `page` is on screen or about to be (it has a view).
    func showing(_ page: Int) -> Bool { views[page] != nil }

    func updateHighlights() {
        for v in views.values { applyHighlights(v) }
        session.flow?.searchChanged(reveal: false)
    }

    private func applyHighlights(_ v: PageView) {
        let h = session.hits(on: v.page)
        v.setHits(h.hits, current: h.current)
        v.setSelection(selection.rects[v.page] ?? [])
        let fields = session.fields(on: v.page) ?? []
        let typing = session.typing.flatMap { $0.page == v.page ? $0.field.rect : nil }
        let refused = session.typing.flatMap { session.scripts.error(for: $0.field.name) } != nil
        v.setFields(fields.filter { $0.fillable && $0.kind != .signature }.map(\.rect), focused: typing, refused: refused)
        media.layout(v)
    }

    /// The page views made (on screen or about to be), for the media driver.
    var pageViews: Dictionary<Int, PageView>.Values { views.values }

    /// Page `page`'s displayed frame in the content at zoom 1, if it's a page.
    func pageFrame(_ page: Int) -> CGRect? { frames.indices.contains(page) ? frames[page] : nil }

    /// Content points a page point at zoom 1.
    var pageScale: CGFloat { fit }

    /// The pages' zoom now.
    var pageZoom: CGFloat { scroll.zoomScale }

    /// The whole document's view rotation now, in degrees clockwise.
    var pageRotation: Int { pageLayout.rotation }

    /// Page `page`'s fields were read (or changed): their tint and the one typed in.
    func fieldsChanged(_ page: Int) {
        if let v = views[page] { applyHighlights(v) }
    }

    /// Typing in a field on the page (FieldEditor), ended, and a field's text sent.
    func beginTyping(_ entry: FieldEntry) {
        makeTypingRoom()
        fieldEditor.begin(entry)
    }
    func endTyping() {
        fieldEditor.end()
        makeTypingRoom()
    }
    func fieldSent(_ entry: FieldEntry, revision: Int?) { fieldEditor.sent(entry, revision: revision) }
    /// The field typed in put back as it was (its error's Cancel).
    func revertTyping() { fieldEditor.revert() }
    /// A field's scripts refused what was typed, or that error went: said under the field, its
    /// outline in the danger colour.
    func fieldErrorChanged() {
        fieldEditor.errorChanged()
        if let t = session.typing { fieldsChanged(t.page) }
    }

    /// A view over the pages, in the scroll view: right above them (the scroll view keeps views of
    /// its own above).
    func addOverPages(_ v: UIView) { scroll.insertSubview(v, aboveSubview: content) }

    /// `r` (page points) of `page`, in the scroll view.
    func rectInScroll(_ r: CGRect, page: Int) -> CGRect { viewRect(r, page) }

    /// Page `page`, in the scroll view.
    func pageInScroll(_ page: Int) -> CGRect {
        frames.indices.contains(page) ? content.convert(frames[page], to: scroll) : .null
    }

    /// Zooms to `scale` (the zoom's own motion) with `rect` (page points) of `page` in the middle
    /// of what shows above the keyboard and the bar over it.
    func zoom(to scale: CGFloat, showing rect: CGRect, page: Int) {
        guard frames.indices.contains(page), sizes.indices.contains(page) else { return }
        let top = scroll.adjustedContentInset.top
        let bottom = (keyboardTop ?? view.bounds.maxY - scroll.safeAreaInsets.bottom) - 72
        let mid = view.convert(CGPoint(x: view.bounds.midX, y: (top + bottom) / 2), to: scroll)
        let at = CGPoint(x: mid.x - scroll.bounds.minX, y: mid.y - scroll.bounds.minY)
        let d = PageLayout.rectToDisplay(rect, size: sizes[page], rotation: pageLayout.rotation)
        let c = CGPoint(x: frames[page].minX + d.midX * fit, y: frames[page].minY + d.midY * fit)
        scroll.zoom(to: CGRect(x: c.x - at.x / scale, y: c.y - at.y / scale, width: scroll.bounds.width / scale, height: scroll.bounds.height / scale), animated: true)
    }

    /// The pages on screen have their fields read (the session's begun).
    func loadVisibleFields() {
        for i in views.keys { session.loadFields(i) }
    }

    /// The keyboard's top in the view (its height off the bottom), for keeping a field in view.
    private var keyboardTop: CGFloat?

    @objc private func keyboardChanged(_ n: Notification) {
        guard let end = n.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect, let window = view.window else { return }
        let f = view.convert(end, from: window.screen.coordinateSpace)
        keyboardTop = f.minY < view.bounds.maxY ? f.minY : nil
        makeTypingRoom()
        if session.typing != nil { fieldEditor.bringIntoView() }
        if textEditor.isEditing { textEditor.bringIntoView() }
        if textBox.isEditing { textBox.bringIntoView() }
    }

    /// Scrolls so `rect` (page points) of `page` is in view above the keyboard and the input bar.
    func reveal(_ rect: CGRect, page: Int, bar: CGFloat = 72) {
        guard frames.indices.contains(page) else { return }
        reveal(inScroll: viewRect(rect, page), bar: bar)
    }

    /// Scrolls so `r` (in the scroll view) is in view above the keyboard and the input bar; its
    /// bottom first where it's taller than the band.
    func reveal(inScroll r: CGRect, bar: CGFloat = 72) {
        let r = scroll.convert(r, to: view), band = typingBand(bar)
        var dy: CGFloat = 0
        if r.maxY > band.bottom { dy = r.maxY - band.bottom } else if r.minY < band.top { dy = r.minY - band.top }
        guard dy != 0 else { return }
        scroll(by: dy)
    }

    /// Whether reveal(inScroll:) can bring all of `r` into view: it's no taller than the band,
    /// and the pages scroll far enough.
    func canReveal(inScroll r: CGRect, bar: CGFloat = 72) -> Bool {
        let r = scroll.convert(r, to: view), band = typingBand(bar)
        guard r.height <= band.bottom - band.top else { return false }
        let inset = scroll.adjustedContentInset, y = scroll.contentOffset.y
        let end = max(-inset.top, scroll.contentSize.height - scroll.bounds.height + inset.bottom)
        if r.maxY > band.bottom { return r.maxY - band.bottom <= end - y + 0.5 }
        if r.minY < band.top { return band.top - r.minY <= y + inset.top + 0.5 }
        return true
    }

    /// While a field is typed in, room under the pages for the keyboard and the bar over it, so
    /// their end (a field at the last page's foot, its error) can rise above them; without it the
    /// pages stop at the screen's foot, behind the keyboard. Less room puts the pages back within
    /// their end (the scroll view doesn't by itself).
    private func makeTypingRoom() {
        let foot = view.bounds.maxY - scroll.safeAreaInsets.bottom
        let room = session.typing == nil ? 0 : foot - min(keyboardTop ?? foot, foot) + fieldEditor.bar
        guard scroll.contentInset.bottom != room else { return }
        scroll.contentInset.bottom = room
        scroll(by: 0)
    }

    /// What of the view shows the pages while typing: under the top bar, above the keyboard (else
    /// the screen's foot, not the room under the pages) and the input bar.
    private func typingBand(_ bar: CGFloat) -> (top: CGFloat, bottom: CGFloat) {
        (scroll.adjustedContentInset.top + 8, (keyboardTop ?? view.bounds.maxY - scroll.safeAreaInsets.bottom) - bar)
    }

    // MARK: UIScrollViewDelegate

    func viewForZooming(in scrollView: UIScrollView) -> UIView? { content }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        Perf.measure { update() }
        selection.placeHandles()
        markup.place()
        fieldEditor.place()
        textEditor.place()
        textBox.place()
    }

    func scrollViewDidZoom(_ scrollView: UIScrollView) {
        layoutNotes()
        selection.placeHandles()
        markup.place()
        fieldEditor.place()
        textEditor.place()
        textBox.place()
    }

    func scrollViewWillBeginZooming(_ scrollView: UIScrollView, with view: UIView?) {
        startZoom = nil
        zooming = true
        selection.hideMenu()
        media.zoomBegan()
    }

    func scrollViewDidEndZooming(_ scrollView: UIScrollView, with view: UIView?, atScale scale: CGFloat) {
        zooming = false
        level = levelFor(zoom: scale)
        update()
        // An iPad tab keeps its zoom.
        session.onSettled?()
        fieldEditor.zoomEnded()
        textBox.zoomEnded()
        textEditor.zoomEnded()
        media.zoomEnded(scale)
    }

    func scrollViewWillBeginDragging(_ scrollView: UIScrollView) {
        startZoom = nil
        hitches.start()
        selection.hideMenu()
    }

    func scrollViewDidEndDragging(_ scrollView: UIScrollView, willDecelerate decelerate: Bool) {
        if !decelerate { scrollEnded() }
    }

    func scrollViewDidEndDecelerating(_ scrollView: UIScrollView) { scrollEnded() }

    private func scrollEnded() {
        hitches.stop("\(frames.count)p")
        landed = CACurrentMediaTime()
        checkLanded()
        Perf.memory("scroll")
        session.pageSettled()
        announcePage()
        // The edit menu hides while the pages move and comes back where they stop.
        if selection.isActive { selection.showMenu() }
    }

    // MARK: Gestures

    /// The page and page point under `p` (in the scroll view).
    private func pagePoint(_ p: CGPoint) -> (page: Int, point: CGPoint)? {
        let c = scroll.convert(p, to: content)
        guard !frames.isEmpty, sizes.indices.contains(pageLayout.pageAt(c)) else { return nil }
        let i = pageLayout.pageAt(c)
        guard frames[i].contains(c) else { return nil }
        let display = CGPoint(x: (c.x - frames[i].minX) / fit, y: (c.y - frames[i].minY) / fit)
        return (i, PageLayout.displayToPage(display, size: sizes[i], rotation: pageLayout.rotation))
    }

    @objc private func doubleTap(_ g: UITapGestureRecognizer) {
        if scroll.zoomScale > 1.01 {
            scroll.setZoomScale(1, animated: true)
        } else {
            let c = g.location(in: content)
            let z: CGFloat = 2.5
            let size = CGSize(width: scroll.bounds.width / z, height: scroll.bounds.height / z)
            scroll.zoom(to: CGRect(x: c.x - size.width / 2, y: c.y - size.height / 2, width: size.width, height: size.height), animated: true)
        }
    }

    @objc private func singleTap(_ g: UITapGestureRecognizer) {
        // A line being changed is set (or its message dismissed) first; a text box typed in is kept
        // (and the tap goes on: it picks what's there, or a tool puts down another), unless what's
        // typed can't be set: it stays open, saying so.
        if textEditor.isEditing { return textEditor.finish() }
        if textBox.isEditing, !textBox.end() { return }
        // Add's note or text box goes where the tap is.
        if let t = session.tool, !t.isDrawing { return markup.place(t, at: g.location(in: view)) }
        // A picked annotation (a signature just placed) lets go first.
        if markup.picked != nil { return markup.unpick() }
        // A read-only field ignores the tap (a fillable one's is fieldTap's).
        if let (page, point) = pagePoint(g.location(in: scroll)), session.field(at: point, page: page, reach: reach(page)) != nil { return }
        if session.typing != nil { return session.endTyping() }
        if selection.isActive { return selection.clear() }
        // A link under the tap is followed: annotations and links sit above the page's content, an
        // added image included, so the link wins before either is picked. Else the annotation or
        // image under it is picked, with no mode; else the bars hide or show (not while drawing:
        // the pill stays).
        let at = g.location(in: scroll)
        let inView = g.location(in: view)
        guard let (page, point) = pagePoint(at) else {
            if !session.drawing { tapped(nil) }
            return
        }
        withLinks(page) { [weak self] links in
            guard let self else { return }
            let link = links.first { $0.rect.insetBy(dx: -4, dy: -4).contains(point) }
            // A link is followed and a 3D model's box opens the model (its pill does at once, with no
            // wait for a second tap): the editor's pick below lists /Link annotations too, so it
            // would take the link's tap.
            if self.session.tool == nil, self.markup.picked == nil {
                if let link { return self.tapped(link) }
                if link == nil, let m = self.models.model(at: point, page: page) {
                    return self.models.open(page: page, annotIndex: m.annotIndex, view: nil)
                }
            }
            self.markup.tap(inView, hasLink: link != nil) { [weak self] in
                guard let self, !self.session.drawing else { return }
                self.tapped(link)
            }
        }
    }

    /// The fillable field under `p` (in the scroll view), outside markup mode.
    private func fillable(at p: CGPoint) -> (page: Int, point: CGPoint, field: DocumentEdit.Field)? {
        guard session.tool == nil, let (page, point) = pagePoint(p), let f = session.field(at: point, page: page, reach: reach(page)), session.takesTap(f) else { return nil }
        return (page, point, f)
    }

    /// 44 points on screen, in page `page`'s points at the zoom it shows at: how far a tap reaches
    /// for a small field.
    private func reach(_ page: Int) -> CGFloat {
        let shown = pageInScroll(page).width
        let size = session.sizes.indices.contains(page) ? PageLayout.rotatedSize(session.sizes[page], rotation: pageLayout.rotation).width : 0
        guard shown > 0, size > 0 else { return 24 }
        return 44 * size / shown
    }

    /// A fillable field tapped: a signature field's signature picked (else the signatures), any
    /// other filled (session.activate).
    @objc private func fieldTapped(_ g: UITapGestureRecognizer) {
        if markup.picked != nil { return markup.unpick() }
        guard let (page, point, f) = fillable(at: g.location(in: scroll)) else { return }
        if f.kind == .signature {
            markup.pickSignature(at: point, page: page) { [weak self] in self?.session.activate(f, page: page) }
        } else {
            session.activate(f, page: page)
        }
    }

    func gestureRecognizer(_ g: UIGestureRecognizer, shouldReceive touch: UITouch) -> Bool {
        guard g is UITapGestureRecognizer, g.view === scroll else { return true }
        // A touch in the field typed in is its own (the cursor, a selection).
        if let t = touch.view, fieldEditor.owns(t) || textBox.owns(t) { return false }
        // A media badge, the video playing and its controls take their own taps (no bars toggled, no zoom).
        if let t = touch.view, media.owns(t) { return false }
        // A 3D model's pill takes its own tap too.
        if let t = touch.view, models.owns(t) { return false }
        let onField = fillable(at: touch.location(in: scroll)) != nil
        return g === fieldTap ? onField : !onField
    }

    private func tapped(_ link: PageLink?) {
        if let link {
            session.follow(link)
        } else {
            session.chromeHidden.toggle()
        }
    }

    /// Notes `page` as the latest read; past `max`, the oldest go (not `keeping`).
    private static func remember<V>(_ page: Int, _ order: inout [Int], _ table: inout [Int: V], _ max: Int, keeping: Int?) {
        order.removeAll { $0 == page }
        order.append(page)
        while order.count > max, let i = order.firstIndex(where: { $0 != keeping }) {
            table[order.remove(at: i)] = nil
        }
    }

    /// A page's links, read off the main thread the first time.
    private func withLinks(_ page: Int, _ then: @escaping @MainActor ([PageLink]) -> Void) {
        if let l = links[page] { return then(l) }
        let doc = self.doc
        DispatchQueue.global(qos: .userInitiated).async {
            let l = doc.links(page: page)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.links[page] = l
                    Self.remember(page, &self.linkOrder, &self.links, Self.linksKept, keeping: nil)
                    then(l)
                }
            }
        }
    }

    private func withText(_ page: Int, _ then: @escaping @MainActor (PageText) -> Void) {
        if let t = texts[page] { return then(t) }
        let doc = self.doc
        DispatchQueue.global(qos: .userInitiated).async {
            let t = doc.text(page: page)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.texts[page] = t
                    Self.remember(page, &self.textOrder, &self.texts, Self.textsKept, keeping: nil)
                    then(t)
                }
            }
        }
    }

    // MARK: Selection's hooks

    var scrollView: UIScrollView { scroll }

    /// The page nearest `p` (in the view) and the point on it (page points), clamped to the page.
    func pagePoint(nearest p: CGPoint) -> (Int, CGPoint)? {
        guard !frames.isEmpty else { return nil }
        let c = view.convert(p, to: content)
        let i = pageLayout.pageAt(c)
        guard frames.indices.contains(i), sizes.indices.contains(i) else { return nil }
        let f = frames[i]
        let x = min(max(c.x, f.minX), f.maxX), y = min(max(c.y, f.minY), f.maxY)
        let display = CGPoint(x: (x - f.minX) / fit, y: (y - f.minY) / fit)
        return (i, PageLayout.displayToPage(display, size: sizes[i], rotation: pageLayout.rotation))
    }

    /// The pages with views (on screen or about to be).
    var shownPages: Range<Int> {
        guard let lo = views.keys.min(), let hi = views.keys.max() else { return 0..<0 }
        return lo..<(hi + 1)
    }

    /// A page-space rectangle in the view.
    func rectInView(_ r: CGRect, page: Int) -> CGRect { scroll.convert(viewRect(r, page), to: view) }

    func selectionChanged() {
        for v in views.values { v.setSelection(selection.rects[v.page] ?? []) }
    }

    /// Scrolls by `dy` points (a selection's drag near an edge), within the content.
    func scroll(by dy: CGFloat) {
        let inset = scroll.adjustedContentInset
        let y = min(max(scroll.contentOffset.y + dy, -inset.top), max(-inset.top, scroll.contentSize.height - scroll.bounds.height + inset.bottom))
        scroll.contentOffset.y = y
    }

    /// Marks a selection's text in the current colour.
    /// The shown pages' note markers, placed for the zoom now (one size at any zoom).
    func layoutNotes() {
        let z = max(scroll.zoomScale, 0.01), width = scroll.bounds.width
        for (i, v) in views where frames.indices.contains(i) {
            models.layout(v, zoom: z)
            notes.layout(v, zoom: z, screen: fit * z, room: max(0, (width - frames[i].width * z) / 2))
        }
    }

    /// A `GoTo3DView` link: model `annot` of page `page` opens at the link's view (the page turned to
    /// it first, by the session).
    func openModel(page: Int, annot: Int, view: Model3DLink) { models.open(page: page, annotIndex: annot, view: view) }

    /// Add note on the selection: a highlight carrying it, its bubble open (`NoteDriver`).
    func addNote(_ selection: TextSelection, then: @escaping @MainActor () -> Void) { notes.addNote(selection, then: then) }

    func mark(_ selection: TextSelection, _ kind: DocumentEdit.Kind, then: @escaping @MainActor () -> Void) {
        let style = session.marksColour.style(kind)
        session.edit({ try $0.mark(selection, kind, style) }) { _ in then() }
    }

    // ⌘C and ⌘A, and the Edit menu's.
    override func copy(_ sender: Any?) { selection.copyText() }
    override func selectAll(_ sender: Any?) { selection.selectAll() }

    override func canPerformAction(_ action: Selector, withSender sender: Any?) -> Bool {
        switch action {
        case #selector(copy(_:)): selection.isActive
        case #selector(selectAll(_:)): true
        default: super.canPerformAction(action, withSender: sender)
        }
    }
}

/// The pages' scroll view. It takes the keyboard, as UIScrollView scrolls with arrows, space and
/// Page Up and Down, and it hands VoiceOver's three-finger scroll to the controller.
final class PageScrollView: UIScrollView {
    var onAccessibilityScroll: ((UIAccessibilityScrollDirection) -> Bool)?

    override var canBecomeFirstResponder: Bool { true }

    override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
        onAccessibilityScroll?(direction) ?? false
    }
}

/// The document picker's answer for a document link: the file chosen, or nil when cancelled.
@MainActor
private final class RemotePicker: NSObject, UIDocumentPickerDelegate {
    let done: (URL?) -> Void

    init(_ done: @escaping (URL?) -> Void) { self.done = done }

    func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) { done(urls.first) }
    func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { done(nil) }
}
