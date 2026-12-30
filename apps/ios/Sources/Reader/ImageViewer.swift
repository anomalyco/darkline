import ImageIO
import ReaderFFI
import UIKit

/// A figure of the document, as the image viewer steps through them: its page (0-based), its
/// region there, its alt text and its caption (its own, or the one its run shares).
struct FigureRef: Sendable {
    let page: Int
    let rect: CGRect
    let alt: String
    var caption: String?

    func matches(page p: Int, rect r: CGRect) -> Bool {
        page == p && abs(rect.minX - r.minX) < 1 && abs(rect.minY - r.minY) < 1 && abs(rect.width - r.width) < 1
    }

    /// The figures among `blocks` in reading order, each with its caption: a caption after
    /// figures is theirs (Figure 2's two halves share one), other words end the wait (as the
    /// core's reader_export::figures).
    static func list(_ blocks: [FlowBlock]) -> [FigureRef] {
        var out: [FigureRef] = [], waiting: [Int] = []
        for b in blocks {
            switch b.kind {
            case .figure:
                guard let r = b.region else { continue }
                waiting.append(out.count)
                out.append(FigureRef(page: r.page, rect: r.rect, alt: b.alt ?? "", caption: nil))
            case .caption:
                for i in waiting { out[i].caption = b.text }
                waiting = []
            case .page: break
            default: waiting = []
            }
        }
        return out
    }

    /// Every figure of the document in reading order (reader_figures: the index every platform
    /// has), off the main thread; nil when cancelled or failed.
    static func all(_ doc: FfiDocument, cancel: Cancel) -> [FigureRef]? {
        var s: OpaquePointer?
        guard reader_figures(doc.handle, cancel.handle, &s) == READER_STATUS_OK, let s else { return nil }
        defer { reader_string_free(s) }
        var len = 0
        guard let bytes = reader_string_utf8(s, &len), !cancel.isCancelled else { return nil }
        guard let root = try? JSONSerialization.jsonObject(with: Data(bytes: bytes, count: len)) as? [String: Any], let figures = root["figures"] as? [[String: Any]] else { return nil }
        return figures.compactMap { f in
            guard let page = f["page"] as? Int, let r = f["rect"] as? [Double], r.count == 4 else { return nil }
            return FigureRef(page: page - 1, rect: CGRect(x: r[0], y: r[1], width: r[2] - r[0], height: r[3] - r[1]), alt: f["alt"] as? String ?? "", caption: f["caption"] as? String)
        }
    }

    /// The image the figure is, when it's exactly one (reader_figure_image): its file as stored
    /// (JPEG, JPEG 2000) or a PNG of it, and the file's extension; nil for a figure that's drawn.
    func image(_ doc: FfiDocument, cancel: Cancel) -> (data: Data, ext: String)? {
        var b: OpaquePointer?
        var format: UInt32 = 0
        let r = ReaderRect(x0: Float(rect.minX), y0: Float(rect.minY), x1: Float(rect.maxX), y1: Float(rect.maxY))
        guard reader_figure_image(doc.handle, UInt32(page), r, cancel.handle, &b, &format) == READER_STATUS_OK, let b else { return nil }
        defer { reader_bytes_free(b) }
        var len = 0
        guard let bytes = reader_bytes_data(b, &len), len > 0 else { return nil }
        let ext = switch Int32(format) {
        case READER_IMAGE_JPEG: "jpg"
        case READER_IMAGE_JP2: "jp2"
        default: "png"
        }
        return (Data(bytes: bytes, count: len), ext)
    }
}

