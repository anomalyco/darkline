import ReaderFFI
import SwiftUI
import UIKit

// MARK: - On the page

/// A page's 3D models on the pages, as the desktop's `scene3d`: the page draws each model's poster
/// itself (its `/AP`, else the core's own picture), so nothing moves when a page with one comes in;
/// a small "3D" pill sits in each model's bottom-trailing corner. The pill, or a tap on the model's
/// box, opens the model in `Model3DViewerController`, outside the pages' scroll view, so turning it
/// never fights scrolling or zooming the pages. A `GoTo3DView` link opens it the same way, at the
/// view it names. A page without models costs one core call per revision and makes no view.
@MainActor
final class Model3DDriver {
    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    /// Each page's models as of its revision (an empty list for most pages, kept too).
    private var cache: [Int: (rev: Int, models: [Model3DInfo])] = [:]
    /// Decoding, not shown yet: it shows when the model is in or after 150 ms, whichever is first.
    private var pending: Model3DViewerController?
    /// On screen.
    private weak var viewer: Model3DViewerController?

    init(host: ReaderController) {
        self.host = host
    }

    /// Settings ▸ General ▸ Active content: 3D models (on by default).
    nonisolated static let enabledKey = "models-3d"
    nonisolated static var enabled: Bool {
        UserDefaults.standard.object(forKey: enabledKey) as? Bool ?? true
    }

    /// Page `page`'s models (the document as edited: an annotation's place can change).
    func models(_ page: Int) -> [Model3DInfo] {
        guard Self.enabled else { return [] }
        let rev = session.annotationsRevision(of: page)
        if let c = cache[page], c.rev == rev { return c.models }
        let m = session.pagesDocument.models3D(page: page)
        cache[page] = (rev, m)
        return m
    }

    /// Page view `v`'s pills, kept one size on screen against the pages' `zoom`.
    func layout(_ v: PageView, zoom: CGFloat) {
        let list = models(v.page)
        guard !list.isEmpty || v.hasModelBadges else { return }
        let key = PageView.ModelLayoutKey(page: v.page, rev: session.annotationsRevision(of: v.page), scaleQ: Int((v.scale * 1000).rounded()), zoomQ: Int((zoom * 1000).rounded()))
        guard v.modelLayoutKey != key else { return }
        v.modelLayoutKey = key
        let s = v.scale
        v.setModelBadges(list.map { ($0.annotIndex, $0.rect.applying(.init(scaleX: s, y: s))) }, zoom: zoom, driver: self)
    }

    /// The model whose box is under `point` (page points), the topmost.
    func model(at point: CGPoint, page: Int) -> Model3DInfo? {
        models(page).last { $0.rect.contains(point) }
    }

    /// A touch on a pill: its own, not the page's taps (no wait for a second tap, no bars toggled).
    func owns(_ view: UIView) -> Bool { view is Model3DBadge }

    /// Opens model `annotIndex` of page `page`, at `view` (a link's) else the file's default view.
    func open(page: Int, annotIndex: Int, view link: Model3DLink?) {
        guard Self.enabled, viewer == nil else { return }
        pending?.close()
        let v = Model3DViewerController(document: session.pagesDocument, page: page, annotIndex: annotIndex, view: link)
        pending = v
        v.onSettled = { [weak self, weak v] in
            guard let self, let v else { return }
            self.present(v, tries: 20)
        }
        v.load()
        // Up to 150 ms the page stays as it is (DESIGN.md); only then the viewer, with progress.
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self, weak v] in
            guard let self, let v else { return }
            self.present(v, tries: 20)
        }
    }

    private func present(_ v: Model3DViewerController, tries: Int) {
        guard pending === v else { return }
        // A link followed from a sheet (the outline) waits for the sheet to have gone.
        guard let top = topController, !top.isBeingDismissed else {
            guard tries > 0 else {
                pending = nil
                return v.close()
            }
            DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak self, weak v] in
                guard let self, let v else { return }
                self.present(v, tries: tries - 1)
            }
            return
        }
        pending = nil
        v.poster = poster(page: v.page, annotIndex: v.annotIndex)
        v.modalPresentationStyle = host.traitCollection.horizontalSizeClass == .regular ? .pageSheet : .overFullScreen
        v.presentationController?.delegate = v
        viewer = v
        top.present(v, animated: false)
    }

    /// What's presented on top in the pages' window (the pages themselves, else a sheet over them).
    private var topController: UIViewController? {
        guard var top = host.viewIfLoaded?.window?.rootViewController else { return nil }
        while let p = top.presentedViewController { top = p }
        return top
    }

    /// The model's box as the page shows it now, for the viewer to keep while the model is read.
    private func poster(page: Int, annotIndex: Int) -> UIView? {
        guard let pv = host.pageView(page), let m = models(page).first(where: { $0.annotIndex == annotIndex }) else { return nil }
        let r = m.rect.applying(.init(scaleX: pv.scale, y: pv.scale)).intersection(pv.bounds)
        guard r.width >= 1, r.height >= 1 else { return nil }
        return pv.resizableSnapshotView(from: r, afterScreenUpdates: false, withCapInsets: .zero)
    }

    /// Memory is short: the model lists of pages not shown, a model still decoding, and the open
    /// model's GPU copy (its last frame stays on screen; the next touch uploads it again).
    func trim(keeping pages: Range<Int>) {
        cache = cache.filter { pages.contains($0.key) }
        if let p = pending {
            pending = nil
            p.close()
        }
        viewer?.trim()
    }
}

