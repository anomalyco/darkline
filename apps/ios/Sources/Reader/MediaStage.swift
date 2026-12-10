import AVFoundation
import AVKit
import ReaderFFI
import UIKit

/// A page's media on the page surface: a play badge on each clip (a capsule at the corner of a
/// poster the page already draws, or a framed card where there's none), the one video playing over
/// its rect with its controls (`MediaStageView`), full screen in the system's player, and what
/// couldn't play under its rect. Everything sits in the page's `mediaHost`, in page space, so
/// scrolling and pinching move it with the page at no cost; it's placed once a page appearance, a
/// layout, a zoom or a change of clip, never as the pages scroll. The controls and badges keep one
/// size on screen (44 points a target) by a counter-scale set when a zoom ends.
@MainActor
final class MediaDriver: NSObject, AVPlayerViewControllerDelegate {
    /// What a page's media were laid out for.
    struct LayoutKey: Equatable {
        let rev: Int
        let zoom: Int
        let version: Int
    }

    private unowned let host: ReaderController
    private var playback: MediaPlayback { host.session.media }
    /// The video's stage, made the first time a video plays (a document without one never has it).
    private var stageView: MediaStageView?
    private weak var fullScreen: AVPlayerViewController?
    private var zoom: CGFloat { max(host.pageZoom, 0.01) }

    init(host: ReaderController) {
        self.host = host
        super.init()
        playback.changed = { [weak self] in self?.refresh() }
        playback.ticked = { [weak self] in self?.tick() }
    }

    private var stage: MediaStageView {
        if let s = stageView { return s }
        let s = MediaStageView()
        s.onToggle = { [weak self] in self?.playback.toggle() }
        s.onClose = { [weak self] in self?.playback.stop() }
        s.onFullScreen = { [weak self] in self?.enterFullScreen() }
        s.onMute = { [weak self] in
            guard let self else { return }
            self.playback.setMuted(!self.playback.muted)
        }
        s.onSeek = { [weak self] t, exact in self?.playback.seek(to: t, exact: exact) }
        stageView = s
        return s
    }

    /// A touch on a badge, the stage or a problem: theirs, not the page's taps.
    func owns(_ view: UIView) -> Bool {
        var v: UIView? = view
        while let c = v {
            if c is MediaHostView { return true }
            if c is PageView { return false }
            v = c.superview
        }
        return false
    }

    /// Page view `v` shown or laid out again: its badges, the stage if its clip plays there, what
    /// couldn't play. A page with no media makes nothing (one cheap core call, no host).
    func layout(_ v: PageView) {
        let page = v.page
        let rev = host.session.annotationsRevision(of: page)
        let items = playback.items(page, rev: rev)
        guard !items.isEmpty else {
            if v.hasMediaHost { v.clearMedia() }
            return
        }
        let key = LayoutKey(rev: rev, zoom: Int((zoom * 100).rounded()), version: playback.version)
        guard v.mediaLayoutKey != key else { return }
        v.mediaLayoutKey = key
        let mediaHost = v.mediaHost
        for s in mediaHost.subviews where s !== stageView { s.removeFromSuperview() }
        let scale = v.scale
        let clip = playback.clip
        var staged = false
        for item in items where item.kind != UInt32(READER_MEDIA_3D) && !item.isHidden {
            let rect = item.rect.applying(.init(scaleX: scale, y: scale))
            if let clip, clip.isVideo, clip.page == page, clip.item.index == item.index {
                staged = true
                let stage = self.stage
                if stage.superview !== mediaHost { mediaHost.addSubview(stage) }
                stage.pageRect = item.rect
                stage.title = clip.title
                stage.frame = rect
                stage.setZoom(zoom)
                if fullScreen == nil, stage.playerLayer.player !== playback.player { stage.playerLayer.player = playback.player }
                stage.update(playback)
                continue
            }
            let isCurrent = clip.map { $0.page == page && $0.item.index == item.index } == true
            let badge = MediaBadgeView(item: item, playing: isCurrent && playback.playing, ended: isCurrent && playback.ended)
            badge.onPlay = { [weak self] in self?.playback.tap(item, page: page) }
            if item.hasVideo { badge.onFullScreen = { [weak self] in self?.playFullScreen(item, page: page) } }
            mediaHost.insertSubview(badge, at: 0)
            badge.place(in: rect, zoom: zoom)
        }
        if !staged, let s = stageView, s.superview === mediaHost { detachStage() }
        if let p = playback.problem, p.page == page, let item = items.first(where: { $0.index == p.index }) {
            let view = MediaProblemView(problem: p)
            view.onClose = { [weak self] in self?.playback.dismissProblem() }
            if p.canSave { view.onSave = { [weak self] in self?.playback.save(page: page, index: p.index) } }
            mediaHost.addSubview(view)
            view.place(under: item.rect.applying(.init(scaleX: scale, y: scale)), in: v.bounds, zoom: zoom)
        }
    }

