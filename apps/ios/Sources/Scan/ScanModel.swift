import AVFoundation
import ImageIO
import ReaderFFI
import SwiftUI
import UIKit
import Vision

/// A page's words, read by Vision (accurate, the languages it finds), each word's box from the
/// line's: normalised to the page as shown, y down. Off the main thread.
enum ScanText {
    nonisolated static func words(_ image: CVPixelBuffer) -> [ScanWord] {
        // Each page's Vision work let go of when it's done (it autoreleases what it made).
        autoreleasepool { read(image) }
    }

    nonisolated private static func read(_ image: CVPixelBuffer) -> [ScanWord] {
        let r = VNRecognizeTextRequest()
        r.recognitionLevel = .accurate
        r.usesLanguageCorrection = true
        r.automaticallyDetectsLanguage = true
        try? VNImageRequestHandler(cvPixelBuffer: image, orientation: .up).perform([r])
        var out: [ScanWord] = []
        for line in r.results ?? [] {
            guard let c = line.topCandidates(1).first else { continue }
            let s = c.string
            var i = s.startIndex
            // Words as the text has them, split at spaces (their punctuation with them).
            while i < s.endIndex {
                guard let start = s[i...].firstIndex(where: { !$0.isWhitespace }) else { break }
                let end = s[start...].firstIndex(where: \.isWhitespace) ?? s.endIndex
                if let box = try? c.boundingBox(for: start..<end) {
                    let f = { (p: CGPoint) in CGPoint(x: p.x, y: 1 - p.y) }
                    out.append(ScanWord(text: String(s[start..<end]), quad: Quad(points: [f(box.topLeft), f(box.topRight), f(box.bottomRight), f(box.bottomLeft)])))
                }
                i = end
            }
        }
        return out
    }
}

/// A photo for the corner editor.
enum ScanImages {
    /// The photo itself, upright, at most `maxSide` (the corner editor's).
    nonisolated static func photo(_ url: URL, maxSide: CGFloat) -> UIImage? {
        guard let src = CGImageSourceCreateWithURL(url as CFURL, nil),
              let img = CGImageSourceCreateThumbnailAtIndex(src, 0, [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true, kCGImageSourceThumbnailMaxPixelSize: maxSide] as CFDictionary)
        else { return nil }
        return UIImage(cgImage: img)
    }
}

/// The camera scanner: the core's detections to the outline, the pill (guidance, tips, the page
/// just added) and Auto (the ring fills as the core's detector sees the page held still, and the
/// page is taken when it says steady); captures
/// kept in the draft; the review's and the corner editor's state. Frames are looked at only while
/// the camera is in view, and the torch is off whenever it isn't.
@MainActor
@Observable
final class ScanModel: Identifiable {
    enum Access { case asking, allowed, denied, failed }

    /// What the pill over the preview says, and the button beside it, if any.
    struct Pill: Equatable {
        enum Action: Equatable { case none, light, undo(UUID) }
        var text: String
        var action: Action = .none
    }

    /// A pill's time when it goes on its own: its life, what was left when it last ran or stopped,
    /// and since when it's run (nil: held, a finger or VoiceOver on the pill).
    struct Countdown: Equatable {
        let life: TimeInterval
        var left: TimeInterval
        var since: CFTimeInterval?

        var held: Bool { since == nil }

        func remaining(_ now: CFTimeInterval) -> TimeInterval {
            since.map { max(left - (now - $0), 0) } ?? left
        }

        mutating func hold(_ on: Bool, _ now: CFTimeInterval) {
            if on, since != nil {
                left = remaining(now)
                since = nil
            } else if !on, since == nil {
                since = now
            }
        }
    }

