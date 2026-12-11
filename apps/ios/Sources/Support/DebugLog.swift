import Foundation
import UIKit

/// The log Troubleshooting shares (Settings' Debug logs): written only while it's on, a line at a
/// time off the main thread, kept under 1 MB (the older half goes when it's over).
enum DebugLog {
    static let key = "debug-logs"
    nonisolated static let url = URL.applicationSupportDirectory.appending(path: "Logs/app.log")
    private nonisolated static let queue = DispatchQueue(label: "debug-log", qos: .utility)
    private nonisolated static let cap = 1 << 20

    nonisolated static var on: Bool { UserDefaults.standard.bool(forKey: key) }

    /// Something worth logging, when Debug logs is on.
    nonisolated static func write(_ line: String) {
        guard on else { return }
        let stamped = Date.now.formatted(.iso8601) + " " + line + "\n"
        queue.async { append(stamped) }
    }

    /// Debug logs turned on: the app, its version and the device first.
    @MainActor
    static func started() {
        write("\(About.name) \(About.version), iOS \(UIDevice.current.systemVersion), \(About.model)")
    }

    /// Anything logged to share.
    nonisolated static var hasContent: Bool {
        ((try? FileManager.default.attributesOfItem(atPath: url.path)[.size] as? Int) ?? 0) > 0
    }

    private nonisolated static func append(_ line: String) {
        let fm = FileManager.default
        try? fm.createDirectory(at: url.deletingLastPathComponent(), withIntermediateDirectories: true)
        if let size = try? fm.attributesOfItem(atPath: url.path)[.size] as? Int, size > cap, let data = try? Data(contentsOf: url) {
            // The newer half, from a line's start.
            let tail = data.suffix(cap / 2)
            let start = tail.firstIndex(of: 10).map { tail.index(after: $0) } ?? tail.startIndex
            try? Data(tail[start...]).write(to: url, options: .atomic)
        }
        if !fm.fileExists(atPath: url.path) { fm.createFile(atPath: url.path, contents: nil) }
        guard let h = try? FileHandle(forWritingTo: url) else { return }
        defer { try? h.close() }
        _ = try? h.seekToEnd()
        try? h.write(contentsOf: Data(line.utf8))
    }
}

/// What About shows: the app's name and version (and the commit it was built from), and the
/// open-source crates it's built with (scripts/ios-about.sh, bundled).
enum About {
    struct Crate: Hashable {
        let name: String
        let version: String
        let licence: String
    }

    static var name: String { Bundle.main.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String ?? "" }

    /// Who makes it, and their site (apps/desktop/src/brand.rs's MAKER and MAKER_URL).
    static let maker = "Anomaly"
    static let makerURL = URL(string: "https://anoma.ly")!

    /// "0.1.0 (284dc27aa)".
    static var version: String {
        let v = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""
        let commit = Bundle.main.url(forResource: "commit", withExtension: nil).flatMap { try? String(contentsOf: $0, encoding: .utf8) }?.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return commit.isEmpty ? v : "\(v) (\(commit))"
    }

    /// The device's model, as iPhone18,5.
    static var model: String {
        var u = utsname()
        uname(&u)
        return withUnsafeBytes(of: &u.machine) { String(decoding: $0.prefix { $0 != 0 }, as: UTF8.self) }
    }

    static func crates() -> [Crate] {
        guard let url = Bundle.main.url(forResource: "acknowledgements", withExtension: "tsv"), let text = try? String(contentsOf: url, encoding: .utf8) else { return [] }
        return text.split(separator: "\n").compactMap { line in
            let f = line.split(separator: "\t", omittingEmptySubsequences: false).map(String.init)
            return f.count == 3 ? Crate(name: f[0], version: f[1], licence: f[2]) : nil
        }
    }
}