    /// The clip or problem changed: the pages on screen lay their media out again; full screen once
    /// a clip asked for it opens.
    private func refresh() {
        if playback.clip?.isVideo != true, stageView?.superview != nil { detachStage() }
        for v in host.pageViews { layout(v) }
        if playback.wantsFullScreen, !playback.loading, playback.player?.currentItem != nil {
            playback.wantsFullScreen = false
            enterFullScreen()
        }
        if UIAccessibility.isVoiceOverRunning { UIAccessibility.post(notification: .layoutChanged, argument: nil) }
    }

    private func tick() {
        if let s = stageView, s.superview != nil { s.update(playback) }
    }

    private func detachStage() {
        stageView?.playerLayer.player = nil
        stageView?.removeFromSuperview()
    }

    /// The view moved (`visible`, content points at zoom 1): a video whose rect left it pauses.
    func scrolled(visible: CGRect) {
        guard let c = playback.clip, c.isVideo, playback.playing, fullScreen == nil, let f = host.pageFrame(c.page) else { return }
        let scale = host.pageScale
        let r = c.item.rect.applying(.init(scaleX: scale, y: scale)).offsetBy(dx: f.minX, dy: f.minY)
        if !r.intersects(visible) { playback.pause() }
    }

    func zoomBegan() { stageView?.zooming = true }

    /// The zoom settled at `scale`: badges and controls back to their size on screen.
    func zoomEnded(_ scale: CGFloat) {
        stageView?.zooming = false
        for v in host.pageViews where v.hasMediaHost { layout(v) }
    }

    // MARK: Full screen

    /// VoiceOver's Full screen on a clip not playing: it plays, then goes full screen once open.
    private func playFullScreen(_ item: PageMedia, page: Int) {
        if let c = playback.clip, c.page == page, c.item.index == item.index, playback.player?.currentItem != nil {
            if !playback.playing { playback.resume() }
            return enterFullScreen()
        }
        playback.wantsFullScreen = true
        playback.tap(item, page: page)
    }

    /// The system's player over the whole screen, with the same player (its place and buffer kept):
    /// the page's layer lets go of it first, one layer at a time.
    private func enterFullScreen() {
        guard fullScreen == nil, let player = playback.player, player.currentItem != nil else { return }
        stageView?.playerLayer.player = nil
        let vc = AVPlayerViewController()
        vc.player = player
        // Over the whole screen with the reader kept under it (as the image viewer): .fullScreen
        // takes the reader's view out, and SwiftUI then takes the document as closed.
        vc.modalPresentationStyle = .overFullScreen
        vc.showsPlaybackControls = true
        // No picture in picture: the app has no background audio, and the clip pauses as it leaves.
        vc.allowsPictureInPicturePlayback = false
        vc.entersFullScreenWhenPlaybackBegins = false
        vc.exitsFullScreenWhenPlaybackEnds = false
        vc.updatesNowPlayingInfoCenter = false
        vc.delegate = self
        fullScreen = vc
        // Complete on the next frame (DESIGN.md: nothing slides in); leaving is the player's own.
        host.present(vc, animated: false)
        // The reader stays under it: VoiceOver keeps to the player (as the image viewer).
        vc.view.accessibilityViewIsModal = true
        if !playback.playing { playback.resume() }
    }

    nonisolated func playerViewController(_ playerViewController: AVPlayerViewController, willEndFullScreenPresentationWithAnimationCoordinator coordinator: UIViewControllerTransitionCoordinator) {
        _ = MainActor.assumeIsolated {
            coordinator.animate(alongsideTransition: nil) { [weak self] context in
                if !context.isCancelled { self?.fullScreenEnded() }
            }
        }
    }

    /// The full-screen player went (its Done, a swipe down, or the reader showing again): the page
    /// takes the video back if it's still in view, else it pauses.
    func fullScreenEnded() {
        guard let vc = fullScreen, vc.presentingViewController == nil || vc.isBeingDismissed else { return }
        fullScreen = nil
        guard let c = playback.clip, c.isVideo else { return }
        if let s = stageView, let v = host.pageViews.first(where: { $0.page == c.page }), s.superview === v.mediaHostView {
            s.playerLayer.player = playback.player
            s.update(playback)
        } else {
            playback.pause()
        }
    }
}

