import ReaderFFI
import SwiftUI
import UIKit

/// Presentation: the document full screen on black, one page at a time, each page fitted whole.
/// The core plans every `/Trans` (`TransitionPlan`); this only draws its frames, so all twelve
/// styles look as they do on the desktop and the web: two page layers in Core Animation, each its
/// page's bitmap at its rectangle, moved and scaled about its centre, faded, cut to the frame's
/// clips, and (Dissolve, Glitter, the diagonal Wipe) revealed through the core's own cells. The
/// page before, the page and the page after are rendered ahead at the screen's pixels (bounded), so
/// a turn never shows a blank frame; a page's `/Dur` advances once its arrival is over.
@MainActor
final class PresentationController: UIViewController {
    private let session: ReaderSession
    /// The document the pages render from, and the one its links are read from.
    private let doc: PdfDocument
    /// The resolved colours on entering presentation: frozen while the show runs.
    private let pageTheme: PageTheme
    /// The whole document's view rotation on entering presentation, in degrees clockwise.
    private let rotation: Int
    private let linksDoc: PdfDocument
    private let model = PresentationModel()
    private let stage = PresentationStage()
    private let slots = [Slot(), Slot()]
    private var hud: UIViewController?
    private var noticeHost: UIHostingController<PresentationNotice>?
    /// The page turned to (the counter's), and the one wholly on screen (a transition's start).
    private var page: Int
    private var shown: Int
    private var bitmaps: [Int: Bitmap] = [:]
    private var renders: [Int: (scale: CGFloat, cancel: Cancel)] = [:]
    private var links: [Int: [PageLink]] = [:]
    private var linksLoading: Set<Int> = []
    private var presentations: [Int: PagePresentation] = [:]
    private var running: Running?
    /// A turn waits for its page's pixels: the page shown stays till they're in.
    private var waiting = false
    private var displayLink: CADisplayLink?
    private var size: CGSize
    private var screenScale: CGFloat
    private var hideToken = 0
    private var autoToken = 0
    /// A finger on the stage holds auto-advance till it lifts.
    private var touching = false
    private var leaving = false
    private var ready: ((PresentationController) -> Void)?
    private let onExit: (Int, (@MainActor () -> Void)?) -> Void

    /// A page's bitmap is at most this many pixels (a 13-inch iPad's page is under 6 million), so the
    /// three kept stay well within memory.
    private static let maxPixels: CGFloat = 6_000_000
    /// The HUD goes after this long without a touch.
    private static let hudLife: TimeInterval = 2.5
    /// The notice over a document's first presentation leaves after this long.
    private static let noticeLife: TimeInterval = 3

    private init(session: ReaderSession, page: Int, size: CGSize, scale: CGFloat, onExit: @escaping (Int, (@MainActor () -> Void)?) -> Void) {
        self.session = session
        doc = session.pagesDocument
        pageTheme = session.surface?.pageTheme ?? PageThemePrefs.resolve(override: session.pageThemeOverride,
                                                                          appDark: PageThemePrefs.appDark(systemDark: UITraitCollection.current.userInterfaceStyle == .dark))
        rotation = PageLayout.normalizedRotation(session.viewRotation)
        linksDoc = session.document
        self.page = page
        shown = page
        self.size = size
        screenScale = scale
        self.onExit = onExit
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .overFullScreen
        modalPresentationCapturesStatusBarAppearance = true
        overrideUserInterfaceStyle = .dark
        model.count = session.document.pageCount
        model.page = page
        // Under Reduce Motion nothing advances on its own until Resume.
        model.paused = UIAccessibility.isReduceMotionEnabled
        model.duration = presentation(page)?.duration.map(TimeInterval.init)
        model.act = { [weak self] in self?.perform($0) }
    }

    required init?(coder: NSCoder) { fatalError() }

    /// A presentation from `page`, handed to `then` once that page's pixels are in (the reader stays
    /// as it is meanwhile, so the presentation appears complete). `onExit`: the page reached, and
    /// what to do once the reader is back (a link that leaves presentation).
    static func prepare(session: ReaderSession, page: Int, window: UIWindow, onExit: @escaping (Int, (@MainActor () -> Void)?) -> Void, then: @escaping (PresentationController) -> Void) {
        let c = PresentationController(session: session, page: page, size: window.bounds.size, scale: window.screen.scale, onExit: onExit)
        c.ready = then
        c.prefetch()
    }

