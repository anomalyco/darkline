import AVFoundation
import OSLog
import UIKit

/// The app's one sound and its haptics (Settings ▸ Sounds and haptics). The sound is a soft
/// felt-marimba note when Auto-capture adds a page. It plays only with the app active, at most once
/// a second, in the ambient session, so the Ring/Silent switch mutes it and it mixes with whatever
/// else is playing. Haptics are the system's own feedback, so its System Haptics setting applies to
/// them too. Nothing loads until the scanner opens with sounds on. Each event is logged (category
/// "feedback"); debug builds launched with -FeedbackLog also write them to Documents/feedback.log,
/// for the device checks.
@MainActor
enum Feedback {
    /// Settings' keys in `UserDefaults.standard` (the desktop and Android use the same keys). A key
    /// that isn't set is on, but Play sounds: off until switched on in Settings (the owner's call:
    /// the apps make no sound unless asked).
    static let soundsKey = "sounds"
    static let pageAddedSoundKey = "sound-page-added"
    static let hapticsKey = "haptics"

    /// Any sound at all. Off, the camera's shutter click is silenced too, where iOS allows it.
    static var sounds: Bool { UserDefaults.standard.bool(forKey: soundsKey) }
    private static var pageAddedSound: Bool { sounds && on(pageAddedSoundKey) }
    private static var haptics: Bool { on(hapticsKey) }

    private static let log = Logger(subsystem: Perf.subsystem, category: "feedback")
    private static var player: AVAudioPlayer?
    private static var last: CFTimeInterval = -.infinity

    /// A switch: on until set (`bool(forKey:)` also reads a launch argument's "NO").
    private static func on(_ key: String) -> Bool {
        UserDefaults.standard.object(forKey: key) == nil || UserDefaults.standard.bool(forKey: key)
    }

    /// An impact haptic, unless Haptics is off.
    static func impact(_ style: UIImpactFeedbackGenerator.FeedbackStyle) {
        guard haptics else { return note("haptic impact skipped: Haptics off") }
        UIImpactFeedbackGenerator(style: style).impactOccurred()
        note("haptic impact \(style.rawValue)")
    }

    /// A notification haptic (success, warning), unless Haptics is off.
    static func notify(_ type: UINotificationFeedbackGenerator.FeedbackType) {
        guard haptics else { return note("haptic notification skipped: Haptics off") }
        UINotificationFeedbackGenerator().notificationOccurred(type)
        note("haptic notification \(type == .success ? "success" : type == .warning ? "warning" : "error")")
    }

    /// The scanner opened: the note ready to play, if it may.
    static func prepare() {
        guard player == nil, pageAddedSound, let url = Bundle.main.url(forResource: "page-added", withExtension: "caf") else { return }
        // Ambient: muted by the Ring/Silent switch, and mixed with other audio rather than stopping it.
        // Focus (Do Not Disturb) doesn't silence an app's own sounds while it's in front, by Apple's
        // design; reading it (INFocusStatusCenter) takes a prompt and the Communication Notifications
        // entitlement, which is for calling and messaging apps. The switch is the control. While a
        // page's clip plays, its playback session stays (AudioRoute): the note mixes into it.
        AudioRoute.ambient()
        player = try? AVAudioPlayer(contentsOf: url)
        player?.prepareToPlay()
    }

    /// Auto-capture added a page: the success haptic, and the note.
    static func pageAdded() {
        note("page added by Auto-capture")
        notify(.success)
        guard pageAddedSound else { return note("sound skipped: switched off") }
        guard UIApplication.shared.applicationState == .active else { return note("sound skipped: app not active") }
        let now = CACurrentMediaTime()
        guard now - last >= 1 else { return note("sound skipped: under a second since the last") }
        prepare()
        guard let player else { return note("sound skipped: no player") }
        // Ambient every time, whatever else might have set (but a clip playing): the Ring/Silent
        // switch keeps the say.
        AudioRoute.ambient()
        let session = AVAudioSession.sharedInstance()
        last = now
        player.currentTime = 0
        note("sound page added: \(player.play() ? "played" : "didn't play") (\(session.category == .ambient ? "ambient" : session.category.rawValue))")
    }

    private static func note(_ event: String) {
        log.info("\(event, privacy: .public)")
        #if DEBUG
        if let file { file.write("\(Date().timeIntervalSince1970) \(event)\n".data(using: .utf8)!) }
        #endif
    }

    #if DEBUG
    /// With -FeedbackLog: Documents/feedback.log, appended to.
    private static let file: FileHandle? = {
        guard ProcessInfo.processInfo.arguments.contains("-FeedbackLog") else { return nil }
        let url = URL.documentsDirectory.appending(path: "feedback.log")
        if !FileManager.default.fileExists(atPath: url.path) { FileManager.default.createFile(atPath: url.path, contents: nil) }
        let h = try? FileHandle(forWritingTo: url)
        _ = try? h?.seekToEnd()
        h?.write("\(Date().timeIntervalSince1970) launch: \(ProcessInfo.processInfo.arguments.dropFirst().joined(separator: " "))\n".data(using: .utf8)!)
        return h
    }()
    #endif
}