/// A page's media container (`PageView.mediaHost`): above the tiles, below search hits and markers.
/// It takes no touch itself, only its badges', stage's and problems'.
final class MediaHostView: UIView {
    override func hitTest(_ point: CGPoint, with event: UIEvent?) -> UIView? {
        let v = super.hitTest(point, with: event)
        return v === self ? nil : v
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        subviews.contains { !$0.isHidden && $0.point(inside: convert(point, to: $0), with: event) }
    }
}

/// A media view VoiceOver reads where it falls among the page's lines.
@MainActor
protocol MediaAccessible: UIView {
    /// Where it is on the page (page points).
    var pageRect: CGRect { get }
}

/// Colours on the paper (white whatever the appearance): ink, its muted tone, the frame.
private enum Paper {
    static let ink = UIColor(white: 0.1, alpha: 1)
    static let muted = UIColor(white: 0.38, alpha: 1)
    static let frame = UIColor(white: 0.82, alpha: 1)
}

private func symbol(_ name: String, size: CGFloat = 17) -> UIImage? {
    UIImage(systemName: name, withConfiguration: UIImage.SymbolConfiguration(pointSize: size, weight: .semibold))
}

/// A clip's play badge. With a poster (the page draws it): a capsule at the rect's corner, or in its
/// middle when the rect is small, the poster left as it is; with none, a framed paper card over the
/// rect: the clip's kind, its title and a play pill in the theme colour. Either takes the tap.
@MainActor
final class MediaBadgeView: UIControl, MediaAccessible {
    let pageRect: CGRect
    var onPlay: (@MainActor () -> Void)?
    var onFullScreen: (@MainActor () -> Void)?
    private let item: PageMedia
    private let symbolName: String
    private let content = UIView()
    private let pill = UIView()
    private let glyph = UIImageView()
    private let titleLabel = UILabel()
    private let pillLabel = UILabel()
    private let kindIcon = UIImageView()
    private static let height: CGFloat = 44

    init(item: PageMedia, playing: Bool, ended: Bool = false) {
        self.item = item
        self.symbolName = playing ? "pause.fill" : (ended ? "arrow.clockwise" : "play.fill")
        pageRect = item.rect
        super.init(frame: .zero)
        let title = MediaPlayback.title(item)
        let actionLabel = playing ? Strings.mediaPause : (ended ? Strings.mediaPlayAgain : Strings.mediaPlay)
        glyph.image = symbol(symbolName)
        glyph.contentMode = .center
        titleLabel.text = title
        titleLabel.lineBreakMode = .byTruncatingMiddle
        titleLabel.font = .preferredFont(forTextStyle: .subheadline)
        titleLabel.adjustsFontForContentSizeCategory = false
        content.isUserInteractionEnabled = false
        addSubview(content)
        if item.hasPoster {
            // On the poster: the pills' base surface, framed, raised a little.
            content.backgroundColor = UIColor(resource: .bgBase)
            content.layer.borderColor = UIColor(resource: .border).cgColor
            content.layer.borderWidth = 1
            content.layer.shadowColor = UIColor.black.cgColor
            content.layer.shadowOpacity = 0.18
            content.layer.shadowRadius = 4
            content.layer.shadowOffset = CGSize(width: 0, height: 1)
            glyph.tintColor = .label
            titleLabel.textColor = .label
            content.addSubview(glyph)
            content.addSubview(titleLabel)
        } else {
            backgroundColor = Palette.paper
            layer.borderColor = Paper.frame.cgColor
            layer.borderWidth = 1
            layer.cornerRadius = 4
            clipsToBounds = true
            kindIcon.image = symbol(item.hasVideo ? "film" : "waveform", size: 24)
            kindIcon.tintColor = Paper.muted
            kindIcon.contentMode = .center
            titleLabel.textColor = Paper.ink
            titleLabel.textAlignment = .center
            pill.backgroundColor = Palette.accent
            glyph.tintColor = .white
            pillLabel.text = actionLabel
            pillLabel.textColor = .white
            pillLabel.font = .systemFont(ofSize: 15, weight: .semibold)
            pill.addSubview(glyph)
            pill.addSubview(pillLabel)
            for v in [kindIcon, titleLabel, pill] { content.addSubview(v) }
        }
        isAccessibilityElement = true
        accessibilityLabel = title
        accessibilityTraits = [.button, .startsMediaSession]
        var actions = [UIAccessibilityCustomAction(name: actionLabel) { [weak self] _ in
            MainActor.assumeIsolated { self?.onPlay?() }
            return true
        }]
        if item.hasVideo {
            actions.append(UIAccessibilityCustomAction(name: Strings.mediaFullscreen) { [weak self] _ in
                MainActor.assumeIsolated { self?.onFullScreen?() }
                return true
            })
        }
        accessibilityCustomActions = actions
        accessibilityIdentifier = "media-badge-\(item.index)"
        // A plain control sends no primary action of its own: the tap is its touch up inside.
        addAction(UIAction { [weak self] _ in self?.onPlay?() }, for: .touchUpInside)
    }