    override var prefersStatusBarHidden: Bool { true }
    override var prefersHomeIndicatorAutoHidden: Bool { true }
    override var canBecomeFirstResponder: Bool { true }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = .black
        view.accessibilityIdentifier = "presentation"
        stage.frame = view.bounds
        stage.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        stage.backgroundColor = .black
        stage.clipsToBounds = true
        for s in slots { stage.layer.addSublayer(s.container) }
        layoutSlots()
        view.addSubview(stage)
        stage.onTouch = { [weak self] on in self?.touch(on) }
        stage.onScroll = { [weak self] by in self?.turn(by: by) ?? false }
        stage.onEscape = { [weak self] in self?.exit() }
        stage.isAccessibilityElement = true
        stage.accessibilityTraits = [.image, .causesPageTurn]
        stage.accessibilityIdentifier = "presentation-stage"

        let tap = UITapGestureRecognizer(target: self, action: #selector(tapped(_:)))
        stage.addGestureRecognizer(tap)
        for d in [UISwipeGestureRecognizer.Direction.left, .right] {
            let swipe = UISwipeGestureRecognizer(target: self, action: #selector(swiped(_:)))
            swipe.direction = d
            stage.addGestureRecognizer(swipe)
            tap.require(toFail: swipe)
        }

        // A tree of its own: the theme colour comes in here, as the 3D viewer's does.
        let hud = UIHostingController(rootView: PresentationHUD(model: model).environment(\.themeColor, ThemeColor.chosen))
        hud.sizingOptions = .intrinsicContentSize
        hud.view.backgroundColor = .clear
        hud.view.translatesAutoresizingMaskIntoConstraints = false
        addChild(hud)
        view.addSubview(hud.view)
        hud.didMove(toParent: self)
        NSLayoutConstraint.activate([
            hud.view.centerXAnchor.constraint(equalTo: view.centerXAnchor),
            hud.view.bottomAnchor.constraint(equalTo: view.safeAreaLayoutGuide.bottomAnchor, constant: -12),
            hud.view.leadingAnchor.constraint(greaterThanOrEqualTo: view.leadingAnchor, constant: 16),
            hud.view.trailingAnchor.constraint(lessThanOrEqualTo: view.trailingAnchor, constant: -16),
        ])
        self.hud = hud

        // The notice over the document's first presentation, at the top, leaving with its line.
        if !session.presentedBefore {
            session.presentedBefore = true
            model.notice = Countdown(Self.noticeLife)
            let n = UIHostingController(rootView: PresentationNotice(model: model))
            n.sizingOptions = .intrinsicContentSize
            n.view.backgroundColor = .clear
            n.view.translatesAutoresizingMaskIntoConstraints = false
            n.view.isUserInteractionEnabled = false
            addChild(n)
            view.addSubview(n.view)
            n.didMove(toParent: self)
            NSLayoutConstraint.activate([
                n.view.centerXAnchor.constraint(equalTo: view.centerXAnchor),
                n.view.topAnchor.constraint(equalTo: view.safeAreaLayoutGuide.topAnchor, constant: 12),
                n.view.leadingAnchor.constraint(greaterThanOrEqualTo: view.leadingAnchor, constant: 16),
                n.view.trailingAnchor.constraint(lessThanOrEqualTo: view.trailingAnchor, constant: -16),
            ])
            noticeHost = n
            expireNotice()
        }
        NotificationCenter.default.addObserver(self, selector: #selector(voiceOverChanged), name: UIAccessibility.voiceOverStatusDidChangeNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(memoryWarning), name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        describe()
        showStill()
        showHUD()
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        becomeFirstResponder()
        loadLinks(page)
        prefetch()
        startAuto()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        guard stage.bounds.size != size, stage.bounds.width > 0 else { return }
        // Turned or resized: the turn in flight lands, the page is fitted again at once (its
        // bitmap scaled till the new one is in), and the pages around it rendered again.
        size = stage.bounds.size
        screenScale = view.window?.screen.scale ?? screenScale
        layoutSlots()
        if running != nil { finishTransition() }
        showStill()
        prefetch()
    }

    /// The stage in page-display orientation: the physical stage with its sides swapped for a
    /// quarter turn, its slots turned onto the stage.
    private var pageSpace: CGSize { PageLayout.rotatedSize(size, rotation: rotation) }

    private func layoutSlots() {
        let rot = PageLayout.normalizedRotation(rotation)
        let corners: [CGPoint] = [CGPoint.zero, CGPoint(x: size.width, y: 0), CGPoint(x: size.width, y: size.height), CGPoint(x: 0, y: size.height)]
        let transform = rot == 0 ? CGAffineTransform.identity : CGAffineTransform(rotationAngle: CGFloat(rot) * .pi / 180)
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for s in slots {
            s.container.bounds = CGRect(origin: .zero, size: pageSpace)
            s.container.setAffineTransform(transform)
            s.container.position = corners[rot / 90]
        }
        CATransaction.commit()
    }

    // MARK: Pages

    private struct Bitmap {
        let image: CGImage?
        let solid: CGColor?
        var scale: CGFloat
    }

    private func presentation(_ i: Int) -> PagePresentation? {
        if let p = presentations[i] { return p }
        let p = doc.pagePresentation(page: i)
        if let p { presentations[i] = p }
        return p
    }

    private var sizes: [CGSize] { session.sizes }

    /// Page `i` fitted whole in the stage, centred, its edges on the pixel grid (between pixels the
    /// page's edge blends with what's behind it: a light hairline on a dark slide).
    private func fit(_ i: Int) -> CGRect {
        let space = pageSpace
        guard sizes.indices.contains(i), space.width > 0, space.height > 0 else { return .zero }
        let p = sizes[i]
        let f = min(space.width / max(p.width, 1), space.height / max(p.height, 1))
        let w = p.width * f, h = p.height * f
        let s = screenScale
        let snap = { (v: CGFloat) in (v * s).rounded() / s }
        return CGRect(x: snap((space.width - w) / 2), y: snap((space.height - h) / 2), width: snap(w), height: snap(h))
    }

    /// Pixels a point for page `i`: the screen's at its fitted size, capped at `maxPixels`.
    private func pixelScale(_ i: Int) -> CGFloat {
        guard sizes.indices.contains(i) else { return 1 }
        let p = sizes[i]
        var s = fit(i).width / max(p.width, 1) * screenScale
        let px = p.width * p.height * s * s
        if px > Self.maxPixels { s *= (Self.maxPixels / px).squareRoot() }
        return max(s, 0.05)
    }

    /// The page, the next and the one before rendered (in that order), and nothing else kept.
    private func prefetch() {
        let count = model.count
        var want: [Int] = []
        for i in [page, page + 1, page - 1, shown] where i >= 0 && i < count && !want.contains(i) { want.append(i) }
        if let r = running { for i in [r.from, r.to] where !want.contains(i) { want.append(i) } }
        for k in bitmaps.keys where !want.contains(k) { bitmaps[k] = nil }
        for (k, r) in renders where !want.contains(k) {
            r.cancel.cancel()
            renders[k] = nil
        }
        for i in want { request(i) }
    }

    private func request(_ i: Int) {
        let s = pixelScale(i)
        if let b = bitmaps[i], abs(b.scale - s) < 0.01 { return }
        if let r = renders[i], abs(r.scale - s) < 0.01 { return }
        renders[i]?.cancel.cancel()
        let cancel = Cancel()
        renders[i] = (s, cancel)
        let doc = self.doc, p = sizes[i], theme = pageTheme
        let qos: DispatchQoS.QoSClass = i == page ? .userInteractive : .userInitiated
        DispatchQueue.global(qos: qos).async {
            // Whole pixels: a part-covered last pixel is the page drawn over paper,
            // stretched over the page's edge as a hairline.
            let px = CGRect(x: 0, y: 0, width: (p.width * s).rounded(.down), height: (p.height * s).rounded(.down))
            let r = doc.render(page: i, scale: s, rect: px, cancel: cancel, theme: theme)
            DispatchQueue.main.async { MainActor.assumeIsolated { self.rendered(i, s, cancel, r) } }
        }
    }

    private func rendered(_ i: Int, _ s: CGFloat, _ cancel: Cancel, _ r: RenderedImage?) {
        guard renders[i]?.cancel === cancel, !leaving else { return }
        renders[i] = nil
        bitmaps[i] = Bitmap(image: r?.image, solid: r?.solid, scale: s)
        if let ready, i == page {
            self.ready = nil
            return ready(self)
        }
        guard isViewLoaded else { return }
        if waiting, i == page {
            begin()
        } else if running == nil, i == shown {
            showStill()
        }
    }

    /// Every bitmap drawn again (a link switched layers), each kept on screen till its new one is in.
    private func redrawAll() {
        for k in bitmaps.keys { bitmaps[k]?.scale = -1 }
        prefetch()
    }

    // MARK: Turning

    /// Turns to page `target` with its `/Trans`; `history`: a jump the reader's Back returns from.
    private func turn(to target: Int, history: Bool = false) {
        guard target >= 0, target < model.count, target != page, !leaving else { return }
        if running != nil { finishTransition() }
        if history { session.history.push(page) }
        stopAuto()
        page = target
        model.page = target
        model.duration = presentation(target)?.duration.map(TimeInterval.init)
        describe()
        prefetch()
        loadLinks(target)
        begin()
    }

    /// The next or previous page (`by` 1 or -1), saturating at the ends: whether it turned.
    @discardableResult
    private func turn(by: Int) -> Bool {
        let target = page + by
        guard target >= 0, target < model.count else { return false }
        turn(to: target)
        return true
    }

    /// The transition from the page shown to the page turned to, once its pixels are in.
    private func begin() {
        guard bitmaps[page] != nil else {
            waiting = true
            return
        }
        waiting = false
        let from = shown, to = page
        guard from != to else { return showStill() }
        let p = presentation(to) ?? PagePresentation(transition: nil, duration: nil)
        let oldRect = fit(from), newRect = fit(to)
        guard let plan = TransitionPlan(presentation: p, reducedMotion: UIAccessibility.isReduceMotionEnabled, fromPage: from, toPage: to,
                                        stage: pageSpace, oldRect: oldRect, newRect: newRect),
            plan.durationMs > 0
        else { return arrive(to) }
        let reveal = plan.hasMask ? Reveal(width: Int((newRect.width * screenScale).rounded()), height: Int((newRect.height * screenScale).rounded())) : nil
        running = Running(plan: plan, from: from, to: to, reveal: reveal)
        if let f = plan.sample(0) { draw(f, from: from, to: to, reveal: nil) }
        startLink()
    }

    fileprivate func tick(_ link: CADisplayLink) {
        guard let r = running else { return stopLink() }
        let start = r.start ?? link.timestamp
        r.start = start
        let t = Float((link.targetTimestamp - start) / (Double(r.plan.durationMs) / 1000))
        guard let frame = r.plan.sample(min(max(t, 0), 1)), !frame.done else { return finishTransition() }
        let masked = frame.layers.contains { $0.present && $0.mask != UInt32(READER_TRANS_MASK_NONE) }
        draw(frame, from: r.from, to: r.to, reveal: masked ? r.reveal?.image(plan: r.plan, t: frame.progress) : nil)
    }

    /// The transition in flight lands on its page at once (another turn, a resize, leaving).
    private func finishTransition() {
        guard let r = running else { return }
        running = nil
        stopLink()
        arrive(r.to)
    }

    /// Page `to` is wholly on screen: its time starts, or the turn queued after it begins.
    private func arrive(_ to: Int) {
        shown = to
        showStill()
        if page != shown { return begin() }
        prefetch()
        startAuto()
        UIAccessibility.post(notification: .pageScrolled, argument: Strings.pageOfCount(page + 1, model.count))
    }

    private func startLink() {
        if let displayLink {
            displayLink.isPaused = false
            return
        }
        let l = CADisplayLink(target: LinkTarget(self), selector: #selector(LinkTarget.tick(_:)))
        l.preferredFrameRateRange = CAFrameRateRange(minimum: 60, maximum: 120, preferred: 120)
        l.add(to: .main, forMode: .common)
        displayLink = l
    }

    private func stopLink() {
        displayLink?.invalidate()
        displayLink = nil
    }

    // MARK: Drawing

    private func draw(_ frame: TransitionFrame, from: Int, to: Int, reveal: CGImage?) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (slot, l) in zip(slots, frame.layers) {
            slot.apply(l, paper: pageTheme.paperColor, bitmap: bitmaps[l.source == UInt32(READER_LAYER_OLD) ? from : to], reveal: l.mask != UInt32(READER_TRANS_MASK_NONE) ? reveal : nil)
        }
        CATransaction.commit()
    }

    /// The page shown alone, at rest.
    private func showStill() {
        let still = TransitionLayer(present: true, source: UInt32(READER_LAYER_NEW), rect: fit(shown), offset: .zero, scale: 1, opacity: 1,
                                    mask: UInt32(READER_TRANS_MASK_NONE), clipCount: 0, clips: [])
        let none = TransitionLayer(present: false, source: UInt32(READER_LAYER_OLD), rect: .zero, offset: .zero, scale: 1, opacity: 1,
                                   mask: UInt32(READER_TRANS_MASK_NONE), clipCount: 0, clips: [])
        draw(TransitionFrame(layers: [none, still], progress: 1, done: true), from: shown, to: shown, reveal: nil)
    }

    /// One page layer: its container cut to the frame's clips (stage space, which doesn't move
    /// with the page), and in it the page's bitmap at its rectangle, offset, scaled about its
    /// centre, faded, and revealed through the mask's cells.
    @MainActor
    private final class Slot {
        let container = CALayer()
        let content = CALayer()
        let clip = CAShapeLayer()
        let reveal = CALayer()

        init() {
            container.anchorPoint = .zero
            container.addSublayer(content)
            content.contentsGravity = .resize
            clip.fillColor = UIColor.black.cgColor
            // The cells' edges as the core draws them: no smoothing across them.
            reveal.contentsGravity = .resize
            reveal.magnificationFilter = .nearest
            reveal.minificationFilter = .nearest
        }

        func apply(_ l: TransitionLayer, paper: UIColor, bitmap: Bitmap?, reveal image: CGImage?) {
            container.isHidden = !l.present
            guard l.present else {
                content.contents = nil
                content.mask = nil
                return
            }
            content.bounds = CGRect(origin: .zero, size: l.rect.size)
            content.position = CGPoint(x: l.rect.midX + l.offset.x, y: l.rect.midY + l.offset.y)
            content.transform = l.scale == 1 ? CATransform3DIdentity : CATransform3DMakeScale(l.scale, l.scale, 1)
            content.opacity = Float(l.opacity)
            if let image = bitmap?.image {
                content.contents = image
                content.backgroundColor = nil
            } else {
                content.contents = nil
                content.backgroundColor = bitmap?.solid ?? paper.cgColor
            }
            if l.clipCount > 0 {
                let path = CGMutablePath()
                for c in l.clips.prefix(l.clipCount) { path.addRect(c) }
                clip.frame = container.bounds
                clip.path = path
                container.mask = clip
            } else {
                container.mask = nil
            }
            if let image {
                reveal.frame = content.bounds
                reveal.contents = image
                content.mask = reveal
            } else {
                content.mask = nil
                reveal.contents = nil
            }
        }
    }

    /// A transition in flight: its plan, its pages, when its first frame was, and its reveal.
    private final class Running {
        let plan: TransitionPlan
        let from: Int
        let to: Int
        let reveal: Reveal?
        var start: CFTimeInterval?

        init(plan: TransitionPlan, from: Int, to: Int, reveal: Reveal?) {
            self.plan = plan
            self.from = from
            self.to = to
            self.reveal = reveal
        }
    }

    // MARK: Auto-advance

    /// The page's `/Dur` starts once its arrival is over (never during a transition), held while
    /// paused or touched; none on the last page (presentation never wraps).
    private func startAuto() {
        autoToken += 1
        model.countdown = nil
        guard !leaving, running == nil, !waiting, let d = model.duration, page < model.count - 1 else { return }
        var c = Countdown(max(d, 0))
        if model.paused || touching { c.hold(true) }
        model.countdown = c
        scheduleAuto(autoToken, after: c.remaining())
    }

    private func stopAuto() {
        autoToken += 1
        model.countdown = nil
    }

    private func scheduleAuto(_ token: Int, after delay: TimeInterval) {
        guard let c = model.countdown, !c.held else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) { [weak self] in
            guard let self, self.autoToken == token, let c = self.model.countdown, !c.held else { return }
            let left = c.remaining()
            if left > 0.001 { return self.scheduleAuto(token, after: left) }
            self.model.countdown = nil
            self.turn(by: 1)
        }
    }

    /// Holds or lets go of the time left (Pause, a finger on the stage): it resumes from where it was.
    private func holdAuto() {
        let on = model.paused || touching
        model.countdown?.hold(on)
        if !on, let c = model.countdown { scheduleAuto(autoToken, after: c.remaining()) }
    }

    private func toggleAuto() {
        model.paused.toggle()
        holdAuto()
    }

    private func touch(_ on: Bool) {
        guard touching != on else { return }
        touching = on
        holdAuto()
    }

    // MARK: HUD

    private func perform(_ a: PresentationModel.Action) {
        showHUD()
        switch a {
        case .previous: turn(by: -1)
        case .next: turn(by: 1)
        case .toggleAuto: toggleAuto()
        case .exit: exit()
        }
    }

    /// Shown at once; gone after a while without a touch, with a short fade (kept for VoiceOver).
    private func showHUD() {
        hideToken += 1
        hud?.view.layer.removeAllAnimations()
        hud?.view.alpha = 1
        hud?.view.isUserInteractionEnabled = true
        model.hudShown = true
        let token = hideToken
        guard !UIAccessibility.isVoiceOverRunning else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.hudLife) { [weak self] in
            guard let self, self.hideToken == token else { return }
            self.hideHUD()
        }
    }

