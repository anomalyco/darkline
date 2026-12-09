import AVFoundation
import UIKit
import UniformTypeIdentifiers

/// A document's media playing: one clip at a time (and one audible across the windows, AudioRoute),
/// in one AVPlayer that reads it from the core with no file (MediaResourceLoader). A video plays
/// over its rect on the page (MediaDriver) and pauses when its page leaves the screen; a sound plays
/// on in the audio bar while the pages are read. Nothing is made, and the audio session isn't
/// touched, until a person taps Play: a page with no media costs one cheap core call.
@MainActor
@Observable
final class MediaPlayback: AudioRouteClient {
    /// The clip playing (or paused) and its page.
    struct Clip: Equatable {
        let page: Int
        let item: PageMedia
        var isVideo: Bool { item.hasVideo }
        var title: String { MediaPlayback.title(item) }
    }

    /// Why a clip didn't play, under its rect till it's closed (or another plays).
    struct Problem: Equatable {
        let page: Int
        let index: Int
        let text: String
        let detail: String?
        /// Its bytes are in the file: Save media… writes them out, to open elsewhere.
        let canSave: Bool
    }

    /// A clip on the web: asked about before the browser opens it (the document never fetches it).
    struct Remote: Identifiable {
        let id = UUID()
        let url: URL
        let host: String
    }

    private(set) var clip: Clip?
    private(set) var playing = false {
        // A sound's badge says Pause while it plays: the page lays its badges out again.
        didSet { if playing != oldValue, clip?.isVideo == false { bump() } }
    }
    private(set) var ended = false {
        didSet { if ended != oldValue, clip?.isVideo == false { bump() } }
    }
    /// Global mute shared across every open document and newly started clip, persisted in UserDefaults.
    static let globalMuteChanged = Notification.Name("reader.media.globalMuteChanged")
    nonisolated static let mutedKey = "media-muted"
    private(set) static var globalMuted = UserDefaults.standard.bool(forKey: mutedKey)
    private(set) var muted = MediaPlayback.globalMuted
    private(set) var enabled = MediaPlayback.enabled
    /// Seconds in, and the clip's length (0 until it's known).
    private(set) var time: Double = 0
    private(set) var duration: Double = 0
    /// The clip is opening (its stream, then its first frame).
    private(set) var loading = false
    private(set) var problem: Problem?
    var remote: Remote?
    /// Save media…'s file, for the share sheet.
    var shared: ExportedFile?

    /// The sound playing in the audio bar (a video plays over its page).
    var audio: Clip? { clip.flatMap { $0.isVideo ? nil : $0 } }

    /// Enter full screen once the clip opens (VoiceOver's Full screen on a clip not yet playing).
    @ObservationIgnored var wantsFullScreen = false
    /// Moves on with each change of clip or problem (the page surface lays its media out again).
    @ObservationIgnored private(set) var version = 0
    /// The page surface hears of each change, and of each tick of the time.
    @ObservationIgnored var changed: (@MainActor () -> Void)?
    @ObservationIgnored var ticked: (@MainActor () -> Void)?
    /// The document clips come from (the one the pages render, as edited).
    @ObservationIgnored var document: (@MainActor () -> PdfDocument?)?

    @ObservationIgnored private(set) var player: AVPlayer?
    @ObservationIgnored private var loader: MediaResourceLoader?
    @ObservationIgnored private var opening: Cancel?
    @ObservationIgnored private var timeToken: Any?
    @ObservationIgnored private var observers: [NSObjectProtocol] = []
    @ObservationIgnored private var itemObservers: [NSObjectProtocol] = []
    @ObservationIgnored private var statusWatch: NSKeyValueObservation?
    /// Pages' media, read once a revision (only pages that have some are kept).
    @ObservationIgnored private var lists: [Int: (rev: Int, items: [PageMedia])] = [:]
    @ObservationIgnored private let entry: UUID
    /// When Play was tapped (a perf line for the clip's open and its first frame).
    @ObservationIgnored private var tappedAt: CFTimeInterval = 0

    /// Settings ▸ General ▸ Active content: Audio and video (on by default).
    nonisolated static let enabledKey = "media"
    nonisolated static var enabled: Bool {
        UserDefaults.standard.object(forKey: enabledKey) as? Bool ?? true
    }