    required init?(coder: NSCoder) { fatalError() }

    override func accessibilityActivate() -> Bool {
        onPlay?()
        return true
    }

    /// Over `rect` (this page view's points) at `zoom`: the badge 44 points on screen whatever the zoom.
    func place(in rect: CGRect, zoom: CGFloat) {
        let k = 1 / zoom
        let screen = CGSize(width: rect.width * zoom, height: rect.height * zoom)
        if item.hasPoster {
            // Its title beside the glyph when the rect is wide enough to keep the poster clear.
            let wide = screen.width >= 200 && screen.height >= 88
            let textWidth = wide ? min(titleLabel.sizeThatFits(CGSize(width: 1000, height: 44)).width, min(180, screen.width - 72)) : 0
            let w = Self.height + (wide ? textWidth + 12 : 0)
            bounds = CGRect(x: 0, y: 0, width: w, height: Self.height)
            content.frame = bounds
            content.layer.cornerRadius = Self.height / 2
            content.layer.shadowPath = UIBezierPath(roundedRect: bounds, cornerRadius: Self.height / 2).cgPath
            glyph.frame = CGRect(x: 0, y: 0, width: Self.height, height: Self.height)
            titleLabel.isHidden = !wide
            titleLabel.frame = CGRect(x: Self.height - 4, y: 0, width: textWidth, height: Self.height)
            transform = CGAffineTransform(scaleX: k, y: k)
            // Small: in the middle; else at the bottom-leading corner, 8 points in.
            let small = screen.width < 120 || screen.height < 88
            let inset = 8 * k
            center = small ? CGPoint(x: rect.midX, y: rect.midY)
                : CGPoint(x: rect.minX + inset + w * k / 2, y: rect.maxY - inset - Self.height * k / 2)
        } else {
            transform = .identity
            frame = rect
            // Room for the kind's icon, the title and the pill; the title and the pill; or a compact pill alone.
            let withIcon = screen.height >= 124 && screen.width >= 120
            let withTitle = withIcon || (screen.height >= 84 && screen.width >= 120)
            let compact = !withIcon && !withTitle
            kindIcon.isHidden = !withIcon
            titleLabel.isHidden = !withTitle
            backgroundColor = compact ? .clear : Palette.paper
            layer.borderWidth = compact ? 0 : 1
            let availW = max(screen.width - (compact ? 0 : 16), 1)
            let availH = max(screen.height - (compact ? 0 : 8), 1)
            let pillH = min(Self.height, availH)
            let fontSize = min(15, max(9, floor(pillH * 0.52)))
            let iconSize = min(15, max(8, floor(pillH * 0.48)))
            pillLabel.font = .systemFont(ofSize: fontSize, weight: .semibold)
            glyph.image = symbol(symbolName, size: iconSize)
            let textW = ceil(pillLabel.sizeThatFits(CGSize(width: 200, height: pillH)).width)
            let sidePad = max(5, floor(pillH * 0.3))
            let gap = max(3, floor(pillH * 0.16))
            let iconW = max(iconSize + 2, floor(pillH * 0.45))
            let labeledW = sidePad + iconW + gap + textW + sidePad
            let soundCompact = compact && item.kind == UInt32(READER_MEDIA_SOUND)
            let showLabel = !soundCompact && pillH >= 14 && labeledW <= availW
            pillLabel.isHidden = !showLabel
            let pillW = showLabel ? min(max(labeledW, min(availW, pillH * 2.2)), availW) : min(availW, max(pillH, iconW + 2 * sidePad))
            let w = compact ? pillW : max(min(availW, 240), pillW)
            let h: CGFloat = (withIcon ? 36 : 0) + (withTitle ? 30 : 0) + pillH
            content.transform = .identity
            content.bounds = CGRect(x: 0, y: 0, width: w, height: h)
            content.transform = CGAffineTransform(scaleX: k, y: k)
            content.center = CGPoint(x: rect.width / 2, y: rect.height / 2)
            // No card over a sound: the page shows its own icon and words, which a worded pill in the
            // middle covered. Its glyph alone at the rect's trailing side, where the rect is wide
            // enough to leave the rest clear.
            if soundCompact, screen.width >= 2 * w + 16 {
                content.center = CGPoint(x: rect.width - (8 + w / 2) * k, y: rect.height / 2)
            }
            var y: CGFloat = 0
            if withIcon {
                kindIcon.frame = CGRect(x: 0, y: 0, width: w, height: 32)
                y = 36
            }
            if withTitle {
                titleLabel.frame = CGRect(x: 0, y: y, width: w, height: 22)
                y += 30
            }
            pill.frame = CGRect(x: (w - pillW) / 2, y: y, width: pillW, height: pillH)
            pill.layer.cornerRadius = pillH / 2
            if showLabel {
                let groupW = iconW + gap + textW
                let startX = (pillW - groupW) / 2
                glyph.frame = CGRect(x: startX, y: 0, width: iconW, height: pillH)
                pillLabel.frame = CGRect(x: startX + iconW + gap, y: 0, width: textW, height: pillH)
            } else {
                glyph.frame = CGRect(x: 0, y: 0, width: pillW, height: pillH)
            }
        }
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        // A card takes its whole rect; a capsule its 44-point target.
        bounds.insetBy(dx: min(0, (bounds.width - 44) / 2), dy: min(0, (bounds.height - 44) / 2)).contains(point)
    }
}

