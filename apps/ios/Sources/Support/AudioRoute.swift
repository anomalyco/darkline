import AVFoundation
import OSLog

/// What plays through `AudioRoute`: a document's media playback, told when it must stop or may go on.
@MainActor
protocol AudioRouteClient: AnyObject {
    /// It's playing (an interruption resumes only what was playing).
    var audioPlaying: Bool { get }
    /// Pause: another window's clip took the session, an interruption began, or the route the sound
    /// went to left (headphones out, as Apple asks).
    func audioPause()
    /// An interruption ended and the system says playback may go on.
    func audioResume()
    /// The media services restarted: its players and items are stale.
    func audioReset()
}

/// The process's one audio session, which every window shares: a page's video or sound owns it from
/// Play to Close, and at most one clip is audible across all windows (the owner's call: two open PDFs
/// never talk over each other), so a clip that takes it pauses the one that had it. Nothing here
/// runs until a person taps Play: the app opens, scrolls and shows pages without touching the
/// session. The scanner's note asks for the ambient category through `ambient()`, which leaves
/// playback's session alone while a clip is playing (the note mixes into it).
@MainActor
enum AudioRoute {
    enum Kind: Sendable { case video, audio }

    private static weak var owner: AudioRouteClient?
    /// An interruption began while the owner played: its end may resume it.
    private static var resumable = false
    private static var observing = false
    /// Activating the session can block for tens of milliseconds: it's done here, in order, off the
    /// main thread.
    private nonisolated static let queue = DispatchQueue(label: "audio-route", qos: .userInitiated)
    private nonisolated static let log = Logger(subsystem: Perf.subsystem, category: "audio")

    /// A clip holds the session.
    static var held: Bool { owner != nil }

    /// `client` plays: the clip another window was playing pauses, then the session becomes
    /// playback (movie playback's mode for a video, spoken audio's for a sound), active; `then`
    /// hears whether it is, on the main thread.
    static func take(_ client: AudioRouteClient, _ kind: Kind, then: @escaping @MainActor (Bool) -> Void) {
        observe()
        if let o = owner, o !== client { o.audioPause() }
        owner = client
        resumable = false
        queue.async {
            let s = AVAudioSession.sharedInstance()
            var ok = true
            do {
                try s.setCategory(.playback, mode: kind == .video ? .moviePlayback : .spokenAudio)
                try s.setActive(true)
            } catch {
                ok = false
                log.error("playback session not active: \(error.localizedDescription, privacy: .public)")
            }
            DispatchQueue.main.async { MainActor.assumeIsolated { then(ok) } }
        }
    }

    /// `client` closed its clip: the session is let go, others' audio told it may go on, and the
    /// category is the ambient one again (the Ring/Silent switch's).
    static func release(_ client: AudioRouteClient) {
        guard owner === client else { return }
        owner = nil
        resumable = false
        queue.async {
            let s = AVAudioSession.sharedInstance()
            try? s.setActive(false, options: .notifyOthersOnDeactivation)
            try? s.setCategory(.ambient)
        }
    }

    /// The scanner's note's category, ambient: muted by the Ring/Silent switch and mixed with other
    /// audio. Left as it is while a clip holds the session, which would otherwise lose its category
    /// under the player.
    static func ambient() {
        guard owner == nil else { return }
        let s = AVAudioSession.sharedInstance()
        if s.category != .ambient { try? s.setCategory(.ambient) }
    }

    private static func observe() {
        guard !observing else { return }
        observing = true
        let center = NotificationCenter.default
        center.addObserver(forName: AVAudioSession.interruptionNotification, object: nil, queue: .main) { n in
            let began = (n.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt) == AVAudioSession.InterruptionType.began.rawValue
            let options = AVAudioSession.InterruptionOptions(rawValue: n.userInfo?[AVAudioSessionInterruptionOptionKey] as? UInt ?? 0)
            let resume = options.contains(.shouldResume)
            MainActor.assumeIsolated {
                if began {
                    resumable = owner?.audioPlaying ?? false
                    owner?.audioPause()
                } else {
                    // Ended: what was playing goes on only when the system says so; else it stays
                    // paused, its play button there.
                    if resume, resumable { owner?.audioResume() }
                    resumable = false
                }
            }
        }
        center.addObserver(forName: AVAudioSession.routeChangeNotification, object: nil, queue: .main) { n in
            let lost = (n.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt) == AVAudioSession.RouteChangeReason.oldDeviceUnavailable.rawValue
            MainActor.assumeIsolated { if lost { owner?.audioPause() } }
        }
        center.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated {
                resumable = false
                owner?.audioReset()
            }
        }
    }
}