    private func hideHUD() {
        hideToken += 1
        model.hudShown = false
        hud?.view.isUserInteractionEnabled = false
        UIView.animate(withDuration: 0.2, delay: 0, options: [.beginFromCurrentState, .allowUserInteraction]) { self.hud?.view.alpha = 0 }
    }

    @objc private func voiceOverChanged() { showHUD() }

    private func expireNotice() {
        guard let c = model.notice else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + max(c.remaining(), 0.25)) { [weak self] in
            guard let self, let c = self.model.notice else { return }
            if c.remaining() > 0 { return self.expireNotice() }
            UIView.animate(withDuration: 0.2, animations: { self.noticeHost?.view.alpha = 0 }) { _ in
                self.model.notice = nil
                self.noticeHost?.willMove(toParent: nil)
                self.noticeHost?.view.removeFromSuperview()
                self.noticeHost?.removeFromParent()
                self.noticeHost = nil
            }
        }
    }

    @objc private func memoryWarning() {
        // Only what's on screen stays.
        let keep = [shown, page, running?.from, running?.to].compactMap { $0 }
        for k in bitmaps.keys where !keep.contains(k) { bitmaps[k] = nil }
    }

    // MARK: Gestures

    /// A link under the tap is followed; else the left of the stage goes back, the right forward,
    /// and the middle shows or hides the HUD.
    @objc private func tapped(_ g: UITapGestureRecognizer) {
        let p = g.location(in: stage)
        if running != nil { finishTransition() }
        if let link = link(at: p) { return follow(link) }
        let w = stage.bounds.width
        if p.x < w * 0.3 {
            turn(by: -1)
        } else if p.x > w * 0.7 {
            turn(by: 1)
        } else if model.hudShown {
            hideHUD()
        } else {
            showHUD()
        }
    }

    @objc private func swiped(_ g: UISwipeGestureRecognizer) {
        turn(by: g.direction == .left ? 1 : -1)
    }

    private func link(at p: CGPoint) -> PageLink? {
        let q: CGPoint
        switch PageLayout.normalizedRotation(rotation) {
        case 90: q = CGPoint(x: p.y, y: size.width - p.x)
        case 180: q = CGPoint(x: size.width - p.x, y: size.height - p.y)
        case 270: q = CGPoint(x: size.height - p.y, y: p.x)
        default: q = p
        }
        let r = fit(shown)
        guard r.contains(q), sizes.indices.contains(shown), let l = links[shown] else { return nil }
        let f = r.width / max(sizes[shown].width, 1)
        let point = CGPoint(x: (q.x - r.minX) / f, y: (q.y - r.minY) / f)
        return l.first { $0.rect.insetBy(dx: -4, dy: -4).contains(point) }
    }

    private func loadLinks(_ i: Int) {
        guard links[i] == nil, !linksLoading.contains(i) else { return }
        linksLoading.insert(i)
        let doc = linksDoc
        DispatchQueue.global(qos: .userInitiated).async {
            let l = doc.links(page: i)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.linksLoading.remove(i)
                    self.links[i] = l
                }
            }
        }
    }

    /// A link in presentation: a page or a page command turns with the target's `/Trans`, Back and
    /// Forward walk the reader's history, Print opens the system's panel, a web link opens in the
    /// browser; a model or another file leaves presentation first (they open in the reader).
    private func follow(_ link: PageLink) {
        if let json = link.ocgAction {
            if session.applySetOcgState(json: json) { redrawAll() }
            if !link.ocgNavigates { return }
        }
        switch link.destination {
        case let .page(p, _): turn(to: p, history: true)
        case let .named(a): named(a)
        case .url: session.go(to: link.destination)
        case .model, .remote, .disallowedUri, .submit, .launch:
            let d = link.destination
            exit { [weak session] in session?.go(to: d) }
        }
    }

    private func named(_ a: NamedAction) {
        if let p = a.targetPage(current: page, count: model.count) { return turn(to: p) }
        switch a.code {
        case UInt32(READER_NAMED_GO_BACK): if let p = session.history.back(from: page) { turn(to: p) }
        case UInt32(READER_NAMED_GO_FORWARD): if let p = session.history.forward(from: page) { turn(to: p) }
        case UInt32(READER_NAMED_PRINT): session.print()
        default: break
        }
    }

    // MARK: Keys

    override var keyCommands: [UIKeyCommand]? {
        let keys: [(String, Selector)] = [
            (" ", #selector(nextKey)), (UIKeyCommand.inputRightArrow, #selector(nextKey)), (UIKeyCommand.inputDownArrow, #selector(nextKey)),
            (UIKeyCommand.inputPageDown, #selector(nextKey)),
            (UIKeyCommand.inputLeftArrow, #selector(previousKey)), (UIKeyCommand.inputUpArrow, #selector(previousKey)),
            (UIKeyCommand.inputPageUp, #selector(previousKey)),
            (UIKeyCommand.inputHome, #selector(firstKey)), (UIKeyCommand.inputEnd, #selector(lastKey)),
            ("p", #selector(pauseKey)), (UIKeyCommand.inputEscape, #selector(escapeKey)),
        ]
        return keys.map { input, action in
            let k = UIKeyCommand(input: input, modifierFlags: [], action: action)
            k.wantsPriorityOverSystemBehavior = true
            return k
        }
    }

    @objc private func nextKey() { turn(by: 1) }
    @objc private func previousKey() { turn(by: -1) }
    @objc private func firstKey() { turn(to: 0) }
    @objc private func lastKey() { turn(to: model.count - 1) }
    @objc private func pauseKey() { if model.duration != nil { toggleAuto() } }
    @objc private func escapeKey() { exit() }

    private func describe() {
        stage.accessibilityLabel = Strings.pageOfCount(page + 1, model.count)
    }

    // MARK: Leaving

    /// Its work stopped at once, landing nowhere: the document is closing (the reader dismisses it).
    func end() {
        guard !leaving else { return }
        leaving = true
        stopLink()
        stopAuto()
        for r in renders.values { r.cancel.cancel() }
        renders = [:]
    }

    /// Back to the reader at the page reached, with a short fade; the bitmaps let go. `then`: what
    /// the reader does once it's back.
    private func exit(then: (@MainActor () -> Void)? = nil) {
        guard !leaving else { return }
        if running != nil { finishTransition() }
        leaving = true
        stopLink()
        stopAuto()
        hideToken += 1
        for r in renders.values { r.cancel.cancel() }
        renders = [:]
        let reached = page
        UIView.animate(withDuration: 0.15, animations: { self.view.alpha = 0 }) { _ in
            self.dismiss(animated: false) {
                self.bitmaps = [:]
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                for s in self.slots {
                    s.content.contents = nil
                    s.reveal.contents = nil
                }
                CATransaction.commit()
                self.onExit(reached, then)
            }
        }
    }
}

/// What the HUD shows and does: the page and the count, the page's `/Dur` and its time, Pause.
@MainActor
@Observable
final class PresentationModel {
    enum Action { case previous, next, toggleAuto, exit }

    var page = 0
    var count = 0
    var hudShown = true
    /// The page's `/Dur` in seconds, as soon as it's the page turned to (nil: no auto-advance).
    var duration: TimeInterval?
    /// Its time left, from the end of the arrival (nil during it, and on the last page).
    var countdown: Countdown?
    /// Pause pressed (or Reduce Motion from the start): auto-advance holds till Resume.
    var paused = false
    /// The notice over the document's first presentation, and its time.
    var notice: Countdown?
    @ObservationIgnored var act: (Action) -> Void = { _ in }
}

/// The stage: touches on it hold auto-advance, and VoiceOver turns pages and leaves from it.
final class PresentationStage: UIView {
    var onTouch: ((Bool) -> Void)?
    var onScroll: ((Int) -> Bool)?
    var onEscape: (() -> Void)?

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesBegan(touches, with: event)
        onTouch?(true)
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesEnded(touches, with: event)
        if event?.allTouches?.allSatisfy({ $0.phase == .ended || $0.phase == .cancelled }) ?? true { onTouch?(false) }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent?) {
        super.touchesCancelled(touches, with: event)
        onTouch?(false)
    }

    override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
        switch direction {
        case .left, .next, .down: onScroll?(1) ?? false
        case .right, .previous, .up: onScroll?(-1) ?? false
        @unknown default: false
        }
    }

    override func accessibilityPerformEscape() -> Bool {
        onEscape?()
        return true
    }
}

/// The display link's target, holding the controller weakly (a link retains its target).
@MainActor
private final class LinkTarget: NSObject {
    weak var owner: PresentationController?

    init(_ owner: PresentationController) { self.owner = owner }

    @objc func tick(_ link: CADisplayLink) {
        guard let owner else { return link.invalidate() }
        owner.tick(link)
    }
}

/// The reveal of Dissolve, Glitter and the diagonal Wipe: an alpha mask over the new page, the
/// core's cells copied in as they come due (`applyMaskDelta`, the cost the cells that changed). Two
/// buffers in turn, each brought up to the frame's progress, so the one on screen is never written;
/// each frame's image reads its buffer where it is, without a copy.
private final class Reveal {
    let width: Int
    let height: Int
    private let source: RevealBuffer
    private let buffers: [RevealBuffer]
    private var applied: [Float] = [0, 0]
    private var next = 0
    /// A mask is at most this many pixels: its cells are at least 6 points, so a mask smaller than
    /// the page keeps their edges where they are to within a pixel.
    private static let maxPixels = 2_500_000

    init?(width w: Int, height h: Int) {
        guard w > 0, h > 0 else { return nil }
        var (w, h) = (w, h)
        if w * h > Self.maxPixels {
            let k = (Double(Self.maxPixels) / Double(w * h)).squareRoot()
            w = max(Int(Double(w) * k), 1)
            h = max(Int(Double(h) * k), 1)
        }
        width = w
        height = h
        source = RevealBuffer(count: w * h * 4, fill: 0xFF)
        buffers = [RevealBuffer(count: w * h * 4, fill: 0), RevealBuffer(count: w * h * 4, fill: 0)]
    }

    func image(plan: TransitionPlan, t: Float) -> CGImage? {
        let b = buffers[next]
        _ = plan.applyMaskDelta(dst: b.bytes, newPixels: source.bytes, width: width, height: height, prevT: applied[next], nextT: t)
        applied[next] = t
        next ^= 1
        return b.image(width: width, height: height)
    }
}

/// RGBA bytes an image reads in place: each image keeps its buffer alive till it's gone.
private final class RevealBuffer: @unchecked Sendable {
    let bytes: UnsafeMutablePointer<UInt8>
    let count: Int

    init(count: Int, fill: UInt8) {
        self.count = count
        bytes = .allocate(capacity: count)
        bytes.initialize(repeating: fill, count: count)
    }

    deinit { bytes.deallocate() }

    func image(width: Int, height: Int) -> CGImage? {
        let info = Unmanaged.passRetained(self).toOpaque()
        guard let provider = CGDataProvider(dataInfo: info, data: bytes, size: count, releaseData: { info, _, _ in
            if let info { Unmanaged<RevealBuffer>.fromOpaque(info).release() }
        }) else {
            Unmanaged<RevealBuffer>.fromOpaque(info).release()
            return nil
        }
        return CGImage(width: width, height: height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: width * 4,
                       space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    }
}