/// Why a clip didn't play, under its rect (inside it at the page's foot), at its size on screen: the
/// warning circle and the words in the danger colour on the pills' base surface, Save media… under
/// them when its bytes are in the file, and Close. It stays until it's closed or another clip plays.
@MainActor
final class MediaProblemView: UIView, MediaAccessible {
    private(set) var pageRect: CGRect = .zero
    var onClose: (@MainActor () -> Void)?
    var onSave: (@MainActor () -> Void)? {
        didSet { save.isHidden = onSave == nil }
    }
    private let icon = UIImageView(image: symbol("exclamationmark.circle"))
    private let words = UILabel()
    private let save = UIButton(type: .system)
    private let close = UIButton(type: .system)
    private static let radius: CGFloat = 22

    init(problem: MediaPlayback.Problem) {
        super.init(frame: .zero)
        backgroundColor = UIColor(resource: .bgBase)
        layer.borderColor = UIColor(resource: .border).cgColor
        layer.borderWidth = 1
        layer.shadowColor = UIColor.black.cgColor
        layer.shadowOpacity = 0.18
        layer.shadowRadius = 4
        layer.shadowOffset = CGSize(width: 0, height: 1)
        icon.tintColor = UIColor(resource: .danger)
        icon.contentMode = .center
        icon.isAccessibilityElement = false
        words.numberOfLines = 0
        words.textColor = UIColor(resource: .danger)
        let text = NSMutableAttributedString(string: problem.text, attributes: [.font: UIFont.systemFont(ofSize: 13, weight: .semibold)])
        if let d = problem.detail { text.append(NSAttributedString(string: "\n" + d, attributes: [.font: UIFont.systemFont(ofSize: 13)])) }
        words.attributedText = text
        words.accessibilityIdentifier = "media-problem"
        var config = UIButton.Configuration.plain()
        config.title = Strings.mediaShare
        config.baseForegroundColor = .label
        config.contentInsets = NSDirectionalEdgeInsets(top: 0, leading: 0, bottom: 0, trailing: 0)
        save.configuration = config
        save.contentHorizontalAlignment = .leading
        save.isHidden = true
        save.accessibilityIdentifier = "media-save"
        save.addAction(UIAction { [weak self] _ in self?.onSave?() }, for: .primaryActionTriggered)
        close.setImage(symbol("xmark", size: 14), for: .normal)
        close.tintColor = .label
        close.accessibilityLabel = Strings.close
        close.accessibilityIdentifier = "media-problem-close"
        close.addAction(UIAction { [weak self] _ in self?.onClose?() }, for: .primaryActionTriggered)
        for v in [icon, words, save, close] as [UIView] { addSubview(v) }
        shouldGroupAccessibilityChildren = true
        accessibilityElements = [words, save, close]
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Under `rect` (this page view's points) within `page`, centred on it, at its size on screen;
    /// inside the rect's foot when there's no room under it.
    func place(under rect: CGRect, in page: CGRect, zoom: CGFloat) {
        let k = 1 / zoom
        // [circle | words, then Save media… | Close], one inset in; the words wrap.
        let w: CGFloat = min(340, max(280, rect.width * zoom))
        let textX: CGFloat = 12 + 20 + 8, textWidth = w - textX - 44 - 4
        let textHeight = ceil(words.sizeThatFits(CGSize(width: textWidth, height: .greatestFiniteMagnitude)).height)
        let top: CGFloat = 12
        let h = max(44, top + textHeight + (save.isHidden ? 12 : 36))
        bounds = CGRect(x: 0, y: 0, width: w, height: h)
        icon.frame = CGRect(x: 12, y: top - 2, width: 20, height: 20)
        words.frame = CGRect(x: textX, y: top, width: textWidth, height: textHeight)
        save.frame = CGRect(x: textX, y: top + textHeight, width: textWidth, height: 36)
        close.frame = CGRect(x: w - 48, y: 0, width: 44, height: 44)
        // One radius at any height: it grows, its corners don't.
        layer.cornerRadius = Self.radius
        layer.shadowPath = UIBezierPath(roundedRect: bounds, cornerRadius: Self.radius).cgPath
        transform = CGAffineTransform(scaleX: k, y: k)
        let gap = 6 * k, sw = w * k, sh = h * k
        let x = min(max(rect.midX, page.minX + sw / 2 + 4 * k), page.maxX - sw / 2 - 4 * k)
        let below = rect.maxY + gap + sh <= page.maxY
        center = CGPoint(x: x, y: below ? rect.maxY + gap + sh / 2 : rect.maxY - gap - sh / 2)
        pageRect = CGRect(x: rect.minX, y: rect.maxY, width: rect.width, height: 1)
    }
}

/// The video playing on its page: an opaque black backdrop (letterbox bars never show the poster
/// under it), the player's layer over the clip's rect, and the controls: play or pause, the place
/// (a scrubber and the time), mute, full screen and close, 44 points each on screen. While it plays
/// a tap on the video shows or hides them, and they hide by themselves 3 s on, but not under
/// VoiceOver; paused, they stay, its only way back to playing or closing.
@MainActor
final class MediaStageView: UIView, MediaAccessible {
    let playerLayer = AVPlayerLayer()
    var pageRect: CGRect = .zero
    var title = "" {
        didSet { accessibilityLabel = title }
    }
    var onToggle: (@MainActor () -> Void)?
    var onClose: (@MainActor () -> Void)?
    var onFullScreen: (@MainActor () -> Void)?
    var onMute: (@MainActor () -> Void)?
    var onSeek: (@MainActor (Double, Bool) -> Void)?
    var zooming = false {
        didSet { if zooming != oldValue { controls.isHidden = zooming || !controlsShown } }
    }
    private let controls = MediaControlsView()
    private let spinner = UIActivityIndicatorView(style: .medium)
    private var zoom: CGFloat = 1
    private var controlsShown = true
    private var playing = false
    private var hideAfter = 0
    private var loadingSince: CFTimeInterval?

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isOpaque = true
        clipsToBounds = false
        playerLayer.videoGravity = .resizeAspect
        playerLayer.actions = ["bounds": NSNull(), "position": NSNull(), "frame": NSNull()]
        layer.addSublayer(playerLayer)
        spinner.color = .white
        spinner.hidesWhenStopped = true
        addSubview(spinner)
        addSubview(controls)
        controls.play.addAction(UIAction { [weak self] _ in
            self?.onToggle?()
            self?.scheduleHide()
        }, for: .primaryActionTriggered)
        controls.close.addAction(UIAction { [weak self] _ in self?.onClose?() }, for: .primaryActionTriggered)
        controls.full.addAction(UIAction { [weak self] _ in self?.onFullScreen?() }, for: .primaryActionTriggered)
        controls.mute.addAction(UIAction { [weak self] _ in
            self?.onMute?()
            self?.scheduleHide()
        }, for: .primaryActionTriggered)
        controls.slider.addAction(UIAction { [weak self] a in
            guard let s = a.sender as? UISlider else { return }
            self?.onSeek?(Double(s.value), false)
            self?.scheduleHide()
        }, for: .valueChanged)
        controls.slider.addAction(UIAction { [weak self] a in
            guard let s = a.sender as? UISlider else { return }
            self?.onSeek?(Double(s.value), true)
            self?.scheduleHide()
        }, for: [.touchUpInside, .touchUpOutside, .touchCancel])
        addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped)))
        isAccessibilityElement = false
        shouldGroupAccessibilityChildren = true
        accessibilityContainerType = .semanticGroup
    }

    required init?(coder: NSCoder) { fatalError() }

    override var accessibilityElements: [Any]? {
        get { controls.elements }
        set {}
    }

    /// VoiceOver's escape (two-finger scrub): the video stops, its badge back on the page.
    override func accessibilityPerformEscape() -> Bool {
        onClose?()
        return true
    }

    func setZoom(_ z: CGFloat) {
        zoom = z
        setNeedsLayout()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        playerLayer.frame = bounds
        CATransaction.commit()
        let k = 1 / zoom
        let screenWidth = bounds.width * zoom, screenHeight = bounds.height * zoom
        let w = controls.fit(width: max(screenWidth - 16, 148))
        controls.transform = .identity
        controls.bounds = CGRect(x: 0, y: 0, width: w, height: MediaControlsView.height)
        controls.transform = CGAffineTransform(scaleX: k, y: k)
        // Inside the video's foot, 8 in; under it when the video is too short to hold them.
        let h = MediaControlsView.height * k
        let inside = screenHeight >= MediaControlsView.height + 24
        controls.center = CGPoint(x: bounds.midX, y: inside ? bounds.maxY - 8 * k - h / 2 : bounds.maxY + 6 * k + h / 2)
        spinner.transform = CGAffineTransform(scaleX: k, y: k)
        spinner.center = CGPoint(x: bounds.midX, y: bounds.midY)
    }

    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        super.point(inside: point, with: event) || (!controls.isHidden && controls.frame.contains(point))
    }

    /// The controls show the clip's state now.
    func update(_ p: MediaPlayback) {
        playing = p.playing
        controls.update(time: p.time, duration: p.duration, playing: p.playing, muted: p.muted)
        controls.slider.accessibilityLabel = title
        // Progress only past 150 ms of opening, never a flash of a spinner for a quick one.
        if p.loading {
            if loadingSince == nil {
                loadingSince = CACurrentMediaTime()
                DispatchQueue.main.asyncAfter(deadline: .now() + 0.15) { [weak self] in
                    guard let self, self.loadingSince != nil else { return }
                    self.spinner.startAnimating()
                }
            }
        } else {
            loadingSince = nil
            spinner.stopAnimating()
        }
        if !p.playing { showControls() } else if hideAfter == 0 { scheduleHide() }
    }

    @objc private func tapped() {
        if controlsShown, playing { hideControls(fade: false) } else {
            showControls()
            scheduleHide()
        }
    }

    private func showControls() {
        hideAfter += 1
        controlsShown = true
        controls.layer.removeAllAnimations()
        controls.alpha = 1
        controls.isHidden = zooming
    }

    /// Hides the controls 3 s from now if the clip's playing then and nothing touched them since.
    private func scheduleHide() {
        hideAfter += 1
        let n = hideAfter
        DispatchQueue.main.asyncAfter(deadline: .now() + 3) { [weak self] in
            guard let self, self.hideAfter == n, self.playing, !UIAccessibility.isVoiceOverRunning, !self.controls.slider.isTracking else { return }
            self.hideControls(fade: true)
        }
    }

    private func hideControls(fade: Bool) {
        guard !UIAccessibility.isVoiceOverRunning else { return }
        controlsShown = false
        hideAfter += 1
        let n = hideAfter
        // Leaving may fade (DESIGN.md), without one under Reduce Motion's short close.
        guard fade else {
            controls.isHidden = true
            return
        }
        UIView.animate(withDuration: 0.2, animations: { self.controls.alpha = 0 }) { _ in
            guard self.hideAfter == n else { return }
            self.controls.isHidden = true
            self.controls.alpha = 1
        }
    }
}