    let id = UUID()
    let draft: ScanDraft
    private(set) var access = Access.asking
    /// The page found, as drawn (no fade: it follows the frames).
    private(set) var quad: Quad?
    /// Auto's ring (0 to 1): the detector's progress towards steady while a page is held still.
    private(set) var progress: Double = 0
    private(set) var pill = Pill(text: Strings.lineUpPage)
    /// The pill's time while it goes on its own (the page just added, a problem), drained along its foot.
    private(set) var countdown: Countdown?
    /// Auto-capture: off until it's chosen (Auto needs refining), then as it was left.
    var auto = UserDefaults.standard.object(forKey: "scanAuto") as? Bool ?? false {
        didSet {
            UserDefaults.standard.set(auto, forKey: "scanAuto")
            arm()
            evaluate()
        }
    }
    var torch = false {
        didSet {
            guard torch != oldValue else { return }
            source?.setTorch(torch)
            torchAt = torch ? CACurrentMediaTime() : nil
            evaluate()
        }
    }
    var reviewing = false {
        didSet { lookingChanged() }
    }
    /// The page whose corners are being moved.
    var cropping: ScanPage? {
        didSet { lookingChanged() }
    }
    /// The page whose margin is being brushed (unmerged owner review prototype).
    var brushing: ScanPage? {
        didSet { lookingChanged() }
    }
    /// Pages with a non-destructive "Thumb may cover text" retake hint (never auto-erased).
    private(set) var thumbHints: Set<UUID> = []
    /// The page the next capture takes again.
    var retaking: Int?
    private(set) var capturing = false
    /// Thumbnails of every page, and the review's larger pictures of the few last shown.
    private(set) var thumbs: [UUID: UIImage] = [:]
    private(set) var pictures: [UUID: UIImage] = [:]
    @ObservationIgnored private var pictureOrder: [UUID] = []
    /// A page's photo, for one not yet made (the review shows it under "Straightening…").
    private(set) var photos: [UUID: UIImage] = [:]
    /// Pages being made, and pages whose words are being read.
    private(set) var processing: Set<UUID> = []
    private(set) var recognising: Set<UUID> = []
    /// Saving: waiting for the last pages' words, then putting them in.
    private(set) var saving = false
    /// Saving failed: the pages are kept.
    var saveFailed = false
    /// A page or a change couldn't be written to the device (said in the pill and the review).
    private(set) var problem: String?
    @ObservationIgnored private var problemAt: CFTimeInterval = 0
    @ObservationIgnored private var problemTime: Countdown?
    /// A finger or VoiceOver on the pill.
    @ObservationIgnored private var held = false
    @ObservationIgnored private var afterWords: (() -> Void)?
    @ObservationIgnored private let reading = DispatchQueue(label: "scan-words", qos: .utility)
    @ObservationIgnored private(set) var source: ScanSource?
    @ObservationIgnored private var detection = Detection()
    @ObservationIgnored private var active = true
    @ObservationIgnored private var ticker: Timer?
    // The tips' timing (the spec's): when the page was last seen, each reason as it came, the tip
    // shown and since when, the reason that would replace it, the reason gone, the torch.
    @ObservationIgnored private var noPageSince: CFTimeInterval?
    @ObservationIgnored private var reasons: [(t: CFTimeInterval, tip: UInt32)] = []
    @ObservationIgnored private var shownTip: UInt32?
    @ObservationIgnored private var shownAt: CFTimeInterval = 0
    @ObservationIgnored private var nextTip: (tip: UInt32, since: CFTimeInterval)?
    @ObservationIgnored private var clearedSince: CFTimeInterval?
    @ObservationIgnored private var torchAt: CFTimeInterval?
    @ObservationIgnored private var added: (page: Int, id: UUID, time: Countdown)?
    @ObservationIgnored private let onClose: () -> Void
    @ObservationIgnored private let onSave: (ScanModel, @escaping @MainActor (Bool) -> Void) -> Void

    /// onSave puts the pages where they go (the window: a new document, or into one, open or
    /// opened); its answer says whether they went.
    init(draft: ScanDraft, onClose: @escaping () -> Void, onSave: @escaping (ScanModel, @escaping @MainActor (Bool) -> Void) -> Void) {
        self.draft = draft
        self.onClose = onClose
        self.onSave = onSave
        draft.onFailure = { [weak self] in self?.report(Strings.scanWriteFailed) }
        for p in draft.pages { process(p, recognise: p.words == 0) }
        // Resumed with pages: the review first.
        reviewing = !draft.pages.isEmpty
    }

