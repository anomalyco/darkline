import Foundation
import UIKit

/// A document's editing session, off the main thread: the core's (`DocumentEdit`), begun on
/// first use (the recovery check once the first page is in, or the first edit), every call on one
/// queue in order. Its journal is in the app's own folder (Application Support), under the
/// document's recent-documents entry (stable across launches and updates, where the app's own
/// folder's path isn't), so edits not saved survive a crash or the system closing the app.
final class Editing: @unchecked Sendable {
    private let queue = DispatchQueue(label: "edit", qos: .userInitiated)
    private let document: FfiDocument
    /// Where the file is (a rename moves it); read under `lock`.
    private var placed: URL
    private var url: URL { lock.withLock { placed } }
    private let key: String
    private var password: [UInt8]?
    private let lock = NSLock()
    private var opened: DocumentEdit?
    private var editor: DocumentEdit? {
        get { lock.withLock { opened } }
        set { lock.withLock { opened = newValue } }
    }
    private var failedToBegin = false

    static var journal: URL { URL.applicationSupportDirectory.appending(path: "Journal", directoryHint: .isDirectory) }

    /// A document's journal folder, named by its recent-documents entry (`key`), so the journals of
    /// documents no longer in the list can be found and let go of (`Library.pruneJournals`).
    static func journal(for key: String) -> URL { journal.appending(path: key, directoryHint: .isDirectory) }

    /// The journals' folder, made and kept out of iCloud and computer backups: a journal holds a
    /// document's edits, a protected document's too (the security audit's L-3). Once a launch.
    private static let excludedFromBackup: Void = {
        var folder = journal
        try? FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? folder.setResourceValues(values)
    }()

    init(document: FfiDocument, url: URL, key: String, password: [UInt8]?) {
        self.document = document
        placed = url
        self.key = key
        self.password = password
    }

    /// The session for a quick read off the edits' queue (the core's lock orders it with the queue's
    /// calls); nil until it's begun.
    var current: DocumentEdit? { editor }

    /// Runs `work` on the session (begun the first time), on the edits' queue; its result reaches
    /// `done` on the main thread.
    func run<T: Sendable>(_ work: @escaping @Sendable (DocumentEdit) throws -> T, done: @escaping @MainActor (Result<T, Error>) -> Void) {
        queue.async {
            let r = Result { try work(self.begin()) }
            DispatchQueue.main.async { MainActor.assumeIsolated { done(r) } }
        }
    }

    /// Saves if there's anything to, then ends the session (its journal stays if the save failed;
    /// `keeping`, the session stays open too, for a copy, until `end`); `done` on the main thread,
    /// with the failure if there was one.
    func finish(keeping: Bool = false, _ done: @escaping @MainActor (Error?, _ keptText: Bool) -> Void) {
        queue.async {
            var failure: Error?, kept = false
            if let e = self.editor, e.state.unsaved {
                do { kept = try self.save(e).keptText } catch { failure = error }
            }
            if failure == nil || !keeping { self.editor = nil }
            DispatchQueue.main.async { MainActor.assumeIsolated { done(failure, kept) } }
        }
    }

    /// Ends a session `finish` kept open.
    func end() {
        queue.async { self.editor = nil }
    }

    /// Writes the edits into the file where it is, coordinated with other readers and writers of
    /// it (Files, a file provider): beside it, then renamed over it.
    func save(_ e: DocumentEdit) throws -> DocumentEdit.State {
        var coordinated: NSError?
        var result: Result<DocumentEdit.State, Error> = .failure(CocoaError(.fileWriteUnknown))
        NSFileCoordinator().coordinate(writingItemAt: url, options: .forReplacing, error: &coordinated) { _ in
            result = Result { try e.save() }
        }
        if let coordinated { throw coordinated }
        return try result.get()
    }

    /// The file renamed `new` where it is (FileName.move, coordinated), between saves on the edits'
    /// queue, and the session told: its saves go there now. `done` on the main thread, with the
    /// failure if there was one (the file left as it was).
    func rename(to new: URL, done: @escaping @MainActor (Error?) -> Void) {
        queue.async {
            var failure: Error?
            do {
                let e = try self.begin()
                let old = self.url
                try FileName.move(old, to: new)
                do { try e.moved(to: new) } catch {
                    try? FileName.move(new, to: old)
                    throw error
                }
                self.lock.withLock { self.placed = new }
            } catch {
                failure = error
            }
            DispatchQueue.main.async { MainActor.assumeIsolated { done(failure) } }
        }
    }