/// The inline video's controls: one capsule (its radius half its height), its items 44 points and
/// one inset (4) from its edge, so each is a concentric capsule. Narrow, it drops the scrubber, then
/// the time, then mute; play, full screen and close always stay.
@MainActor
final class MediaControlsView: UIView {
    static let height: CGFloat = 52
    private static let item: CGFloat = 44
    private static let inset: CGFloat = 4
    let play = MediaControlsView.button("play.fill", Strings.mediaPlay, "media-play")
    let mute = MediaControlsView.button("speaker.wave.2.fill", Strings.mediaMute, "media-mute")
    let full = MediaControlsView.button("arrow.up.left.and.arrow.down.right", Strings.mediaFullscreen, "media-fullscreen")
    let close = MediaControlsView.button("xmark", Strings.mediaClose, "media-close")
    let slider = UISlider()
    private let timeLabel = UILabel()
    // A thin material took the frame's tone, so the white glyphs sank into a bright one: the
    // thickest dark style with a black wash under them holds over any frame.
    private let back = UIVisualEffectView(effect: UIBlurEffect(style: .systemChromeMaterialDark))
    private var showsMute = true, showsTime = true, showsScrub = true
    private var time: Double = 0, duration: Double = 0

    override init(frame: CGRect) {
        super.init(frame: frame)
        // The time reads left to right in every language, its digits tabular.
        semanticContentAttribute = .forceLeftToRight
        back.clipsToBounds = true
        back.contentView.backgroundColor = UIColor.black.withAlphaComponent(0.4)
        back.isUserInteractionEnabled = false
        addSubview(back)
        timeLabel.font = .monospacedDigitSystemFont(ofSize: 13, weight: .medium)
        timeLabel.textColor = .white
        timeLabel.textAlignment = .center
        timeLabel.isAccessibilityElement = false
        slider.minimumTrackTintColor = .white
        slider.maximumTrackTintColor = UIColor.white.withAlphaComponent(0.3)
        slider.setThumbImage(Self.thumb, for: .normal)
        slider.semanticContentAttribute = .forceLeftToRight
        slider.accessibilityIdentifier = "media-scrub"
        for v in [play, slider, timeLabel, mute, full, close] as [UIView] { addSubview(v) }
    }