    /// The camera, asked for once (the system's question); the frames start.
    func start() {
        Feedback.prepare()
        #if DEBUG
        if StillSource.enabled { return run(StillSource()) }
        #endif
        switch AVCaptureDevice.authorizationStatus(for: .video) {
        case .authorized: run(CameraSource())
        case .notDetermined:
            AVCaptureDevice.requestAccess(for: .video) { ok in
                DispatchQueue.main.async { MainActor.assumeIsolated { if ok { self.run(CameraSource()) } else { self.access = .denied } } }
            }
        default: access = .denied
        }
    }

    private func run(_ s: ScanSource) {
        source = s
        access = .allowed
        lookingChanged()
        s.start(frame: { [weak self] in self?.frame($0) }, failed: { [weak self] in self?.access = .failed })
    }

    /// The frames stop (the app in the background, the scanner closed); the draft stays.
    func pause() {
        active = false
        lookingChanged()
        source?.stop()
    }

    func resume() {
        active = true
        guard let source else { return }
        lookingChanged()
        source.start(frame: { [weak self] in self?.frame($0) }, failed: { [weak self] in self?.access = .failed })
    }

    func close() {
        pause()
        if draft.pages.isEmpty { draft.discard() } else { draft.close() }
        onClose()
    }

    /// The camera in view or not: frames looked at, the pill's clock running, the torch on only
    /// while it is.
    private func lookingChanged() {
        let looking = access == .allowed && active && !reviewing && cropping == nil
        source?.looking = looking
        if !looking {
            torch = false
            disarm()
            ticker?.invalidate()
            ticker = nil
        } else if ticker == nil {
            ticker = Timer.scheduledTimer(withTimeInterval: 0.25, repeats: true) { [weak self] _ in MainActor.assumeIsolated { self?.evaluate() } }
        }
    }

    // MARK: Frames

    private func frame(_ d: Detection) {
        detection = d
        // Set only when it changes: an empty frame after an empty frame redraws nothing.
        if quad != d.quad { quad = d.quad }
        let now = CACurrentMediaTime()
        if d.quad == nil {
            noPageSince = noPageSince ?? now
            reasons.append((now, d.tip))
            reasons.removeAll { now - $0.t > 3 }
        } else {
            noPageSince = nil
            reasons.removeAll()
        }
        arm()
        evaluate()
    }

    /// Auto with a page: the ring follows the detector's progress, and the page is taken when the
    /// detector says it's steady.
    private func arm() {
        let live = auto && detection.quad != nil && !capturing && !reviewing && cropping == nil
        let p = live ? Double(detection.progress) : 0
        if progress != p { progress = p }
        if live && detection.steady { capture(auto: true) }
    }

    private func disarm() {
        if progress != 0 { progress = 0 }
    }

    // MARK: The pill

    /// The pill as it should be now: the page just added, a problem, the page found, or (no page)
    /// the line-up line or a tip, by the spec's timing.
    private func evaluate() {
        let now = CACurrentMediaTime()
        var next: Pill
        var time: Countdown?
        if let a = added, a.time.remaining(now) > 0 {
            next = Pill(text: Strings.scanPageAdded(a.page), action: .undo(a.id))
            time = a.time
        } else if let problem, let t = problemTime, t.remaining(now) > 0 {
            next = Pill(text: problem)
            time = t
        } else if detection.quad != nil {
            shownTip = nil
            nextTip = nil
            clearedSince = nil
            next = Pill(text: auto ? Strings.holdSteady : Strings.pageFound)
        } else {
            next = tipPill(now)
        }
        if added.map({ $0.time.remaining(now) <= 0 }) == true { added = nil }
        if time != countdown { countdown = time }
        if next != pill {
            pill = next
            UIAccessibility.post(notification: .announcement, argument: next.text)
        }
    }