/// A model's "3D" pill: the pills' base surface, a hairline frame, the letters muted, a capsule in
/// the box's bottom-trailing corner (in its middle when the box is too small). It keeps its size on
/// screen at any zoom, and 44 points around it take a tap, however small it's drawn.
@MainActor
final class Model3DBadge: UIButton {
    private(set) var annotIndex = -1
    private weak var driver: Model3DDriver?
    private let pill = UILabel()
    private static let height: CGFloat = 24
    private static let inset: CGFloat = 6

    override init(frame: CGRect) {
        super.init(frame: frame)
        pill.text = Strings.scene3dBadge
        // Drawn on the page, as the page's own marks: one size whatever the text size.
        pill.font = .systemFont(ofSize: 12, weight: .semibold)
        pill.textAlignment = .center
        pill.textColor = UIColor(resource: .textMuted)
        pill.backgroundColor = UIColor(resource: .bgBase)
        pill.layer.borderWidth = 1
        pill.layer.cornerRadius = Self.height / 2
        pill.layer.masksToBounds = true
        pill.isUserInteractionEnabled = false
        addSubview(pill)
        // Over the page's tiles, which are layers added after it.
        layer.zPosition = 10
        isAccessibilityElement = true
        accessibilityTraits = .button
        accessibilityLabel = Strings.scene3dOpen
        accessibilityIdentifier = "model3d-badge"
        addTarget(self, action: #selector(pressed), for: .touchUpInside)
        recolour()
        registerForTraitChanges([UITraitUserInterfaceStyle.self]) { (self: Self, _: UITraitCollection) in self.recolour() }
    }

    required init?(coder: NSCoder) { fatalError() }

    private func recolour() {
        pill.layer.borderColor = UIColor(resource: .border).resolvedColor(with: traitCollection).cgColor
    }

    /// In `rect` (the page view's points) at the pages' `zoom`.
    func place(_ rect: CGRect, annotIndex: Int, zoom: CGFloat, driver: Model3DDriver) {
        self.annotIndex = annotIndex
        self.driver = driver
        let k = 1 / max(zoom, 0.01)
        let w = max(Self.height, ceil(pill.intrinsicContentSize.width) + 16)
        bounds = CGRect(x: 0, y: 0, width: w, height: Self.height)
        pill.frame = bounds
        transform = CGAffineTransform(scaleX: k, y: k)
        let screen = CGSize(width: rect.width / k, height: rect.height / k)
        if screen.width < w + 2 * Self.inset || screen.height < Self.height + 2 * Self.inset {
            center = CGPoint(x: rect.midX, y: rect.midY)
        } else {
            center = CGPoint(x: rect.maxX - (Self.inset + w / 2) * k, y: rect.maxY - (Self.inset + Self.height / 2) * k)
        }
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        target.contains(point)
    }

    /// The 44 points around it that take a tap, as VoiceOver and the accessibility tree see it.
    override var accessibilityFrame: CGRect {
        get { UIAccessibility.convertToScreenCoordinates(target, in: self) }
        set {}
    }

    private var target: CGRect {
        let dx = max(0, (44 - bounds.width) / 2), dy = max(0, (44 - bounds.height) / 2)
        return bounds.insetBy(dx: -dx, dy: -dy)
    }

    /// Its tap is its own, not the page's (the bars, a pick).
    override func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
        g.view === self || !(g is UITapGestureRecognizer)
    }

    @objc private func pressed() {
        guard let page = (superview as? PageView)?.page else { return }
        driver?.open(page: page, annotIndex: annotIndex, view: nil)
    }
}

// MARK: - The viewer