    required init?(coder: NSCoder) { fatalError() }

    private static let thumb: UIImage = UIGraphicsImageRenderer(size: CGSize(width: 14, height: 14)).image { c in
        UIColor.white.setFill()
        c.cgContext.fillEllipse(in: CGRect(x: 0, y: 0, width: 14, height: 14))
    }

    private static func button(_ name: String, _ label: String, _ id: String) -> UIButton {
        let b = UIButton(type: .system)
        b.setImage(symbol(name), for: .normal)
        b.tintColor = .white
        b.accessibilityLabel = label
        b.accessibilityIdentifier = id
        return b
    }

    /// VoiceOver's order: what's shown, left to right.
    var elements: [Any] {
        guard !isHidden else { return [] }
        return [play, slider, mute, full, close].filter { !$0.isHidden }
    }

    /// Its width within `width` (points on screen): what fits shown, the rest dropped.
    func fit(width: CGFloat) -> CGFloat {
        let fixed = Self.inset * 2 + Self.item * 3
        showsMute = width >= fixed + Self.item
        showsTime = width >= fixed + Self.item + 96
        showsScrub = width >= fixed + Self.item + 96 + 80
        mute.isHidden = !showsMute
        timeLabel.isHidden = !showsTime
        slider.isHidden = !showsScrub
        setNeedsLayout()
        return showsScrub ? min(width, 560) : fixed + (showsMute ? Self.item : 0) + (showsTime ? 96 : 0)
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        back.frame = bounds
        back.layer.cornerRadius = bounds.height / 2
        let i = Self.inset, s = Self.item
        play.frame = CGRect(x: i, y: i, width: s, height: s)
        var right = bounds.width - i
        for b in [close, full] + (showsMute ? [mute] : []) {
            right -= s
            b.frame = CGRect(x: right, y: i, width: s, height: s)
        }
        if showsTime {
            right -= 96
            timeLabel.frame = CGRect(x: right, y: i, width: 96, height: s)
        }
        let left = i + s + 4
        slider.frame = CGRect(x: left, y: i, width: max(0, right - left - 4), height: s)
    }

    func update(time: Double, duration: Double, playing: Bool, muted: Bool) {
        play.setImage(symbol(playing ? "pause.fill" : "play.fill"), for: .normal)
        play.accessibilityLabel = playing ? Strings.mediaPause : Strings.mediaPlay
        mute.setImage(symbol(muted ? "speaker.slash.fill" : "speaker.wave.2.fill"), for: .normal)
        mute.accessibilityLabel = muted ? Strings.mediaUnmute : Strings.mediaMute
        timeLabel.text = MediaTime.pair(time, duration)
        slider.maximumValue = Float(max(duration, 0.1))
        if !slider.isTracking { slider.value = Float(time) }
        slider.accessibilityValue = MediaTime.pair(time, duration)
    }
}