    init(entry: UUID) {
        self.entry = entry
        let muteObs = NotificationCenter.default.addObserver(forName: Self.globalMuteChanged, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let m = Self.globalMuted
                if self.muted != m {
                    self.muted = m
                    self.player?.isMuted = m
                    self.ticked?()
                }
            }
        }
        let prefsObs = NotificationCenter.default.addObserver(forName: UserDefaults.didChangeNotification, object: nil, queue: .main) { [weak self] _ in
            Task { @MainActor [weak self] in
                guard let self else { return }
                let on = Self.enabled
                if self.enabled != on {
                    self.enabled = on
                }
                if !on {
                    self.stop()
                    self.dismissProblem()
                }
                self.bump()
            }
        }
        observers.append(contentsOf: [muteObs, prefsObs])
    }

    private var ffi: FfiDocument? { document?() as? FfiDocument }

    /// Page `page`'s media at revision `rev`. A page with none asks the core once a call and keeps
    /// nothing (the core's answer is cached and allocates nothing): the scroll path may ask.
    func items(_ page: Int, rev: Int) -> [PageMedia] {
        guard Self.enabled else { return [] }
        if let l = lists[page], l.rev == rev { return l.items }
        guard let doc = ffi, doc.mediaFlags(page: page) != 0 else { return [] }
        let items = doc.media(page: page)
        lists[page] = (rev, items)
        return items
    }

    nonisolated static func title(_ item: PageMedia) -> String {
        item.title.isEmpty ? (item.hasVideo ? Strings.mediaVideo : Strings.mediaAudio) : item.title
    }

    // MARK: Playing

    /// A clip's badge tapped: it plays (or pauses, if it's the one playing); a clip that can't play
    /// says why under it; one on the web asks first.
    func tap(_ item: PageMedia, page: Int) {
        guard Self.enabled else { return }
        if let c = clip, c.page == page, c.item.index == item.index { return toggle() }
        if problem != nil { problem = nil }
        if item.isExternal {
            if let r = Self.remote(item.uri) {
                remote = r
                return
            }
            return say(Problem(page: page, index: item.index, text: Strings.mediaExternalFile, detail: nil, canSave: false))
        }
        if Self.isFlash(item) {
            return say(Problem(page: page, index: item.index, text: Strings.mediaFlash, detail: nil, canSave: item.isEmbedded))
        }
        guard item.isPlayable else { return say(unsupported(item, page: page)) }
        start(item, page: page)
    }

    func toggle() {
        if playing { pause() } else { resume() }
    }

    func pause() {
        guard clip != nil else { return }
        player?.pause()
        if playing {
            playing = false
            ticked?()
        }
    }

    func resume() {
        guard let c = clip, let player, player.currentItem != nil else { return }
        if ended || (duration > 0 && time >= duration - 0.05) { player.seek(to: .zero) }
        ended = false
        playing = true
        ticked?()
        AudioRoute.take(self, c.isVideo ? .video : .audio) { [weak self] _ in
            guard let self, self.playing, self.clip == c else { return }
            self.player?.play()
        }
    }

    /// To `seconds` in: near enough while a finger drags (fast), exactly when it lets go.
    func seek(to seconds: Double, exact: Bool) {
        guard let player, clip != nil else { return }
        let t = CMTime(seconds: max(0, seconds), preferredTimescale: 600)
        player.seek(to: t, toleranceBefore: exact ? .zero : .positiveInfinity, toleranceAfter: exact ? .zero : .positiveInfinity)
        time = max(0, seconds)
        if ended, duration > 0, seconds < duration - 0.05 { ended = false }
        ticked?()
    }

    func setMuted(_ on: Bool) {
        Self.globalMuted = on
        UserDefaults.standard.set(on, forKey: Self.mutedKey)
        muted = on
        player?.isMuted = on
        ticked?()
        NotificationCenter.default.post(name: Self.globalMuteChanged, object: nil)
    }

    func toggleMute() {
        setMuted(!muted)
    }

    /// Close: the clip stops, its player item and stream go, the session is let go; its badge is
    /// back on the page.
    func stop() {
        opening?.cancel()
        opening = nil
        wantsFullScreen = false
        ended = false
        if let player {
            player.pause()
            player.replaceCurrentItem(with: nil)
        }
        statusWatch = nil
        for o in itemObservers { NotificationCenter.default.removeObserver(o) }
        itemObservers = []
        loader?.close()
        loader = nil
        let had = clip != nil
        clip = nil
        playing = false
        loading = false
        time = 0
        duration = 0
        AudioRoute.release(self)
        if had { bump() }
    }

    /// What couldn't play goes (its Close).
    func dismissProblem() {
        guard problem != nil else { return }
        problem = nil
        bump()
    }

    private func say(_ p: Problem) {
        problem = p
        bump()
        Feedback.notify(.warning)
    }

    private func bump() {
        version += 1
        changed?()
    }

    private func unsupported(_ item: PageMedia, page: Int) -> Problem {
        Problem(page: page, index: item.index, text: Strings.mediaUnsupported, detail: Strings.mediaUnsupportedDetail, canSave: item.isEmbedded)
    }

    private func start(_ item: PageMedia, page: Int) {
        stop()
        guard let doc = ffi else { return }
        clip = Clip(page: page, item: item)
        loading = true
        playing = true
        let cancel = Cancel()
        opening = cancel
        tappedAt = CACurrentMediaTime()
        bump()
        let index = item.index
        // Opening may decode a filtered clip: off the main thread.
        DispatchQueue.global(qos: .userInitiated).async {
            let stream = doc.openMediaStream(page: page, index: index, cancel: cancel)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard self.opening === cancel, !cancel.isCancelled else {
                        stream?.close()
                        return
                    }
                    self.opening = nil
                    guard let stream else { return self.failed() }
                    Perf.report("media-open-ms=\(String(format: "%.1f", (CACurrentMediaTime() - self.tappedAt) * 1000)) bytes=\(stream.byteLength) zero-copy=\(stream.zeroCopy)")
                    self.attach(stream, item: item, page: page)
                }
            }
        }
    }

    private func attach(_ stream: MediaStream, item: PageMedia, page: Int) {
        let loader = MediaResourceLoader(stream: stream, mime: item.mime, ext: item.ext)
        let asset = loader.asset(token: UUID().uuidString, page: page, index: item.index, ext: stream.ext.isEmpty ? item.ext : stream.ext)
        let playerItem = AVPlayerItem(asset: asset)
        let player = self.player ?? makePlayer()
        self.loader = loader
        player.isMuted = muted
        player.replaceCurrentItem(with: playerItem)
        watch(playerItem)
        let c = clip
        AudioRoute.take(self, item.hasVideo ? .video : .audio) { [weak self] _ in
            guard let self, self.clip == c, self.playing else { return }
            self.player?.play()
        }
        bump()
    }

    private func makePlayer() -> AVPlayer {
        let p = AVPlayer()
        // The bytes are local: start as soon as a frame is decoded, not once a network buffer fills.
        p.automaticallyWaitsToMinimizeStalling = false
        p.allowsExternalPlayback = false
        timeToken = p.addPeriodicTimeObserver(forInterval: CMTime(value: 1, timescale: 4), queue: .main) { [weak self] t in
            let s = t.seconds
            MainActor.assumeIsolated { self?.tick(s) }
        }
        observers.append(NotificationCenter.default.addObserver(forName: AVPlayer.rateDidChangeNotification, object: p, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.rateChanged() }
        })
        player = p
        return p
    }

    private func watch(_ item: AVPlayerItem) {
        for o in itemObservers { NotificationCenter.default.removeObserver(o) }
        itemObservers = [
            NotificationCenter.default.addObserver(forName: AVPlayerItem.didPlayToEndTimeNotification, object: item, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.didEnd() }
            },
            NotificationCenter.default.addObserver(forName: AVPlayerItem.failedToPlayToEndTimeNotification, object: item, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.failed() }
            },
        ]
        statusWatch = item.observe(\.status) { [weak self] _, _ in
            DispatchQueue.main.async { MainActor.assumeIsolated { self?.statusChanged() } }
        }
    }

    private func statusChanged() {
        guard let item = player?.currentItem else { return }
        switch item.status {
        case .readyToPlay:
            let d = item.duration.seconds
            duration = d.isFinite ? d : 0
            if loading {
                Perf.report("media-ready-ms=\(String(format: "%.1f", (CACurrentMediaTime() - tappedAt) * 1000))")
                loading = false
                bump()
                if wantsFullScreen { changed?() }
            }
        case .failed: failed()
        default: break
        }
    }

    private func tick(_ seconds: Double) {
        guard clip != nil, seconds.isFinite else { return }
        time = seconds
        if duration == 0, let d = player?.currentItem?.duration.seconds, d.isFinite { duration = d }
        ticked?()
    }

    private func rateChanged() {
        guard let player, clip != nil else { return }
        // Playing as asked, or waiting for data with a rate set; paused by the system otherwise
        // (an interruption, the end).
        let now = player.rate != 0 || player.timeControlStatus == .waitingToPlayAtSpecifiedRate
        guard now != playing, !loading else { return }
        playing = now
        ticked?()
    }

    private func didEnd() {
        playing = false
        ended = true
        if duration > 0 { time = duration }
        ticked?()
    }

    /// The clip didn't open or play: it stops, and says so under its rect.
    private func failed() {
        guard let c = clip else { return }
        stop()
        say(unsupported(c.item, page: c.page))
    }

    // MARK: AudioRouteClient

    var audioPlaying: Bool { playing }
    func audioPause() { pause() }
    func audioResume() { resume() }

    /// The media services restarted: the player and its item are stale, so they go; Play makes new ones.
    func audioReset() {
        stop()
        dropPlayer()
    }

    private func dropPlayer() {
        if let timeToken, let player { player.removeTimeObserver(timeToken) }
        timeToken = nil
        for o in observers { NotificationCenter.default.removeObserver(o) }
        observers = []
        player = nil
        bump()
    }

    // MARK: The document's life

    /// The app went to the background (it has no background audio): what plays pauses.
    func backgrounded() { pause() }

    /// Match an existing playing clip against the updated items on `page`.
    private func matching(_ old: PageMedia, in items: [PageMedia]) -> PageMedia? {
        let playable = items.filter { $0.isPlayable && $0.kind == old.kind && $0.size == old.size && $0.ext == old.ext && $0.title == old.title }
        return playable.first(where: { $0.index == old.index }) ?? playable.first
    }

    /// Same-page edit (form fill, annotation, script, timer): keep playing unless the edit removed
    /// or replaced the active clip on one of `dirtyPages`.
    func documentUpdated(dirtyPages: Set<Int>) {
        for p in dirtyPages { lists.removeValue(forKey: p) }
        if let c = clip, dirtyPages.contains(c.page) {
            let updated = ffi?.media(page: c.page) ?? []
            if let matched = matching(c.item, in: updated) {
                clip = Clip(page: c.page, item: matched)
            } else {
                stop()
            }
        }
        bump()
    }

    /// Pages moved, resized, or rotated: remap the active clip through `map` and keep playing if
    /// its page and clip survive; stop only if its page was deleted or the clip was removed.
    func pagesMoved(_ map: [Int?]) {
        lists = [:]
        if let c = clip {
            if let newPage = map.firstIndex(where: { $0 == c.page }),
               let matched = matching(c.item, in: ffi?.media(page: newPage) ?? []) {
                clip = Clip(page: newPage, item: matched)
            } else {
                stop()
            }
        }
        if problem != nil { dismissProblem() }
        bump()
    }

    /// Memory is short: the lists not shown go, and files written out unless one is being shared.
    func trim(keeping pages: Range<Int>) {
        lists = lists.filter { pages.contains($0.key) || $0.key == clip?.page }
        if shared == nil { MediaCache.remove(entry) }
    }

    /// The document closes: everything stops and goes, the files written out with it.
    func teardown() {
        stop()
        if player != nil { dropPlayer() }
        lists = [:]
        problem = nil
        remote = nil
        shared = nil
        changed = nil
        ticked = nil
        MediaCache.remove(entry)
    }

    // MARK: Elsewhere

    /// Save media…: the clip written out (in the app's caches, protected), then the share sheet.
    func save(page: Int, index: Int) {
        guard let doc = ffi, let item = lists[page]?.items.first(where: { $0.index == index }) else { return }
        let ext = item.ext.isEmpty ? (UTType(mimeType: item.mime)?.preferredFilenameExtension ?? "") : item.ext
        let name = MediaCache.fileName(item.title, fallback: Self.title(item), ext: ext)
        let entry = self.entry
        DispatchQueue.global(qos: .userInitiated).async {
            let url = MediaCache.write(doc, page: page, index: index, name: name, entry: entry)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    if let url { self.shared = ExportedFile(url: url) }
                }
            }
        }
    }

    /// The share sheet went: its file goes.
    func sharedDone() {
        if let f = shared { try? FileManager.default.removeItem(at: f.url) }
        shared = nil
    }

    /// The remote clip's address, in the browser (asked first; checked again as it opens).
    func openRemote() {
        guard let r = remote else { return }
        remote = nil
        if LinkPolicy.allowed(r.url.absoluteString) { UIApplication.shared.open(r.url) }
    }

    /// A web address the browser may open (http or https, by the links' rule), with its host as the
    /// browser shows it: an international name in its ASCII (punycode) form, so a look-alike can't
    /// pass for another site.
    static func remote(_ uri: String) -> Remote? {
        let lower = uri.lowercased()
        guard lower.hasPrefix("http://") || lower.hasPrefix("https://"), LinkPolicy.allowed(uri),
              let url = URL(string: uri), let host = url.host(percentEncoded: false), !host.isEmpty else { return nil }
        return Remote(url: url, host: host.lowercased())
    }

    /// Made for Flash (a SWF movie or Flash video), which nothing plays now.
    static func isFlash(_ item: PageMedia) -> Bool {
        let mime = item.mime.lowercased(), ext = item.ext.lowercased()
        return mime.contains("shockwave-flash") || mime == "video/x-flv" || ext == "swf" || ext == "flv"
    }
}

/// A clip's time as players show it: 0:12, 1:02:45.
enum MediaTime {
    static func string(_ seconds: Double) -> String {
        let t = Int(seconds.isFinite ? max(0, seconds) : 0)
        let h = t / 3600, m = t / 60 % 60, s = t % 60
        return h > 0 ? String(format: "%d:%02d:%02d", h, m, s) : String(format: "%d:%02d", m, s)
    }

    /// "0:12 / 1:45".
    static func pair(_ time: Double, _ duration: Double) -> String { string(time) + " / " + string(duration) }
}