/// The open model, as the image viewer: the whole screen on a phone, a page sheet on an iPad. A
/// finger's drag turns it, two fingers' drag (or a trackpad's scroll) moves it, a pinch brings it
/// closer, a double tap resets it, all 1:1 on the next frame with no inertia (DESIGN.md: direct
/// input). Below it one floating capsule: Reset view, Views, Render mode, Lighting, Parts,
/// Cross-section, and Done. Done, Escape, VoiceOver's escape or the iPad sheet's swipe close it.
///
/// Up to 150 ms of decoding the page stays as it was (`Model3DDriver`); after that the viewer shows
/// the model's box as the page drew it with a linear progress line, never a placeholder. A model
/// that can't be read says so in its place, with Close. Its scene and GPU copy go with it.
@MainActor
final class Model3DViewerController: UIViewController, UIGestureRecognizerDelegate, UIAdaptivePresentationControllerDelegate {
    let page: Int
    let annotIndex: Int
    /// The page's picture of the model, shown while it's read (and under its error).
    var poster: UIView?
    /// The decode ended, either way.
    var onSettled: (@MainActor () -> Void)?

    private let document: PdfDocument
    private let link: Model3DLink?
    private let state = Model3DState()
    private var cancel: Cancel?
    private var closed = false
    /// Made once there's a model: building the pipelines is for a model that opened.
    private var metalView: Model3DMetalView?
    private var toolbar: UIViewController?
    private var problem: UIViewController?
    private let loading = Model3DLoadingView()

    /// The desktop's turn per point dragged (`scene3d::ORBIT_PER_POINT`, 0.007 rad), in degrees.
    private static let orbitPerPoint = Float(0.007 * 180 / Double.pi)

    init(document: PdfDocument, page: Int, annotIndex: Int, view link: Model3DLink?) {
        self.document = document
        self.page = page
        self.annotIndex = annotIndex
        self.link = link
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .overFullScreen
        state.close = { [weak self] in self?.close() }
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Decodes the model off the main thread; a close before it's in cancels it.
    func load() {
        let cancel = Cancel()
        self.cancel = cancel
        let doc = document, page = page, index = annotIndex, link = link
        DispatchQueue.global(qos: .userInitiated).async {
            let result: Result<Scene3D, any Error> = Result {
                let scene = try doc.openScene3D(page: page, annotIndex: index, cancel: cancel)
                if let link { scene.setView(link) }
                return scene
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self.loaded(result, cancel) }
            }
        }
    }

    private func loaded(_ result: Result<Scene3D, any Error>, _ c: Cancel) {
        // Closed meanwhile: the scene goes with this call.
        guard cancel === c, !closed else { return }
        cancel = nil
        switch result {
        case let .success(scene): state.attach(scene, link: link)
        case let .failure(error): state.phase = .failed(error.localizedDescription)
        }
        if isViewLoaded { apply() }
        onSettled?()
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Palette.canvas
        view.accessibilityViewIsModal = true
        view.accessibilityIdentifier = "model3d-viewer"
        view.addSubview(loading)
        apply()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        becomeFirstResponder()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        metalView?.frame = view.bounds
        // The page's picture fitted between the safe area's edges, above where the bar goes.
        let area = view.bounds.inset(by: view.safeAreaInsets).inset(by: UIEdgeInsets(top: 16, left: 16, bottom: 88, right: 16))
        if let p = poster, p.superview === view, area.width > 0, area.height > 0 {
            let size = p.bounds.size
            let k = min(area.width / max(size.width, 1), area.height / max(size.height, 1))
            let w = size.width * k, h = size.height * k
            p.frame = CGRect(x: area.midX - w / 2, y: area.midY - h / 2, width: w, height: h)
        }
        let under = poster?.superview === view ? (poster?.frame.maxY ?? area.midY) : area.midY
        loading.frame = CGRect(x: area.minX, y: min(under + 12, area.maxY - 40), width: area.width, height: 40)
    }

    /// Shows what the decode got to: the page's picture and progress, the model, or what went wrong.
    private func apply() {
        if let p = poster, p.superview == nil, state.phase != .live {
            p.isAccessibilityElement = false
            view.insertSubview(p, at: 0)
        }
        switch state.phase {
        case .loading:
            loading.isHidden = false
            loading.start()
        case let .failed(reason):
            loading.stop()
            loading.isHidden = true
            poster?.alpha = 0.35
            showProblem(reason)
        case .live:
            loading.stop()
            loading.isHidden = true
            poster?.removeFromSuperview()
            poster = nil
            showModel()
        }
        view.setNeedsLayout()
    }