/// Reading mode's image viewer, as the desktop's (the lightbox Apple Books, Kindle and the
/// Wikipedia app share): the whole screen, the picture fitted on a near-black ground whatever the
/// theme, its place ("Image 3 of 17 · page 5") and caption above. A swipe steps through every
/// figure of the document in reading order (mirrored right to left), not past either end; a
/// pinch or a double tap (fit or twice) zooms and a drag pans; Show on page, Copy image and Save
/// image (the share sheet). A swipe down, the close button or the escape gesture closes it, at
/// once, as it opened; VoiceOver's actions (and a three-finger swipe) step between the pictures.
final class ImageViewerController: UIViewController, UICollectionViewDataSource, UICollectionViewDelegate, UIGestureRecognizerDelegate {
    private let document: FfiDocument
    private var figures: [FigureRef]
    /// The document's whole list (else the figures flowed so far: the place is the page alone).
    private var complete: Bool
    private var index: Int
    private let rtl: Bool
    /// The document's name without .pdf, for the shared file's.
    private let name: String
    var onShowOnPage: ((FigureRef) -> Void)?
    var onClose: ((FigureRef) -> Void)?

    private static let ground = UIColor(white: 0.04, alpha: 1)
    private let layout = PagesLayout()
    private lazy var pages = UICollectionView(frame: .zero, collectionViewLayout: layout)
    private let header = UIView(), footer = UIView()
    private let place = UILabel(), caption = UILabel(), note = UILabel()
    private let closeButton = UIButton(type: .system), pageButton = UIButton(type: .system), copyButton = UIButton(type: .system), shareButton = UIButton(type: .system)
    private let dismissPan = UIPanGestureRecognizer()
    private var laidOut: CGSize = .zero
    private let pictures = NSCache<NSString, UIImage>()
    private var rendering: [String: Cancel] = [:]
    private let queue: OperationQueue = {
        let q = OperationQueue()
        q.maxConcurrentOperationCount = 2
        q.qualityOfService = .userInitiated
        return q
    }()

    init(document: FfiDocument, figures: [FigureRef], at index: Int, complete: Bool, rtl: Bool, name: String) {
        self.document = document
        self.figures = figures
        self.index = index
        self.complete = complete
        self.rtl = rtl
        self.name = name
        super.init(nibName: nil, bundle: nil)
        modalPresentationStyle = .overFullScreen
        modalPresentationCapturesStatusBarAppearance = true
        overrideUserInterfaceStyle = .dark
        pictures.countLimit = 6
    }

    required init?(coder: NSCoder) { fatalError() }

    private var current: FigureRef { figures[index] }

    override var preferredStatusBarStyle: UIStatusBarStyle { .lightContent }

