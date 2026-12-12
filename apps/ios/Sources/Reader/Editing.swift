import Foundation
import UIKit

/// A document's editing session, off the main thread: the core's (`DocumentEdit`), begun on
/// first use (last time's edits restored once the first page is in, or the first edit), every call
/// on one queue in order. Its journal is in the app's own folder (Application Support), under the
/// document's recent-documents entry (stable across launches and updates, where the app's own
/// folder's path isn't), so edits not saved survive leaving, a crash or the system closing the app;
/// only Save writes the file.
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

    /// `begun`: the session already begun from the document's journal, its file gone
    /// (`DocumentEdit(journal:)`).
    init(document: FfiDocument, url: URL, key: String, password: [UInt8]?, begun: DocumentEdit? = nil) {
        self.document = document
        placed = url
        self.key = key
        self.password = password
        opened = begun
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

    /// Ends the session after the calls queued before it, never writing the file: its unsaved edits
    /// stay in its journal, back the next time the document opens (`discarding`, dropped first:
    /// Don't Save). `done` on the main thread.
    func end(discarding: Bool = false, _ done: @escaping @MainActor () -> Void) {
        queue.async {
            if discarding, let e = self.editor { _ = try? e.discard() }
            self.editor = nil
            DispatchQueue.main.async { MainActor.assumeIsolated { done() } }
        }
    }

    /// What a document's journal folder keeps, as the core reads it (`DocumentEdit.journals`, not
    /// which files are there: a save or discard where the folder can't be written empties a journal
    /// rather than deleting it): unsaved edits, and the document's bytes they were made on, from which
    /// they come back with its file gone.
    struct Kept {
        var edits = false
        var base = false
    }

    /// Reads the journals' files: off the main thread, but for a rare one.
    static func kept(_ folder: URL) -> Kept {
        struct Journal: Decodable {
            let edits: Int
            let base: Bool
        }
        let all = (try? JSONDecoder().decode([Journal].self, from: Data(DocumentEdit.journals(in: folder).utf8))) ?? []
        let edited = all.filter { $0.edits > 0 }
        return Kept(edits: !edited.isEmpty, base: edited.contains(where: \.base))
    }

    /// Writes the edits into the file where it is, coordinated with other readers and writers of
    /// it (Files, a file provider): beside it, then renamed over it. `over`: Replace, over a file
    /// that changed since the edits were made (`DocumentEdit.saveOver`).
    func save(_ e: DocumentEdit, over: Bool = false) throws -> DocumentEdit.State {
        var coordinated: NSError?
        var result: Result<DocumentEdit.State, Error> = .failure(CocoaError(.fileWriteUnknown))
        NSFileCoordinator().coordinate(writingItemAt: url, options: .forReplacing, error: &coordinated) { _ in
            result = Result { over ? try e.saveOver() : try e.save() }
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
    /// `cancel`; `done` on the main thread, with the session's revision the copy has (read before
    /// it's made: an edit meanwhile makes it older, never newer, than the copy).
    func reduce(level: UInt32, to url: URL, cancel: Cancel, done: @escaping @MainActor (Result<(DocumentEdit.Reduced, UInt64), Error>) -> Void) {
        queue.async {
            let begun = Result { try self.begin() }
            Self.reducing.async {
                let r = begun.flatMap { e in Result { let revision = e.state.revision; return (try e.reduce(level: level, to: url, cancel: cancel), revision) } }
                DispatchQueue.main.async { MainActor.assumeIsolated { done(r) } }
            }
        }
    }

    /// The document as edited reduced to fit `maxBytes` into `url` (DocumentEdit.reduce(maxBytes:)),
    /// stoppable with `cancel`; `done` on the main thread, with the revision as `reduce(level:)`'s.
    func reduce(maxBytes: UInt64, to url: URL, cancel: Cancel, done: @escaping @MainActor (Result<(DocumentEdit.Targeted, UInt64), Error>) -> Void) {
        queue.async {
            let begun = Result { try self.begin() }
            Self.reducing.async {
                let r = begun.flatMap { e in Result { let revision = e.state.revision; return (try e.reduce(maxBytes: maxBytes, to: url, cancel: cancel), revision) } }
                DispatchQueue.main.async { MainActor.assumeIsolated { done(r) } }
            }
        }
    }

    /// How many digital signatures the document has, once the session is open (0: none, or no
    /// session yet); read on the edits' queue, `done` on the main thread.
    func signatures(done: @escaping @MainActor (Int) -> Void) {
        run({ $0.signatures }) { r in done((try? r.get()) ?? 0) }
    }

    /// Why `replace(with:)` didn't write: an edit since the copy was made (it doesn't have it), or
    /// the file isn't the one the copy was made from (another app changed it, or it's gone).
    enum ReplaceRefusal: Error { case edited, changed }

    /// The file where it is replaced by `copy` (a reduced copy, the edits in it, made at the
    /// session's `revision`), coordinated as a save is: put beside it, then renamed over it, so a
    /// failure leaves it as it was. The session's edits are dropped then (they're in the file), its
    /// journal too. `done` on the main thread, with the failure if there was one (`ReplaceRefusal`:
    /// nothing written).
    func replace(with copy: URL, revision: UInt64, done: @escaping @MainActor (Error?) -> Void) {
        queue.async {
            var failure: Error?
            var coordinated: NSError?
            let url = self.url
            NSFileCoordinator().coordinate(writingItemAt: url, options: .forReplacing, error: &coordinated) { target in
                // Checked inside the coordinated write, on the edits' queue (no edit runs till it's
                // done): the copy still has every edit, and the file is still the one it was made
                // from, else it would overwrite another app's change or drop an edit made since.
                if let e = self.editor, e.state.revision != revision || e.fit != .same {
                    failure = e.state.revision != revision ? ReplaceRefusal.edited : ReplaceRefusal.changed
                    return
                }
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