    /// A reason reported for at least 1.0 s of the last 1.2 s (frames come only when something
    /// changes, so each reason counts until the next).
    private func reason(_ now: CFTimeInterval) -> UInt32? {
        var held: [UInt32: CFTimeInterval] = [:]
        for (i, r) in reasons.enumerated() {
            let from = max(r.t, now - 1.2), to = i + 1 < reasons.count ? reasons[i + 1].t : now
            if to > from { held[r.tip, default: 0] += to - from }
        }
        guard let best = held.max(by: { $0.value < $1.value }), best.value >= 1.0 else { return nil }
        return best.key == UInt32(READER_TIP_NO_PAGE) || best.key == UInt32(READER_TIP_FOUND) ? nil : best.key
    }

    private func tipPill(_ now: CFTimeInterval) -> Pill {
        let since = noPageSince ?? now
        let r = now - since >= 2.0 ? reason(now) : nil
        if let shown = shownTip {
            if r == shown {
                nextTip = nil
                clearedSince = nil
            } else if let r {
                clearedSince = nil
                if nextTip?.tip != r { nextTip = (r, now) }
                if let n = nextTip, now - n.since >= 1.5, now - shownAt >= 3 {
                    shownTip = r
                    shownAt = now
                    nextTip = nil
                }
            } else {
                nextTip = nil
                clearedSince = clearedSince ?? now
                if now - shownAt >= 3, now - (clearedSince ?? now) >= 1 {
                    shownTip = nil
                    clearedSince = nil
                }
            }
        } else if let r {
            shownTip = r
            shownAt = now
        }
        guard let tip = shownTip else { return Pill(text: Strings.lineUpPage) }
        switch Int32(tip) {
        case READER_TIP_DARK:
            if !torch, source?.hasTorch == true { return Pill(text: Strings.tipDark, action: .light) }
            // Just switched on: the page may show yet.
            if let t = torchAt, now - t < 2 { return Pill(text: Strings.lineUpPage) }
            return Pill(text: Strings.tipDarkNoTorch)
        case READER_TIP_BLURRY: return Pill(text: Strings.tipMoving)
        case READER_TIP_LOW_CONTRAST: return Pill(text: Strings.tipContrast)
        case READER_TIP_PARTLY_OUT: return Pill(text: Strings.tipPartial)
        default: return Pill(text: Strings.lineUpPage)
        }
    }

    /// A finger or VoiceOver on the pill (`on`) or off it: its time, if it goes on its own, held till then.
    func hold(_ on: Bool) {
        guard on != held else { return }
        held = on
        let now = CACurrentMediaTime()
        added?.time.hold(on, now)
        problemTime?.hold(on, now)
        evaluate()
    }

    /// A time of `life` starting now, held if the pill is.
    private func timed(_ life: TimeInterval) -> Countdown {
        let now = CACurrentMediaTime()
        var c = Countdown(life: life, left: life, since: now)
        c.hold(held, now)
        return c
    }

    /// The pill's button: the torch on, or the page just added taken out.
    func act(_ a: Pill.Action) {
        switch a {
        case .light:
            torch = true
            shownTip = nil
        case let .undo(id):
            added = nil
            if let p = draft.pages.first(where: { $0.id == id }) { remove(p) }
            evaluate()
        case .none:
            break
        }
    }

    // MARK: Capture

    /// The shutter (always live) or Auto: a photo, cut where the page is on screen (no detecting it
    /// again); with none on screen, where the detector finds it in the photo, else most of it. Kept
    /// in the draft before its thumbnail shows. Auto's photos make no shutter click (where iOS
    /// allows it): the page-added note is their sound. With sounds off, neither does the shutter's.
    func capture(auto: Bool = false) {
        guard !capturing, let source else { return }
        capturing = true
        disarm()
        let shown = detection.quad
        // Not steady again till the detector says so (a page turned, the camera moved).
        source.taken()
        detection.steady = false
        detection.progress = 0
        source.capture(silent: auto || !Feedback.sounds) { [weak self] data in
            guard let self else { return }
            guard let data else { return self.failed() }
            if let shown { return self.keep(data, shown, auto: auto) }
            DispatchQueue.global(qos: .userInitiated).async {
                let q = ScanDetect.quad(jpeg: data) ?? .inset
                DispatchQueue.main.async { MainActor.assumeIsolated { self.keep(data, q, auto: auto) } }
            }
        }
    }