    override func viewDidLoad() {
        super.viewDidLoad()
        view.backgroundColor = Self.ground
        view.accessibilityViewIsModal = true
        layout.scrollDirection = .horizontal
        layout.minimumLineSpacing = 0
        layout.minimumInteritemSpacing = 0
        pages.frame = view.bounds
        pages.autoresizingMask = [.flexibleWidth, .flexibleHeight]
        pages.backgroundColor = .clear
        pages.isPagingEnabled = true
        pages.showsHorizontalScrollIndicator = false
        pages.contentInsetAdjustmentBehavior = .never
        pages.semanticContentAttribute = rtl ? .forceRightToLeft : .forceLeftToRight
        pages.register(ZoomPage.self, forCellWithReuseIdentifier: "p")
        pages.dataSource = self
        pages.delegate = self
        pages.accessibilityIdentifier = "image-viewer"
        view.addSubview(pages)

        for bar in [header, footer] {
            bar.backgroundColor = Self.ground.withAlphaComponent(0.72)
            view.addSubview(bar)
        }
        place.font = .preferredFont(forTextStyle: .headline)
        place.adjustsFontForContentSizeCategory = true
        place.textColor = .white
        place.textAlignment = .center
        place.accessibilityIdentifier = "image-position"
        caption.font = .preferredFont(forTextStyle: .subheadline)
        caption.adjustsFontForContentSizeCategory = true
        caption.textColor = UIColor(white: 1, alpha: 0.82)
        caption.textAlignment = .center
        caption.numberOfLines = 2
        // The cell says the place and caption; these are what the eye reads.
        place.isAccessibilityElement = false
        caption.isAccessibilityElement = false
        header.addSubview(place)
        header.addSubview(caption)
        func button(_ b: UIButton, _ symbol: String, _ label: String, _ id: String, _ action: Selector) {
            var c = UIButton.Configuration.plain()
            c.image = UIImage(systemName: symbol)
            c.preferredSymbolConfigurationForImage = UIImage.SymbolConfiguration(textStyle: .title3)
            c.baseForegroundColor = .white
            b.configuration = c
            b.accessibilityLabel = label
            b.accessibilityIdentifier = id
            b.showsLargeContentViewer = true
            b.largeContentTitle = label
            b.addInteraction(UILargeContentViewerInteraction())
            b.addTarget(self, action: action, for: .primaryActionTriggered)
        }
        button(closeButton, "xmark", Strings.close, "image-close", #selector(close))
        button(pageButton, "doc.text", Strings.showOnPage, "image-show-on-page", #selector(showOnPage))
        button(copyButton, "doc.on.doc", Strings.imageCopy, "image-copy", #selector(copyImage))
        button(shareButton, "square.and.arrow.up", Strings.imageSave, "image-save", #selector(share))
        header.addSubview(closeButton)
        for b in [pageButton, copyButton, shareButton] { footer.addSubview(b) }
        note.font = .preferredFont(forTextStyle: .subheadline)
        note.adjustsFontForContentSizeCategory = true
        note.textColor = .white
        note.textAlignment = .center
        note.backgroundColor = UIColor(white: 0.2, alpha: 0.92)
        note.layer.cornerRadius = 12
        note.clipsToBounds = true
        note.alpha = 0
        // A failure stays till it's tapped away (or the next is said).
        note.addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(closeNote)))
        view.addSubview(note)

        dismissPan.addTarget(self, action: #selector(panned(_:)))
        dismissPan.delegate = self
        view.addGestureRecognizer(dismissPan)
        pages.panGestureRecognizer.require(toFail: dismissPan)
        updateChrome()
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        layoutChrome()
        let insets = fitInsets
        for case let c as ZoomPage in pages.visibleCells { c.fitInsets = insets }
        if pages.bounds.size != laidOut {
            laidOut = pages.bounds.size
            layout.itemSize = pages.bounds.size
            layout.invalidateLayout()
            pages.layoutIfNeeded()
            pages.scrollToItem(at: IndexPath(item: index, section: 0), at: .centeredHorizontally, animated: false)
        }
    }

    override func viewDidAppear(_ animated: Bool) {
        super.viewDidAppear(animated)
        preload()
        UIAccessibility.post(notification: .screenChanged, argument: pages.cellForItem(at: IndexPath(item: index, section: 0)))
    }

    override func viewWillTransition(to size: CGSize, with coordinator: any UIViewControllerTransitionCoordinator) {
        super.viewWillTransition(to: size, with: coordinator)
        let i = index
        coordinator.animate(alongsideTransition: nil) { _ in
            self.index = i
            self.pages.scrollToItem(at: IndexPath(item: i, section: 0), at: .centeredHorizontally, animated: false)
        }
    }

    /// The document's whole list in: the same picture, now numbered among them all.
    func setFigures(_ all: [FigureRef], complete: Bool) {
        let f = current
        guard let i = all.firstIndex(where: { $0.matches(page: f.page, rect: f.rect) }) else { return }
        figures = all
        self.complete = complete
        index = i
        guard isViewLoaded else { return }
        pages.reloadData()
        pages.layoutIfNeeded()
        pages.scrollToItem(at: IndexPath(item: i, section: 0), at: .centeredHorizontally, animated: false)
        updateChrome()
    }

    // MARK: Chrome

    /// Where a fitted picture goes: between the header and the foot.
    private var fitInsets: UIEdgeInsets {
        UIEdgeInsets(top: header.frame.maxY + 8, left: view.safeAreaInsets.left + 8, bottom: view.bounds.height - footer.frame.minY + 8, right: view.safeAreaInsets.right + 8)
    }

    private func layoutChrome() {
        let s = view.safeAreaInsets, w = view.bounds.width
        let side: CGFloat = 60, textWidth = max(w - s.left - s.right - 2 * side, 80)
        let top = s.top + 6
        let ph = ceil(place.sizeThatFits(CGSize(width: textWidth, height: 200)).height)
        let ch = caption.isHidden ? 0 : ceil(caption.sizeThatFits(CGSize(width: textWidth, height: 400)).height)
        closeButton.frame = CGRect(x: s.left + 8, y: top, width: 44, height: 44)
        place.frame = CGRect(x: s.left + side, y: top + max(0, (44 - ph) / 2), width: textWidth, height: ph)
        caption.frame = CGRect(x: s.left + side, y: place.frame.maxY + 2, width: textWidth, height: ch)
        header.frame = CGRect(x: 0, y: 0, width: w, height: max(closeButton.frame.maxY, caption.frame.maxY) + 8)
        let fh: CGFloat = 56
        footer.frame = CGRect(x: 0, y: view.bounds.height - s.bottom - fh, width: w, height: fh + s.bottom)
        let bw: CGFloat = 72, buttons = [pageButton, copyButton, shareButton]
        let x0 = (w - bw * CGFloat(buttons.count)) / 2
        for (n, b) in buttons.enumerated() { b.frame = CGRect(x: x0 + bw * CGFloat(n), y: 6, width: bw, height: 44) }
        let nw = min(note.intrinsicContentSize.width + 32, w - 32)
        note.frame = CGRect(x: (w - nw) / 2, y: footer.frame.minY - 56, width: nw, height: 40)
    }

    /// "Image 3 of 17 · page 5" (just "Page 5" until the document's whole list is in).
    private func position(_ i: Int) -> String {
        let f = figures[i]
        return complete ? Strings.imagePosition(String(format: "%lld", locale: Strings.locale, i + 1), figures.count, f.page + 1) : Strings.page(f.page + 1)
    }

    /// The picture as VoiceOver names it: its place and its caption, else its alt text.
    private func spoken(_ i: Int) -> String {
        let f = figures[i]
        // "Figure" is the core's alt text for a picture with no words of its own: nothing to add.
        let words = (f.caption ?? (f.alt == "Figure" ? "" : f.alt)).trimmingCharacters(in: .whitespacesAndNewlines)
        return position(i) + (words.isEmpty ? "" : ", " + words)
    }

    private func updateChrome() {
        guard isViewLoaded, figures.indices.contains(index) else { return }
        place.text = position(index)
        caption.text = current.caption
        caption.isHidden = current.caption?.isEmpty ?? true
        for case let c as ZoomPage in pages.visibleCells {
            guard let ip = pages.indexPath(for: c) else { continue }
            c.accessibilityLabel = spoken(ip.item)
            c.accessibilityCustomActions = actions(ip.item)
        }
        view.setNeedsLayout()
    }

    /// Said above the foot (and to VoiceOver): for a moment; a failure (`failed`) after the warning
    /// circle in the danger colour, until it's tapped away (DESIGN.md: an error stays until it's
    /// dismissed, never on a timer).
    private func say(_ s: String, failed: Bool = false) {
        if failed {
            let danger = UIColor(resource: .danger).resolvedColor(with: UITraitCollection(userInterfaceStyle: .dark))
            let sign = NSTextAttachment(image: UIImage(systemName: "exclamationmark.circle")!.withTintColor(danger, renderingMode: .alwaysOriginal))
            let words = NSMutableAttributedString(attachment: sign)
            words.append(NSAttributedString(string: " " + s))
            note.attributedText = words
        } else {
            note.text = s
        }
        note.isUserInteractionEnabled = failed
        note.accessibilityCustomActions = failed ? [UIAccessibilityCustomAction(name: Strings.close) { [weak self] _ in self?.closeNote(); return true }] : nil
        view.setNeedsLayout()
        view.layoutIfNeeded()
        note.layer.removeAllAnimations()
        note.alpha = 1
        if !failed { UIView.animate(withDuration: 0.25, delay: 1.4, options: [.beginFromCurrentState]) { self.note.alpha = 0 } }
        UIAccessibility.post(notification: .announcement, argument: s)
    }

    @objc private func closeNote() {
        note.isUserInteractionEnabled = false
        UIView.animate(withDuration: 0.2) { self.note.alpha = 0 }
    }

    // MARK: Pictures

    func collectionView(_ cv: UICollectionView, numberOfItemsInSection section: Int) -> Int { figures.count }

    func collectionView(_ cv: UICollectionView, cellForItemAt ip: IndexPath) -> UICollectionViewCell {
        let c = cv.dequeueReusableCell(withReuseIdentifier: "p", for: ip) as! ZoomPage
        let f = figures[ip.item], k = key(f)
        if !c.waitsForDismiss {
            c.scroll.panGestureRecognizer.require(toFail: dismissPan)
            c.waitsForDismiss = true
        }
        c.rtl = rtl
        c.fitInsets = fitInsets
        c.show(aspect: f.rect.width / max(f.rect.height, 1), image: pictures.object(forKey: k as NSString), key: k)
        c.onStep = { [weak self] d in self?.step(d) ?? false }
        c.accessibilityLabel = spoken(ip.item)
        c.accessibilityCustomActions = actions(ip.item)
        if c.image == nil { render(f) }
        return c
    }

    /// A cell made ahead of time (prefetched, or its neighbour drawn by `preload`) wasn't among the
    /// visible cells when its picture landed: it takes it here, as it comes into view.
    func collectionView(_ cv: UICollectionView, willDisplay cell: UICollectionViewCell, forItemAt ip: IndexPath) {
        guard let c = cell as? ZoomPage, c.image == nil else { return }
        let f = figures[ip.item]
        if let image = pictures.object(forKey: key(f) as NSString) { c.set(image) } else { render(f) }
    }

    func scrollViewDidEndDecelerating(_ s: UIScrollView) { settle() }
    func scrollViewDidEndScrollingAnimation(_ s: UIScrollView) { settle() }

    /// The picture a swipe landed on: its place and caption, its neighbours drawn ahead.
    private func settle() {
        guard let ip = pages.indexPathForItem(at: CGPoint(x: pages.bounds.midX, y: pages.bounds.midY)), ip.item != index else { return }
        index = ip.item
        for case let c as ZoomPage in pages.visibleCells where pages.indexPath(for: c) != ip { c.fit() }
        updateChrome()
        preload()
        UIAccessibility.post(notification: .pageScrolled, argument: spoken(index))
    }

    private func key(_ f: FigureRef) -> String { "\(f.page):\(Int(f.rect.minX)):\(Int(f.rect.minY)):\(Int(f.rect.width))" }

    private func preload() {
        for i in [index - 1, index + 1] where figures.indices.contains(i) { render(figures[i]) }
    }

    /// The figure off the main thread: the image it is, at its own pixels (at most 4,096 a side),
    /// else its region drawn at twice its fitted size at the screen's pixels (sharp when zoomed).
    private func render(_ f: FigureRef) {
        let k = key(f)
        guard pictures.object(forKey: k as NSString) == nil, rendering[k] == nil else { return }
        let box = view.bounds.inset(by: fitInsets).size
        let fit = min(box.width / max(f.rect.width, 1), box.height / max(f.rect.height, 1))
        let scale = min(fit * 2 * traitCollection.displayScale, 4096 / max(f.rect.width, f.rect.height, 1))
        let doc = document, cancel = Cancel()
        rendering[k] = cancel
        queue.addOperation {
            let image = Self.own(doc, f, most: 4096, cancel: cancel) ?? Self.picture(doc, f, scale: scale, cancel: cancel)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.rendering[k] = nil
                    guard let image, !cancel.isCancelled else { return }
                    self.pictures.setObject(image, forKey: k as NSString)
                    for case let c as ZoomPage in self.pages.visibleCells where c.key == k { c.set(image) }
                }
            }
        }
    }

    /// The image the figure is, decoded at most `most` pixels a side; nil for a figure that's
    /// drawn, or one in CMYK (as a PDF stores some JPEGs, whose colours only the page gets right).
    nonisolated private static func own(_ doc: FfiDocument, _ f: FigureRef, most: CGFloat, cancel: Cancel) -> UIImage? {
        guard let file = f.image(doc, cancel: cancel) else { return nil }
        return decoded(file.data, most: most)
    }

    nonisolated private static func decoded(_ data: Data, most: CGFloat) -> UIImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        let options: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceThumbnailMaxPixelSize: most,
                                        kCGImageSourceCreateThumbnailWithTransform: true, kCGImageSourceShouldCacheImmediately: true]
        guard let cg = CGImageSourceCreateThumbnailAtIndex(source, 0, options as CFDictionary), cg.colorSpace?.model != .cmyk else { return nil }
        return UIImage(cgImage: cg)
    }

    /// The figure's region at `scale` pixels a point; a region of one colour as that colour.
    nonisolated private static func picture(_ doc: FfiDocument, _ f: FigureRef, scale: CGFloat, cancel: Cancel) -> UIImage? {
        let px = CGRect(x: f.rect.minX * scale, y: f.rect.minY * scale, width: f.rect.width * scale, height: f.rect.height * scale).integral
        guard let r = doc.render(page: f.page, scale: scale, rect: px, cancel: cancel) else { return nil }
        if let cg = r.image { return UIImage(cgImage: cg) }
        guard let solid = r.solid else { return nil }
        let size = CGSize(width: 64, height: max(1, (64 * px.height / max(px.width, 1)).rounded()))
        return UIGraphicsImageRenderer(size: size).image { c in
            c.cgContext.setFillColor(solid)
            c.fill(CGRect(origin: .zero, size: size))
        }
    }

    // MARK: Stepping

    private func actions(_ i: Int) -> [UIAccessibilityCustomAction] {
        var a: [UIAccessibilityCustomAction] = []
        if i + 1 < figures.count { a.append(UIAccessibilityCustomAction(name: Strings.imageNext) { [weak self] _ in self?.step(1) ?? false }) }
        if i > 0 { a.append(UIAccessibilityCustomAction(name: Strings.imagePrevious) { [weak self] _ in self?.step(-1) ?? false }) }
        return a
    }

    /// The next (1) or previous (-1) picture in reading order; false at either end.
    private func step(_ d: Int) -> Bool {
        let i = index + d
        guard figures.indices.contains(i) else { return false }
        pages.scrollToItem(at: IndexPath(item: i, section: 0), at: .centeredHorizontally, animated: false)
        pages.layoutIfNeeded()
        settle()
        UIAccessibility.post(notification: .layoutChanged, argument: pages.cellForItem(at: IndexPath(item: i, section: 0)))
        return true
    }

    // MARK: Actions

    override func accessibilityPerformEscape() -> Bool {
        close()
        return true
    }

    @objc private func close() {
        let f = current, done = onClose
        for c in rendering.values { c.cancel() }
        queue.cancelAllOperations()
        dismiss(animated: false) { done?(f) }
    }

    @objc private func showOnPage() {
        let f = current, go = onShowOnPage
        dismiss(animated: false) { go?(f) }
    }

    /// The picture on the clipboard, from memory: no file is written for it.
    @objc private func copyImage() {
        withFile(written: false) { [weak self] _, image in
            UIPasteboard.general.image = image
            self?.say(Strings.imageCopied)
        }
    }

    /// The picture as a file in the share sheet, its folder gone once the sheet is (anything that
    /// kept the file has its own copy).
    @objc private func share() {
        withFile(written: true) { [weak self] url, _ in
            guard let self, let url else { return }
            let a = UIActivityViewController(activityItems: [url], applicationActivities: nil)
            a.popoverPresentationController?.sourceItem = self.shareButton
            a.completionWithItemsHandler = { _, _, _, _ in try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) }
            self.present(a, animated: true)
        }
    }

    /// The picture, and (`written`) as a file named "<document> image <n>": the image the figure
    /// is, as stored (JPEG, JPEG 2000, or a PNG of one stored decoded), else a PNG of its region at
    /// 300 dpi (its longer side at most 8,192 pixels).
    private func withFile(written: Bool, _ then: @escaping @MainActor @Sendable (URL?, UIImage) -> Void) {
        let f = current, doc = document, cancel = Cancel()
        let file = Strings.imageFileName(name, (index + 1).formatted(.number.locale(Strings.locale)))
        copyButton.isEnabled = false
        shareButton.isEnabled = false
        DispatchQueue.global(qos: .userInitiated).async {
            let made = Self.file(doc, f, name: written ? file : nil, cancel: cancel)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.copyButton.isEnabled = true
                    self.shareButton.isEnabled = true
                    if let made {
                        if self.note.isUserInteractionEnabled { self.closeNote() }
                        then(made.url, made.image)
                    } else {
                        self.say(Strings.imageSaveFailed, failed: true)
                    }
                }
            }
        }
    }

    /// `name` nil: the picture only, no file written (its url nil).
    nonisolated private static func file(_ doc: FfiDocument, _ f: FigureRef, name: String?, cancel: Cancel) -> (url: URL?, image: UIImage)? {
        let made: (data: Data, ext: String, image: UIImage)
        if let own = f.image(doc, cancel: cancel), let image = decoded(own.data, most: 8192) ?? picture(doc, f, scale: min(300.0 / 72, 8192 / max(f.rect.width, f.rect.height, 1)), cancel: cancel) {
            made = (own.data, own.ext, image)
        } else {
            let scale = min(300.0 / 72, 8192 / max(f.rect.width, f.rect.height, 1))
            guard let image = picture(doc, f, scale: scale, cancel: cancel) else { return nil }
            guard name != nil else { return (nil, image) }
            guard let png = image.pngData() else { return nil }
            made = (png, "png", image)
        }
        guard let name else { return (nil, made.image) }
        let dir = URL.temporaryDirectory.appending(path: UUID().uuidString)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let url = dir.appending(path: name + "." + made.ext)
        guard (try? made.data.write(to: url)) != nil else { return nil }
        return (url, made.image)
    }

    // MARK: Swipe down

    func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
        guard g === dismissPan else { return true }
        let v = dismissPan.velocity(in: view)
        let zoomed = (pages.cellForItem(at: IndexPath(item: index, section: 0)) as? ZoomPage)?.zoomed ?? false
        return !zoomed && v.y > abs(v.x) && v.y > 0
    }

    @objc private func panned(_ g: UIPanGestureRecognizer) {
        let page = pages.cellForItem(at: IndexPath(item: index, section: 0))
        let ty = max(0, g.translation(in: view).y)
        switch g.state {
        case .changed:
            page?.transform = CGAffineTransform(translationX: 0, y: ty)
            let k = max(0, 1 - ty / 360)
            view.backgroundColor = Self.ground.withAlphaComponent(k)
            header.alpha = k
            footer.alpha = k
        case .ended, .cancelled, .failed:
            if g.state == .ended, ty > 110 || g.velocity(in: view).y > 900 { return close() }
            UIView.animate(withDuration: 0.2) {
                page?.transform = .identity
                self.view.backgroundColor = Self.ground
                self.header.alpha = 1
                self.footer.alpha = 1
            }
        default: break
        }
    }
}