    private func showModel() {
        guard metalView == nil, let scene = state.scene else { return }
        let m = Model3DMetalView(frame: view.bounds)
        // Under a model whose view names no `/BG`: the viewer's own canvas (dark in dark mode), not
        // a slab of white.
        m.ground = Palette.canvas
        m.isAccessibilityElement = true
        m.accessibilityLabel = Strings.scene3dModel
        // VoiceOver passes touches through, so the model can be turned with it on.
        m.accessibilityTraits = .allowsDirectInteraction
        m.accessibilityCustomActions = [UIAccessibilityCustomAction(name: Strings.scene3dReset) { [weak self] _ in
            MainActor.assumeIsolated { self?.state.reset() }
            return true
        }]
        view.insertSubview(m, at: 0)
        metalView = m
        state.redraw = { [weak m] in m?.setNeedsRender() }
        addGestures(m)
        m.scene = scene

        let bar = UIHostingController(rootView: Model3DToolbar(state: state, theme: ThemeColor.chosen))
        bar.sizingOptions = .intrinsicContentSize
        bar.view.backgroundColor = .clear
        embed(bar)
        NSLayoutConstraint.activate([
            bar.view.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            bar.view.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -8),
            bar.view.leadingAnchor.constraint(greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 16),
            bar.view.trailingAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -16),
        ])
        toolbar = bar
        UIAccessibility.post(notification: .screenChanged, argument: m)
    }

    private func showProblem(_ reason: String) {
        guard problem == nil else { return }
        let card = UIHostingController(rootView: Model3DProblem(reason: reason, theme: ThemeColor.chosen) { [weak self] in self?.close() })
        card.sizingOptions = .intrinsicContentSize
        card.view.backgroundColor = .clear
        embed(card)
        NSLayoutConstraint.activate([
            card.view.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            card.view.centerYAnchor.constraint(equalTo: view.safeAreaLayoutGuide.centerYAnchor),
            card.view.leadingAnchor.constraint(greaterThanOrEqualTo: view.safeAreaLayoutGuide.leadingAnchor, constant: 16),
            card.view.trailingAnchor.constraint(lessThanOrEqualTo: view.safeAreaLayoutGuide.trailingAnchor, constant: -16),
        ])
        problem = card
        UIAccessibility.post(notification: .screenChanged, argument: card.view)
    }

    private func embed(_ c: UIViewController) {
        addChild(c)
        c.view.translatesAutoresizingMaskIntoConstraints = false
        view.addSubview(c.view)
        c.didMove(toParent: self)
    }

    // MARK: Turning it

    private func addGestures(_ m: UIView) {
        let orbit = UIPanGestureRecognizer(target: self, action: #selector(orbited(_:)))
        orbit.maximumNumberOfTouches = 1
        let pan = UIPanGestureRecognizer(target: self, action: #selector(panned(_:)))
        pan.minimumNumberOfTouches = 2
        pan.maximumNumberOfTouches = 2
        // A trackpad's or mouse's scroll moves the model too (no touches: scrolls only).
        let scroll = UIPanGestureRecognizer(target: self, action: #selector(panned(_:)))
        scroll.allowedScrollTypesMask = .all
        scroll.maximumNumberOfTouches = 0
        let pinch = UIPinchGestureRecognizer(target: self, action: #selector(pinched(_:)))
        let double = UITapGestureRecognizer(target: self, action: #selector(doubleTapped))
        double.numberOfTapsRequired = 2
        for g in [orbit, pan, scroll, pinch, double] as [UIGestureRecognizer] {
            g.delegate = self
            m.addGestureRecognizer(g)
        }
    }

    func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool {
        g.view === other.view
    }

    @objc private func orbited(_ g: UIPanGestureRecognizer) {
        guard let m = metalView, let scene = state.scene, g.state == .began || g.state == .changed else { return }
        let d = g.translation(in: m)
        g.setTranslation(.zero, in: m)
        // A second finger makes it a move, not a turn.
        guard g.numberOfTouches <= 1, d != .zero else { return }
        scene.orbit(dx: -Float(d.x) * Self.orbitPerPoint, dy: Float(d.y) * Self.orbitPerPoint)
        m.setNeedsRender()
    }

    @objc private func panned(_ g: UIPanGestureRecognizer) {
        guard let m = metalView, let scene = state.scene, g.state == .began || g.state == .changed else { return }
        let d = g.translation(in: m)
        g.setTranslation(.zero, in: m)
        guard d != .zero else { return }
        // The core pans by the drawable's pixels.
        let px = max(1, min(m.contentScaleFactor, m.displayScaleCap))
        scene.pan(dx: Float(d.x * px), dy: Float(d.y * px))
        m.setNeedsRender()
    }

    @objc private func pinched(_ g: UIPinchGestureRecognizer) {
        guard let m = metalView, let scene = state.scene, g.state == .began || g.state == .changed else { return }
        let k = g.scale
        g.scale = 1
        guard k.isFinite, k > 0, k != 1 else { return }
        scene.zoom(factor: Float(k))
        m.setNeedsRender()
    }

    @objc private func doubleTapped() { state.reset() }

    // MARK: Closing

    override var canBecomeFirstResponder: Bool { true }

    override var keyCommands: [UIKeyCommand]? {
        let escape = UIKeyCommand(input: UIKeyCommand.inputEscape, modifierFlags: [], action: #selector(close))
        escape.wantsPriorityOverSystemBehavior = true
        return [escape]
    }

    override func accessibilityPerformEscape() -> Bool {
        close()
        return true
    }

    /// Done, Close, Escape: at once, as it opened. A viewer not shown yet only stops decoding.
    @objc func close() {
        guard !closed else { return }
        release()
        if presentingViewController != nil { dismiss(animated: false) }
    }

    /// The iPad sheet swiped away.
    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        release()
    }

    /// The decode stopped, the GPU copy freed and the scene let go (the core's arena with it).
    private func release() {
        closed = true
        cancel?.cancel()
        cancel = nil
        loading.stop()
        metalView?.releaseGPU()
        metalView?.scene = nil
        state.detach()
    }

    /// Memory is short: the GPU copy goes (the frame on screen stays; the next touch uploads again).
    func trim() {
        metalView?.releaseGPU()
    }
}

/// While a model is read: its words and a thin line with a segment running along it, linearly
/// (still under Reduce Motion), gone the frame the model is in.
@MainActor
private final class Model3DLoadingView: UIView {
    private let label = UILabel()
    private let track = UIView()
    private let bar = UIView()
    private static let trackWidth: CGFloat = 160
    private static let barWidth: CGFloat = 48

    override init(frame: CGRect) {
        super.init(frame: frame)
        label.text = Strings.scene3dLoading
        label.font = .preferredFont(forTextStyle: .footnote)
        label.adjustsFontForContentSizeCategory = true
        label.textColor = .secondaryLabel
        label.textAlignment = .center
        track.backgroundColor = UIColor.label.withAlphaComponent(0.12)
        track.layer.cornerRadius = 1
        track.clipsToBounds = true
        bar.backgroundColor = Palette.accent
        track.addSubview(bar)
        addSubview(label)
        addSubview(track)
        isUserInteractionEnabled = false
        isAccessibilityElement = true
        accessibilityLabel = Strings.scene3dLoading
        accessibilityTraits = .updatesFrequently
    }

    required init?(coder: NSCoder) { fatalError() }

    override func layoutSubviews() {
        super.layoutSubviews()
        label.frame = CGRect(x: 0, y: 0, width: bounds.width, height: 22)
        track.frame = CGRect(x: (bounds.width - Self.trackWidth) / 2, y: 30, width: Self.trackWidth, height: 2)
        bar.bounds = CGRect(x: 0, y: 0, width: Self.barWidth, height: 2)
        bar.center = CGPoint(x: Self.barWidth / 2, y: 1)
    }

    func start() {
        guard bar.layer.animation(forKey: "run") == nil, !UIAccessibility.isReduceMotionEnabled else { return }
        let a = CABasicAnimation(keyPath: "position.x")
        a.fromValue = -Self.barWidth / 2
        a.toValue = Self.trackWidth + Self.barWidth / 2
        a.duration = 1.2
        a.timingFunction = CAMediaTimingFunction(name: .linear)
        a.repeatCount = .infinity
        bar.layer.add(a, forKey: "run")
    }

    func stop() { bar.layer.removeAnimation(forKey: "run") }
}

// MARK: - The model's state

/// What the viewer shows and what the bar's menus check: the core holds the camera and display
/// state, this the choices made (the file's own render mode and lighting aren't reported, so
/// neither is checked until one is picked).
@MainActor @Observable
final class Model3DState {
    enum Phase: Equatable {
        case loading, failed(String), live
    }

    struct Part: Identifiable {
        let id: Int
        let name: String
        let depth: Int
    }

    var phase = Phase.loading
    private(set) var views: [View3DInfo] = []
    /// The model tree, depth first; empty for a model of one part.
    private(set) var parts: [Part] = []
    /// The `/VA` view in force; nil for the file's default.
    private(set) var view: Int?
    private(set) var mode: RenderMode3D?
    private(set) var lighting: Lighting3D?
    private(set) var hidden: Set<Int> = []
    private(set) var axis = CrossSectionAxis.off
    private(set) var position: Float = 0.5
    /// The capsule's cross-section row.
    var sectionShown = false
    var partsShown = false

    @ObservationIgnored private(set) var scene: Scene3D?
    @ObservationIgnored var redraw: @MainActor () -> Void = {}
    @ObservationIgnored var close: @MainActor () -> Void = {}
    @ObservationIgnored private var authoredHidden: Set<Int> = []

    func attach(_ s: Scene3D, link: Model3DLink?) {
        scene = s
        views = s.views
        if s.nodes.count > 1 {
            parts = s.nodes.map { n in
                // Bounded: a damaged file's parents could loop.
                var depth = 0, at = n.parent
                while let p = at, depth < 16 {
                    depth += 1
                    at = s.nodes.indices.contains(p) ? s.nodes[p].parent : nil
                }
                let name = n.name.trimmingCharacters(in: .whitespaces).isEmpty ? Strings.scene3dPartN(Self.number(n.index + 1)) : n.name
                return Part(id: n.index, name: name, depth: depth)
            }
        }
        authoredHidden = Set(s.nodes.filter { !$0.isVisible }.map(\.index))
        hidden = authoredHidden
        view = link.flatMap(viewIndex)
        phase = .live
    }

    func detach() {
        scene = nil
        redraw = {}
    }

    /// The `/VA` index a link's view lands on, when it says.
    private func viewIndex(_ link: Model3DLink) -> Int? {
        switch Int32(bitPattern: link.kind) {
        case READER_3D_VIEW_INDEX: views.indices.contains(link.index) ? link.index : nil
        case READER_3D_VIEW_NAME: views.firstIndex { $0.name == link.name }
        case READER_3D_VIEW_FIRST: views.isEmpty ? nil : 0
        case READER_3D_VIEW_LAST: views.isEmpty ? nil : views.count - 1
        default: nil
        }
    }

    func name(of v: View3DInfo) -> String {
        v.name.trimmingCharacters(in: .whitespaces).isEmpty ? Strings.scene3dViewN(Self.number(v.index + 1)) : v.name
    }

    static func number(_ n: Int) -> String { String(format: "%lld", locale: Strings.locale, n) }

    /// The file's default view, its authored parts, solid, no cut (the core's reset).
    func reset() {
        guard let scene else { return }
        scene.reset()
        view = nil
        mode = .solid
        hidden = authoredHidden
        axis = .off
        redraw()
    }

    /// A view can bring its own render mode and lighting: neither is checked until picked again.
    func setView(_ index: Int?) {
        guard let scene else { return }
        scene.setView(index.map { .index($0) } ?? .default)
        view = index
        mode = nil
        lighting = nil
        redraw()
    }

    func setMode(_ m: RenderMode3D) {
        guard let scene else { return }
        scene.setRenderMode(m)
        mode = m
        redraw()
    }

    func setLighting(_ l: Lighting3D) {
        guard let scene else { return }
        scene.setLighting(l)
        lighting = l
        redraw()
    }

    func isShown(_ part: Int) -> Bool { !hidden.contains(part) }

    func toggle(_ part: Int) {
        guard let scene else { return }
        let show = hidden.contains(part)
        scene.setNodeVisible(part, visible: show)
        if show { hidden.remove(part) } else { hidden.insert(part) }
        redraw()
    }

    func showAll() {
        guard let scene else { return }
        for p in parts where hidden.contains(p.id) { scene.setNodeVisible(p.id, visible: true) }
        hidden = []
        redraw()
    }

    func setSection(_ a: CrossSectionAxis, at p: Float) {
        guard let scene else { return }
        scene.setCrossSection(axis: a, position: p)
        axis = a
        position = p
        redraw()
    }
}

// MARK: - The bar

/// One floating capsule (DESIGN.md, Bars and pills): 44-point items one inset (4) in from its
/// edge, every shape in it concentric; Done trailing in the primary style. Cross-section grows it
/// by a row above (its size changes, never its corners).
private struct Model3DToolbar: View {
    @Bindable var state: Model3DState
    let theme: ThemeColor?

    static let item: CGFloat = 44
    static let inset: CGFloat = 4
    static let height = item + 2 * inset

    /// The render modes people pick from, grouped as the desktop's: surfaces, then lines and points.
    private static let modes: [[RenderMode3D]] = [
        [.solid, .solidWireframe, .transparent, .illustration, .shadedIllustration],
        [.wireframe, .hiddenWireframe, .vertices, .boundingBox],
    ]
    private static let lights: [Lighting3D] = [.cad, .white, .day, .night, .headlamp, .artwork, .primary, .cube, .none]

    var body: some View {
        VStack(spacing: 0) {
            if state.sectionShown { section }
            HStack(spacing: 0) {
                button(Strings.scene3dReset, "arrow.counterclockwise", id: "model3d-reset") { state.reset() }
                if !state.views.isEmpty { viewsMenu }
                modeMenu
                lightingMenu
                if !state.parts.isEmpty {
                    button(Strings.scene3dParts, "square.3.layers.3d", on: state.partsShown, id: "model3d-parts") { state.partsShown = true }
                        .popover(isPresented: $state.partsShown) {
                            Model3DParts(state: state)
                                .frame(minWidth: 320, minHeight: 420)
                                .presentationCompactAdaptation(.sheet)
                                .presentationDetents([.medium, .large])
                        }
                }
                button(Strings.scene3dSection, "scissors", on: state.sectionShown || state.axis != .off, id: "model3d-section") { state.sectionShown.toggle() }
                // An item like the rest: the items' height, a concentric capsule, in the primary style.
                Button { state.close() } label: {
                    Text(Strings.done)
                        .fontWeight(.semibold)
                        .onPrimaryInk()
                        .padding(.horizontal, 14)
                        .frame(height: Self.item)
                        .contentShape(.capsule)
                }
                .buttonStyle(.plain)
                .primaryBackground(in: .capsule)
                .fixedSize()
                .padding(.leading, Self.inset)
                .accessibilityIdentifier("model3d-done")
            }
        }
        .padding(Self.inset)
        .fixedSize()
        .contentShape(RoundedRectangle(cornerRadius: Self.height / 2))
        .surface(in: RoundedRectangle(cornerRadius: Self.height / 2))
        .environment(\.themeColor, theme)
    }

    /// Off, X, Y or Z, then where the plane cuts (once there's a plane to move: no greyed-out slider).
    private var section: some View {
        HStack(spacing: 12) {
            Picker(Strings.scene3dSection, selection: Binding(get: { state.axis }, set: { state.setSection($0, at: state.position) })) {
                Text(Strings.scene3dSectionOff).tag(CrossSectionAxis.off)
                Text(Strings.scene3dAxisX).tag(CrossSectionAxis.x)
                Text(Strings.scene3dAxisY).tag(CrossSectionAxis.y)
                Text(Strings.scene3dAxisZ).tag(CrossSectionAxis.z)
            }
            .pickerStyle(.segmented)
            .frame(width: 168)
            .accessibilityIdentifier("model3d-section-axis")
            if state.axis != .off {
                Slider(value: Binding(get: { Double(state.position) }, set: { state.setSection(state.axis, at: Float($0)) }), in: 0...1)
                    .frame(minWidth: 96, idealWidth: 96, maxWidth: .infinity)
                    .controlTint()
                    .accessibilityLabel(Strings.scene3dSectionPosition)
                    .accessibilityIdentifier("model3d-section-position")
            }
        }
        .padding(.horizontal, 8)
        .frame(maxWidth: .infinity, minHeight: Self.item)
    }

    private var viewsMenu: some View {
        Menu {
            Picker(Strings.scene3dViews, selection: Binding(get: { state.view }, set: { state.setView($0) })) {
                Text(Strings.scene3dDefaultView).tag(Int?.none)
                ForEach(state.views) { v in
                    Text(state.name(of: v)).tag(Int?.some(v.index))
                }
            }
            .pickerStyle(.inline)
        } label: {
            Model3DIcon(title: Strings.scene3dViews, symbol: "camera")
        }
        .menuOrder(.fixed)
        .accessibilityIdentifier("model3d-views")
    }

    private var modeMenu: some View {
        Menu {
            // A picker a group: the menu draws a separator between them.
            ForEach(Self.modes.indices, id: \.self) { g in
                Picker(Strings.scene3dRenderMode, selection: Binding(get: { state.mode }, set: { if let m = $0 { state.setMode(m) } })) {
                    ForEach(Self.modes[g], id: \.self) { m in
                        Text(Self.name(m)).tag(RenderMode3D?.some(m))
                    }
                }
                .pickerStyle(.inline)
            }
        } label: {
            Model3DIcon(title: Strings.scene3dRenderMode, symbol: "cube")
        }
        .menuOrder(.fixed)
        .accessibilityIdentifier("model3d-render-mode")
    }

    private var lightingMenu: some View {
        Menu {
            Picker(Strings.scene3dLighting, selection: Binding(get: { state.lighting }, set: { if let l = $0 { state.setLighting(l) } })) {
                ForEach(Self.lights, id: \.self) { l in
                    Text(Self.name(l)).tag(Lighting3D?.some(l))
                }
            }
            .pickerStyle(.inline)
        } label: {
            Model3DIcon(title: Strings.scene3dLighting, symbol: "sun.max")
        }
        .menuOrder(.fixed)
        .accessibilityIdentifier("model3d-lighting")
    }

    private func button(_ title: String, _ symbol: String, on: Bool = false, id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) { Model3DIcon(title: title, symbol: symbol, on: on) }
            .buttonStyle(.plain)
            .accessibilityAddTraits(on ? .isSelected : [])
            .accessibilityIdentifier(id)
    }

    private static func name(_ m: RenderMode3D) -> String {
        switch m {
        case .solidWireframe: Strings.scene3dSolidWireframe
        case .transparent: Strings.scene3dTransparent
        case .illustration: Strings.scene3dIllustration
        case .shadedIllustration: Strings.scene3dShadedIllustration
        case .wireframe: Strings.scene3dWireframe
        case .hiddenWireframe: Strings.scene3dHiddenWireframe
        case .vertices: Strings.scene3dVertices
        case .boundingBox: Strings.scene3dBoundingBox
        default: Strings.scene3dSolid
        }
    }

    private static func name(_ l: Lighting3D) -> String {
        switch l {
        case .white: Strings.scene3dLightWhite
        case .day: Strings.scene3dLightDay
        case .night: Strings.scene3dLightNight
        case .headlamp: Strings.scene3dLightHeadlamp
        case .artwork: Strings.scene3dLightArtwork
        case .primary: Strings.scene3dLightPrimary
        case .cube: Strings.scene3dLightCube
        case .none: Strings.scene3dLightNone
        default: Strings.scene3dLightCad
        }
    }
}

/// A bar item: its icon alone in a 44-point cell (the words wouldn't fit seven cells on a phone, so
/// none has them), on its cell's own capsule while it's on; the word for VoiceOver and, on a long
/// press, large (the large content viewer).
private struct Model3DIcon: View {
    let title: String
    let symbol: String
    var on = false

    var body: some View {
        Image(systemName: symbol)
            .font(.system(size: 19))
            .foregroundStyle(.primary)
            .frame(width: Model3DToolbar.item, height: Model3DToolbar.item)
            .background(on ? Color.primary.opacity(0.12) : .clear, in: .capsule)
            .contentShape(.capsule)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(title)
            .accessibilityShowsLargeContentViewer { Label(title, systemImage: symbol) }
    }
}

/// The model's parts, each with its eye (hiding a part hides what hangs under it), and Show all.
private struct Model3DParts: View {
    @Bindable var state: Model3DState

    var body: some View {
        NavigationStack {
            List(state.parts) { p in
                let shown = state.isShown(p.id)
                Button { state.toggle(p.id) } label: {
                    HStack(spacing: 12) {
                        Text(p.name)
                            .lineLimit(1)
                            .truncationMode(.middle)
                            .foregroundStyle(shown ? .primary : .secondary)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        Image(systemName: shown ? "eye" : "eye.slash")
                            .foregroundStyle(.secondary)
                            .frame(minWidth: 44, minHeight: 44)
                    }
                    .padding(.leading, CGFloat(min(p.depth, 8)) * 14)
                    .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(shown ? Strings.scene3dHidePart(p.name) : Strings.scene3dShowPart(p.name))
            }
            .scrollEdgeEffectStyle(.soft, for: .vertical)
            .listStyle(.plain)
            .navigationTitle(Strings.scene3dParts)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    Button(Strings.scene3dShowAll) { state.showAll() }
                        .accessibilityIdentifier("model3d-show-all")
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { state.partsShown = false }
                }
            }
        }
    }
}

/// A model that can't be read, in its place: what happened, why, and Close (DESIGN.md: never a
/// toast alone).
private struct Model3DProblem: View {
    let reason: String
    let theme: ThemeColor?
    let close: () -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label {
                Text(Strings.scene3dError)
            } icon: {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Color(.danger))
            }
            .font(.title3.weight(.semibold))
            .accessibilityAddTraits(.isHeader)
            Text(reason)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            Button(action: close) {
                Text(Strings.close)
                    .onPrimaryInk()
                    .frame(minHeight: 34)
                    .padding(.horizontal, 6)
            }
            .buttonStyle(.glassProminent)
            .primaryTint()
            .controlSize(.large)
            .padding(.top, 12)
            .accessibilityIdentifier("model3d-close")
        }
        .frame(maxWidth: 420, alignment: .leading)
        .padding(20)
        .background(Color(.bgBase), in: .rect(cornerRadius: 20))
        .environment(\.themeColor, theme)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("model3d-error")
    }
}