    private func keep(_ data: Data, _ q: Quad, auto: Bool) {
        let replacing = retaking
        draft.add(data, quad: q, exif: ScanDraft.exif(data), replacing: replacing, attachBurst: source?.burstAttacher) { [weak self] page in
            guard let self else { return }
            self.capturing = false
            guard let page else { return self.failed() }
            // Auto's page: the success haptic and the note. The shutter's: a light tap.
            if auto { Feedback.pageAdded() } else { Feedback.impact(.light) }
            self.process(page, recognise: true)
            if replacing != nil {
                self.retaking = nil
                self.reviewing = true
            } else {
                self.added = (self.draft.pages.count, page.id, self.timed(4))
            }
            self.arm()
            self.evaluate()
        }
    }

    private func failed() {
        capturing = false
        report(Strings.pageNotKept)
    }

    /// Something wasn't kept: said, with the warning haptic, for four seconds (longer while the
    /// pill's held).
    private func report(_ text: String) {
        Feedback.notify(.warning)
        problem = text
        let at = CACurrentMediaTime()
        problemAt = at
        problemTime = timed(4)
        evaluate()
        expire(at, after: 4)
    }

    /// The problem said `at` taken back once its time's up.
    private func expire(_ at: CFTimeInterval, after delay: TimeInterval) {
        DispatchQueue.main.asyncAfter(deadline: .now() + delay) {
            guard self.problemAt == at, let t = self.problemTime else { return }
            let left = t.remaining(CACurrentMediaTime())
            if left > 0 { return self.expire(at, after: t.held ? 0.25 : left) }
            self.problem = nil
            self.problemTime = nil
            self.evaluate()
        }
    }

    // MARK: Saving

    /// The pages into their document (one step to undo), or a new PDF in Scans: once the words of
    /// the pages still being read are in.
    /// A new PDF's name, as Save as PDF's sheet left it (nil: when it was made).
    @ObservationIgnored private(set) var fileName: String?

    /// Save as PDF by `name` (in Scans).
    func save(as name: String) {
        fileName = name
        save()
    }

    func save() {
        guard !saving, !draft.pages.isEmpty else { return }
        saving = true
        saveFailed = false
        whenRead { [weak self] in
            guard let self else { return }
            self.onSave(self) { ok in
                self.saving = false
                // Let go of by the window once the pages are kept for certain (reader.h).
                if !ok {
                    self.saveFailed = true
                    Feedback.notify(.warning)
                }
            }
        }
    }

    private func whenRead(_ then: @escaping () -> Void) {
        if recognising.isEmpty { then() } else { afterWords = then }
    }

    // MARK: Pages

    /// A page changed in the review or the editor: made again; its words read again only if its
    /// corners moved (a turn or another mode keeps them: the core turns them with the page).
    func fillMargin(_ page: ScanPage, mask: [UInt8], width: Int, height: Int, done: @escaping @MainActor (Float?) -> Void) {
        draft.fillMargin(page.id, mask: mask, width: width, height: height) { [weak self] guarded, thumb, pic in
            guard let self else { return }
            if let thumb { self.thumbs[page.id] = thumb }
            if let pic { self.keepPicture(page.id, pic) }
            done(guarded)
        }
    }

    func clearMargin(_ page: ScanPage, done: @escaping @MainActor () -> Void = {}) {
        draft.clearMargin(page.id) { [weak self] thumb, pic in
            guard let self else { return }
            if let thumb { self.thumbs[page.id] = thumb }
            if let pic { self.keepPicture(page.id, pic) }
            done()
        }
    }

    func update(_ page: ScanPage) {
        let corners = draft.pages.first { $0.id == page.id }.map { $0.corners != page.corners } ?? true
        draft.update(page)
        process(page, recognise: corners)
    }