/// The pictures side by side, the first on the right in a document that reads right to left.
private final class PagesLayout: UICollectionViewFlowLayout {
    override var flipsHorizontallyInOppositeLayoutDirection: Bool { true }
}

/// One picture: fitted, a pinch or double tap zooms it (to twice, then back), a drag pans it.
private final class ZoomPage: UICollectionViewCell, UIScrollViewDelegate {
    let scroll = UIScrollView()
    private let picture = UIImageView()
    private var aspect: CGFloat = 1
    private(set) var key: String?
    var image: UIImage? { picture.image }
    var waitsForDismiss = false
    var rtl = false
    var onStep: ((Int) -> Bool)?
    /// Where the fitted picture goes (clear of the viewer's header and foot).
    var fitInsets: UIEdgeInsets = .zero {
        didSet { if fitInsets != oldValue { setNeedsLayout() } }
    }
    var zoomed: Bool { scroll.zoomScale > scroll.minimumZoomScale + 0.01 }

    override init(frame: CGRect) {
        super.init(frame: frame)
        scroll.delegate = self
        scroll.minimumZoomScale = 1
        scroll.maximumZoomScale = 4
        scroll.showsVerticalScrollIndicator = false
        scroll.showsHorizontalScrollIndicator = false
        scroll.contentInsetAdjustmentBehavior = .never
        scroll.decelerationRate = .fast
        picture.contentMode = .scaleAspectFit
        scroll.addSubview(picture)
        contentView.addSubview(scroll)
        let double = UITapGestureRecognizer(target: self, action: #selector(doubleTapped(_:)))
        double.numberOfTapsRequired = 2
        scroll.addGestureRecognizer(double)
        isAccessibilityElement = true
        accessibilityTraits = .image
        accessibilityIdentifier = "image-page"
    }

    required init?(coder: NSCoder) { fatalError() }

    /// A picture of this shape, its pixels if they're in (its place reserved till then).
    func show(aspect: CGFloat, image: UIImage?, key: String) {
        self.aspect = max(aspect, 0.01)
        self.key = key
        transform = .identity
        picture.image = image
        picture.backgroundColor = image == nil ? UIColor(white: 0.16, alpha: 1) : .white
        fit()
    }

    func set(_ image: UIImage) {
        picture.image = image
        picture.backgroundColor = .white
    }

    /// Back to fitted.
    func fit() {
        scroll.zoomScale = 1
        setNeedsLayout()
        layoutIfNeeded()
    }

    override func layoutSubviews() {
        super.layoutSubviews()
        scroll.frame = contentView.bounds
        guard !zoomed else { return center() }
        let box = bounds.inset(by: fitInsets)
        let w = max(1, min(box.width, box.height * aspect)), h = w / aspect
        picture.frame = CGRect(x: 0, y: 0, width: w, height: h)
        scroll.contentSize = picture.frame.size
        center()
        scroll.contentOffset = CGPoint(x: -scroll.contentInset.left, y: -scroll.contentInset.top)
    }

    /// A picture smaller than the room in the middle of it (of the space between the bars while
    /// it fits there).
    private func center() {
        let box = bounds.inset(by: fitInsets), size = scroll.contentSize
        let left = size.width <= box.width ? box.minX + (box.width - size.width) / 2 : max((bounds.width - size.width) / 2, 0)
        let top = size.height <= box.height ? box.minY + (box.height - size.height) / 2 : max((bounds.height - size.height) / 2, 0)
        scroll.contentInset = UIEdgeInsets(top: top, left: left, bottom: 0, right: 0)
    }

    func viewForZooming(in scrollView: UIScrollView) -> UIView? { picture }

    func scrollViewDidZoom(_ scrollView: UIScrollView) { center() }

    @objc private func doubleTapped(_ g: UITapGestureRecognizer) {
        let animated = !UIAccessibility.isReduceMotionEnabled
        if zoomed { return scroll.setZoomScale(1, animated: animated) }
        let p = g.location(in: picture), size = CGSize(width: scroll.bounds.width / 2, height: scroll.bounds.height / 2)
        scroll.zoom(to: CGRect(x: p.x - size.width / 2, y: p.y - size.height / 2, width: size.width, height: size.height), animated: animated)
    }

    override func accessibilityScroll(_ direction: UIAccessibilityScrollDirection) -> Bool {
        switch direction {
        case .next: onStep?(1) ?? false
        case .previous: onStep?(-1) ?? false
        case .right: onStep?(rtl ? -1 : 1) ?? false
        case .left: onStep?(rtl ? 1 : -1) ?? false
        default: false
        }
    }
}