    /// Reduced copies are made one at a time, off the edits' queue: a big scan's take seconds and
    /// memory, and edits go on meanwhile.
    private static let reducing = DispatchQueue(label: "reduce", qos: .userInitiated)

    /// The document as edited reduced at `level` into `url` (DocumentEdit.reduce), stoppable with
    /// `cancel`; `done` on the main thread.
    func reduce(level: UInt32, to url: URL, cancel: Cancel, done: @escaping @MainActor (Result<DocumentEdit.Reduced, Error>) -> Void) {
        queue.async {
            let begun = Result { try self.begin() }
            Self.reducing.async {
                let r = begun.flatMap { e in Result { try e.reduce(level: level, to: url, cancel: cancel) } }
                DispatchQueue.main.async { MainActor.assumeIsolated { done(r) } }
            }
        }
    }

    /// The document as edited reduced to fit `maxBytes` into `url` (DocumentEdit.reduce(maxBytes:)),
    /// stoppable with `cancel`; `done` on the main thread.
    func reduce(maxBytes: UInt64, to url: URL, cancel: Cancel, done: @escaping @MainActor (Result<DocumentEdit.Targeted, Error>) -> Void) {
        queue.async {
            let begun = Result { try self.begin() }
            Self.reducing.async {
                let r = begun.flatMap { e in Result { try e.reduce(maxBytes: maxBytes, to: url, cancel: cancel) } }
                DispatchQueue.main.async { MainActor.assumeIsolated { done(r) } }
            }
        }
    }

    /// How many digital signatures the document has, once the session is open (0: none, or no
    /// session yet); read on the edits' queue, `done` on the main thread.
    func signatures(done: @escaping @MainActor (Int) -> Void) {
        run({ $0.signatures }) { r in done((try? r.get()) ?? 0) }
    }

    /// The file where it is replaced by `copy` (a reduced copy, the edits in it), coordinated as a
    /// save is: put beside it, then renamed over it, so a failure leaves it as it was. The session's
    /// edits are dropped then (they're in the file), its journal too. `done` on the main thread,
    /// with the failure if there was one.
    func replace(with copy: URL, done: @escaping @MainActor (Error?) -> Void) {
        queue.async {
            var failure: Error?
            var coordinated: NSError?
            let url = self.url
            NSFileCoordinator().coordinate(writingItemAt: url, options: .forReplacing, error: &coordinated) { target in
                let beside = target.deletingLastPathComponent().appending(path: ".\(target.lastPathComponent).reduced-\(UUID().uuidString)")
                do {
                    try FileManager.default.copyItem(at: copy, to: beside)
                    guard Darwin.rename(beside.path, target.path) == 0 else { throw CocoaError(.fileWriteUnknown) }
                } catch {
                    try? FileManager.default.removeItem(at: beside)
                    failure = error
                }
            }
            if failure == nil, let coordinated { failure = coordinated }
            if failure == nil, let e = self.editor { _ = try? e.discard() }
            DispatchQueue.main.async { MainActor.assumeIsolated { done(failure) } }
        }
    }

    /// The file can't be written where it is (a read-only folder, another app's copy).
    var readOnly: Bool {
        !FileManager.default.isWritableFile(atPath: url.deletingLastPathComponent().path) || !FileManager.default.isWritableFile(atPath: url.path)
    }

    private func begin() throws -> DocumentEdit {
        if let editor { return editor }
        Self.excludedFromBackup
        let e = try DocumentEdit(document: document, password: password, journal: Self.journal(for: key), key: key)
        wipePassword()
        editor = e
        return e
    }

    /// The password's bytes zeroed where they are, then let go of. In place: zeroing a copy (`var p = password`)
    /// zeroes the copy, copy-on-write leaving the original (the security audit's M-3).
    private func wipePassword() {
        password?.withUnsafeMutableBytes { _ = memset_s($0.baseAddress, $0.count, 0, $0.count) }
        password = nil
    }

    deinit { wipePassword() }
}