    func move(_ page: ScanPage, by: Int) {
        guard let i = draft.pages.firstIndex(where: { $0.id == page.id }), draft.pages.indices.contains(i + by) else { return }
        draft.move(from: i, to: i + by)
        firstPageChanged()
    }

    func remove(_ page: ScanPage) {
        draft.remove(page.id)
        thumbs[page.id] = nil
        pictures[page.id] = nil
        photos[page.id] = nil
        pictureOrder.removeAll { $0 == page.id }
        processing.remove(page.id)
        finishedReading(page.id)
        firstPageChanged()
        if draft.pages.isEmpty { reviewing = false }
    }

    func retake(_ page: ScanPage) {
        retaking = draft.pages.firstIndex { $0.id == page.id }
        reviewing = false
    }

    /// The review's picture of `page` wanted (it's shown): kept for the last three shown, made again
    /// from the core's page (already processed) when it's needed again.
    func want(_ page: ScanPage) {
        if pictures[page.id] != nil { return }
        if !processing.contains(page.id), page.size > 0 {
            processing.insert(page.id)
            draft.picture(page.id) { [weak self] image in
                self?.processing.remove(page.id)
                if let image { self?.keepPicture(page.id, image) }
            }
        }
    }

    private func keepPicture(_ id: UUID, _ image: UIImage) {
        pictures[id] = image
        pictureOrder.removeAll { $0 == id }
        pictureOrder.append(id)
        while pictureOrder.count > 3 { pictures[pictureOrder.removeFirst()] = nil }
    }

    /// The page as it'll go in (the core's processing, off the main thread): its sizes, thumbnail
    /// and larger picture; then (recognise) its words read by Vision, behind, and kept with it.
    private func process(_ page: ScanPage, recognise: Bool) {
        processing.insert(page.id)
        if recognise { recognising.insert(page.id) }
        if pictures[page.id] == nil, photos[page.id] == nil { showPhoto(page.id) }
        draft.process(page.id, text: recognise) { [weak self] p, thumb, picture, text in
            guard let self else { return }
            self.processing.remove(p.id)
            self.photos[p.id] = nil
            self.thumbs[p.id] = thumb
            if let picture { self.keepPicture(p.id, picture) }
            self.draft.thumbOverText(p.id) { [weak self] hit in
                guard let self else { return }
                if hit { self.thumbHints.insert(p.id) } else { self.thumbHints.remove(p.id) }
            }
            if self.draft.pages.first?.id == p.id { self.firstPageChanged() }
            guard recognise else { return }
            guard let text else { return self.finishedReading(p.id) }
            let image = Unsendable(text)
            self.reading.async {
                let words = ScanText.words(image.value)
                DispatchQueue.main.async {
                    MainActor.assumeIsolated {
                        self.draft.setWords(p.id, words)
                        self.finishedReading(p.id)
                    }
                }
            }
        }
    }

    /// A page not yet made shows its photo, small, while it is.
    private func showPhoto(_ id: UUID) {
        draft.photo(id) { [weak self] url in
            guard let url else { return }
            Task {
                let image = await Task.detached(priority: .userInitiated) { ScanImages.photo(url, maxSide: 1000) }.value
                guard let self, self.processing.contains(id), self.pictures[id] == nil else { return }
                self.photos[id] = image
            }
        }
    }

    /// Home's thumbnail of the draft: its first page's, kept as a small file beside the pages.
    private func firstPageChanged() {
        guard let first = draft.pages.first, let thumb = thumbs[first.id] else { return }
        draft.keepThumbnail(thumb)
    }

    private func finishedReading(_ id: UUID) {
        recognising.remove(id)
        if recognising.isEmpty, let then = afterWords {
            afterWords = nil
            then()
        }
    }

    /// The line at the top of the camera: where the pages go.
    var destination: String {
        if let name = draft.target.name, let after = draft.target.after { Strings.scanAfterPage(after + 1, name) } else { Strings.scanNewPdf }
    }
}