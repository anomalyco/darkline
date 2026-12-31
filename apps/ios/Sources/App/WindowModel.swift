import Foundation
import ReaderFFI
import Observation
import SwiftUI
import UIKit

/// One window's opening of documents: the document open in it, the name of one taking more than a
/// moment, the password prompt for a protected one, and what went wrong.
@MainActor
@Observable
final class WindowModel {
    /// A document that didn't open: why, in a sentence, and what kind of why (it says what can be done).
    /// Shown in the document's place (CantOpenView) until another opens or it's left.
    struct Failure: Identifiable, Hashable {
        enum Kind {
            /// The file isn't where it was: pick it again.
            case moved
            /// It's there, but this app may no longer read it there: pick it again.
            case noAccess
            /// It's damaged, or not a PDF.
            case damaged
            case other
        }

        let id = UUID()
        let name: String
        let reason: String
        var kind: Kind = .other
        /// Its recent-documents entry, which can go if the file has.
        var entry: Library.Entry.ID?
        /// A built-in format turned off in Settings that this file needs: its code, its name, and
        /// the file to try again once it is turned on.
        var disabledFormatCode: String?
        var disabledFormatName: String?
        var sourceURL: URL?

        /// Picking the file again can fix it.
        var reopens: Bool { kind == .moved || kind == .noAccess }
    }

    let library: Library
    /// The iPad's tabs (the device's, whatever the window's width): the documents open in the
    /// window, each in a tab. The phone has none, its one document `session`.
    let tabs: WindowTabs?
    var session: ReaderSession? {
        didSet {
            guard oldValue !== session else { return }
            if let old = oldValue { left(old) }
            ScreenOn.update()
        }
    }
    /// The camera scanner, when it's open, and the scans left unfinished (Home's Resume).
    var scan: ScanModel?
    private(set) var drafts: [ScanDraftInfo] = []
    /// Drafts whose pages went into a document not saved yet: kept on disk till it is, not listed.
    @ObservationIgnored private var held: Set<URL> = []
    /// A scan couldn't start: its draft couldn't be made on the device.
    var scanFailed = false
    /// A scan's pages waiting for their document to open: the entry, what puts them in, and the
    /// answer if it doesn't open.
    @ObservationIgnored private var pendingInsert: (entry: UUID, insert: (ReaderSession) -> Void, failed: @MainActor (Bool) -> Void)?
    var prompt: PasswordPrompt?
    var failure: Failure? {
        // In the document's place: the one open goes (its unsaved edits kept in its journal), as a
        // file that opens replaces it.
        didSet { if failure != nil { session = nil } }
    }
    /// The name of a document taking more than a moment to open.
    private(set) var opening: String?
    /// The window's size and scale, for the first screen's renders (they start as the document
    /// opens, before its pages are on screen).
    @ObservationIgnored var viewSize: CGSize = .zero
    @ObservationIgnored var displayScale: CGFloat = 3
    /// A regular-width window shows the sidebar beside the pages.
    @ObservationIgnored var sidebarWidth: CGFloat = 0

    @ObservationIgnored private var opens = 0
    @ObservationIgnored private var pendingOpen: Int?
    /// A document was handed over by another app: the scene's own document doesn't replace it.
    @ObservationIgnored private(set) var openedExternal = false
    /// Documents to open one after another (launch's, on the iPad each in a tab).
    @ObservationIgnored private var queued: [URL] = []

    init(library: Library) {
        self.library = library
        tabs = UIDevice.current.userInterfaceIdiom == .pad ? WindowTabs() : nil
        ScreenOn.windows.add(self)
        tabs?.load = { [weak self] id, entry, camera in self?.open(entry: entry, tab: id, camera: camera) }
        tabs?.released = { [weak self] s in self?.left(s) }
    }

    /// Left: its first page drawn again, as it is now (edited).
    private func left(_ s: ReaderSession) {
        if let e = library.entry(s.entry) { library.shown(e.id, locked: e.locked == true, document: s.pagesDocument, scale: displayScale) }
    }

    func open(entry id: Library.Entry.ID, animated: Bool = true) {
        // The iPad's one tab a document lives in: brought forward wherever it is (or it comes as it
        // is from the window it was moved out of).
        if let tabs {
            if let h = WindowTabs.take(id) {
                if let s = h.session { wire(s) }
                return withTransaction(Transaction(animation: nil)) { tabs.adopt(h, entry: id) }
            }
            if let held = WindowTabs.holding(id) { return held.tabs.reveal(held.id) }
        }
        guard let e = library.entry(id) else { return }
        // Gone, it may still open from its journal (unsaved edits kept with the bytes they were
        // made on): tried where it last was.
        guard let url = library.url(of: e) ?? library.lastURL(of: e) else {
            failure = Failure(name: e.name, reason: Strings.moved, kind: .moved, entry: e.id)
            return
        }
        open(url: url, page: e.page, offset: e.offset, animated: animated)
    }

    /// Opens `url`. `animated`: the platform's push, for a tap in the list; a document handed over
    /// (at launch, by Files or "Open in") shows at once.
    func open(url: URL, page: Int? = nil, offset: Double? = nil, animated: Bool = true) {
        let a = Attempt(url: url, name: url.deletingPathExtension().lastPathComponent, page: page, offset: offset, animated: animated,
                        scoped: url.startAccessingSecurityScopedResource(), started: .now)
        attempt(a, password: nil)
    }

    /// Opens `urls` one after another, at once (the iPad: each in a tab of its own).
    func open(urls: [URL]) {
        guard let first = urls.first else { return }
        queued = Array(urls.dropFirst())
        open(url: first, page: 0, animated: false)
    }

    /// The iPad's tab `tab`'s document (its recent entry `id`), opened at its place.
    private func open(entry id: Library.Entry.ID, tab: UInt64, camera: Tabs.Camera) {
        // Gone, it may still open from its journal: tried where it last was (`open(entry:)`).
        guard let e = library.entry(id), let url = library.url(of: e) ?? library.lastURL(of: e) else {
            tabs?.failed(tab, Failure(name: library.entry(id)?.name ?? "", reason: Strings.moved, kind: .moved, entry: id))
            return
        }
        open(url: url, tab: tab, camera: camera)
    }

    /// The document picked again for the iPad's tab `tab` (its file had moved), opened in it.
    func open(url: URL, tab: UInt64, camera: Tabs.Camera? = nil) {
        let a = Attempt(url: url, name: url.deletingPathExtension().lastPathComponent, page: camera.map { Int($0.page) } ?? 0, offset: nil, animated: false,
                        scoped: url.startAccessingSecurityScopedResource(), started: .now, tab: tab, camera: camera)
        attempt(a, password: nil)
    }

    /// A document handed over (Files, "Open in", another app): it shows at once, the scanner closed
    /// (its pages kept for Resume) so it never opens behind the scanner's cover.
    func openExternal(url: URL) {
        openedExternal = true
        pendingInsert = nil
        scan?.close()
        open(url: url, animated: false)
    }

    /// Opens the file a document link names (`remote`), chosen in the picker, straight at the
    /// link's destination resolved in it (its named destination, or its page and top).
    func open(url: URL, remote: RemoteDestination) {
        let a = Attempt(url: url, name: url.deletingPathExtension().lastPathComponent, page: remote.destPage ?? 0, offset: remote.destTop.map(Double.init),
                        animated: false, scoped: url.startAccessingSecurityScopedResource(), started: .now, remote: remote)
        attempt(a, password: nil)
    }

    /// Tries the password typed in `p`; the prompt stays, saying so, until one opens the document.
    func submit(_ p: PasswordPrompt) {
        guard !p.trying else { return }
        guard !p.password.isEmpty else {
            p.problem = Strings.passwordEmpty
            return
        }
        p.trying = true
        attempt(p.attempt, password: p.password)
        // Not kept in the prompt once it's gone to the core (the security audit's M-3).
        p.password = ""
    }

    func cancel(_ p: PasswordPrompt) {
        if let tab = p.attempt.tab { tabs?.failed(tab, nil) }
        opens += 1
        pendingOpen = nil
        opening = nil
        p.password = ""
        if p.attempt.scoped { p.attempt.url.stopAccessingSecurityScopedResource() }
        prompt = nil
    }

    private func attempt(_ a: Attempt, password: String?) {
        opens += 1
        let token = opens
        pendingOpen = token
        if password == nil {
            Task { @MainActor in
                try? await Task.sleep(for: .milliseconds(150))
                if pendingOpen == token { opening = a.name }
            }
        }
        // Its entry by where its file is (never its name alone): its place, and its journal's key.
        let known = library.entryID(for: a.url, name: a.name).flatMap(library.entry)
        let last = a.page == nil ? known : nil
        let start = a.page ?? last?.page ?? 0, offset = a.page == nil ? last?.offset : a.offset
        // Before the window has said its size (a document opened at launch), the screen's.
        let screen = (UIApplication.shared.connectedScenes.first as? UIWindowScene)?.screen
        let size = viewSize == .zero ? screen?.bounds.size ?? .zero : viewSize
        let view = CGSize(width: size.width - sidebarWidth, height: size.height), scale = viewSize == .zero ? screen?.scale ?? displayScale : displayScale
        let key = known?.id.uuidString
        let appDark = PageThemePrefs.appDark(systemDark: UITraitCollection.current.userInterfaceStyle == .dark)
        DispatchQueue.global(qos: .userInitiated).async {
            let result = Result { () throws -> (PdfDocument, DocumentEdit?, TileStore, Int, Double?) in
                let (doc, editor) = try Self.document(a, password: password, start: start, key: key)
                // A document link's file opens at its destination, resolved in it (a name it
                // doesn't have, or a page past its end: its first page).
                var start = start, offset = offset
                // A tab's place: how far down its page as a share of its height.
                if let c = a.camera, doc.pageCount > 0 {
                    start = min(Int(c.page), doc.pageCount - 1)
                    offset = Double(c.offset) * Double(doc.pageSizes[start].height)
                }
                if let r = a.remote {
                    let land = doc.resolveRemoteDest(page: r.destPage ?? 0, top: r.destTop, destName: r.destName)
                    start = land?.page ?? 0
                    offset = land?.top.map(Double.init)
                }
                start = min(max(start, 0), doc.pageCount - 1)
                let store = TileStore(budget: min(Int(ProcessInfo.processInfo.physicalMemory / 48), 128 << 20), workers: 3, name: "tiles")
                Tiles.firstScreen(store, doc, sizes: doc.pageSizes, start: start, view: view, screenScale: scale, appDark: appDark)
                return (doc, editor, store, start, offset)
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated { self.finish(a, token, password.map { Array($0.utf8) }, result) }
            }
        }
    }

    private func finish(_ a: Attempt, _ token: Int, _ password: [UInt8]?, _ result: Result<(PdfDocument, DocumentEdit?, TileStore, Int, Double?), Error>) {
        if pendingOpen == token {
            pendingOpen = nil
            opening = nil
        }
        defer { if token == opens, !queued.isEmpty { open(url: queued.removeFirst(), page: 0, animated: false) } }
        // Superseded by a later open (a document handed over while this one opened): dropped, not shown
        // over it. A tab's own document isn't: it shows in its tab.
        guard token == opens || a.tab != nil else {
            if case let .success((_, _, store, _, _)) = result { store.shutdown() }
            if password == nil {
                if a.scoped { a.url.stopAccessingSecurityScopedResource() }
            } else if let p = prompt, p.attempt.id == a.id {
                p.trying = false
            }
            return
        }
        switch result {
        case let .success((doc, editor, store, start, offset)):
            clearPrompt(keeping: a)
            let id = library.remember(url: a.url, name: a.name, pages: doc.pageCount, page: start)
            // On the iPad a document already in a tab shows there: never two editing sessions on its journal.
            if a.tab == nil, a.replacing == nil, let held = WindowTabs.holding(id) {
                store.shutdown()
                if a.scoped { a.url.stopAccessingSecurityScopedResource() }
                return held.tabs.reveal(held.id)
            }
            library.shown(id, locked: password != nil, document: doc, scale: displayScale)
            let scoped = a.scoped, url = a.url
            let s = ReaderSession(document: doc, password: password, editor: editor, store: store, entry: id, url: url, name: a.name, page: start, offset: offset,
                                  zoom: a.camera.map { Double($0.zoom) }, opened: a.started,
                                  onPosition: library.positionRecorder(id),
                                  onClose: { if scoped { url.stopAccessingSecurityScopedResource() } })
            wire(s)
            // Save a Copy's copy, put somewhere and open now: the edits it holds go from the
            // document it replaces (only now: a copy not placed, or not opened, leaves them there).
            if let old = a.replacing, let placed = old.placedCopy, placed == a.url { old.discarding = true }
            var t = Transaction()
            t.disablesAnimations = !a.animated
            withTransaction(t) {
                failure = nil
                if let tabs {
                    if let tab = a.tab {
                        tabs.loaded(s, tab)
                    } else if let old = a.replacing {
                        tabs.replace(old, with: s)
                    } else {
                        tabs.open(s)
                    }
                } else {
                    session = s
                }
            }
            if let p = pendingInsert, p.entry == id {
                pendingInsert = nil
                p.insert(s)
            }
        case let .failure(error as FfiError) where error.wantsPassword:
            if let p = prompt, p.attempt.id == a.id {
                p.trying = false
                p.problem = Strings.passwordWrong
            } else {
                clearPrompt(keeping: a)
                prompt = PasswordPrompt(attempt: a)
            }
        case let .failure(error):
            if a.scoped { a.url.stopAccessingSecurityScopedResource() }
            clearPrompt(keeping: a)
            let entry = library.entryID(for: a.url, name: a.name)
            if let tab = a.tab {
                tabs?.failed(tab, Self.failure(error, a, entry: entry))
            } else {
                failure = Self.failure(error, a, entry: entry)
            }
            DebugLog.write("open failed: \(error)")
            if let p = pendingInsert {
                pendingInsert = nil
                p.failed(false)
            }
        }
    }

    /// The document `a` names, opened (off the main thread). Its file gone (moved, renamed or
    /// deleted), from its journal instead when that keeps unsaved edits and the bytes they were made
    /// on (journal `key`, its entry's): an editing session begun there, which saves only to a new file.
    nonisolated private static func document(_ a: Attempt, password: String?, start: Int, key: String?) throws -> (PdfDocument, DocumentEdit?) {
        do {
            return (try Documents.open(url: a.url, password: password, start: start), nil)
        } catch where (try? a.url.checkResourceIsReachable()) != true {
            guard let key, Editing.kept(Editing.journal(for: key)).base else { throw error }
            do {
                let e = try DocumentEdit(journal: Editing.journal(for: key), key: key, password: password.map { Array($0.utf8) })
                return (e.begun, e)
            } catch let f as DocumentEdit.Failure {
                // A sealed journal (an encrypted document's) asks for its password as the file would.
                throw FfiError(f.status)
            }
        }
    }

    /// What a session asks of its window: its file opened again in its place (reduced, or a copy put
    /// somewhere), a linked file, a rename kept, a scan.
    private func wire(_ s: ReaderSession) {
        let id = s.entry
        s.onReopen = { [weak self, weak s] url in
            let a = Attempt(url: url, name: url.deletingPathExtension().lastPathComponent, page: 0, offset: nil, animated: false,
                            scoped: url.startAccessingSecurityScopedResource(), started: .now, replacing: s)
            self?.attempt(a, password: nil)
        }
        s.onOpenRemote = { [weak self] url, remote in self?.open(url: url, remote: remote) }
        s.onRenamed = { [weak self, weak s] url, name in
            self?.library.renamed(id, url: url, name: name)
            if let s { self?.tabs?.renamed(s) }
        }
        s.onScan = { [weak self, weak s] in
            guard let s else { return }
            let after = s.scanAfter ?? s.currentPage
            s.scanAfter = nil
            self?.scan(ScanTarget(entry: s.entry, name: s.url.lastPathComponent, after: after))
        }
    }

    /// The password prompt goes, and its file's access with it, unless it was asking for `a` (which keeps it).
    private func clearPrompt(keeping a: Attempt) {
        if let p = prompt, p.attempt.id != a.id, p.attempt.scoped { p.attempt.url.stopAccessingSecurityScopedResource() }
        prompt = nil
    }
}

extension WindowModel {
    /// Opens the camera scanner for pages that go into `target`.
    func scan(_ target: ScanTarget) {
        guard let d = ScanDraft(target: target) else { return scanFailed = true }
        scan = scanner(d)
    }

    /// Back to a scan left unfinished, at its review.
    func resume(_ info: ScanDraftInfo) {
        guard let d = ScanDraft(resuming: info.dir) else { return scanFailed = true }
        drafts.removeAll { $0.id == info.id }
        scan = scanner(d)
    }

    func discard(_ info: ScanDraftInfo) {
        drafts.removeAll { $0.id == info.id }
        ScanDraft.discard(info.dir)
    }

    /// The unfinished scans, read off the main thread (Home's appearing, the scanner closing).
    func loadDrafts() {
        DispatchQueue.global(qos: .utility).async {
            let all = ScanDraft.all()
            DispatchQueue.main.async { MainActor.assumeIsolated { self.drafts = all.filter { !self.held.contains($0.dir) } } }
        }
    }

    private func scanner(_ d: ScanDraft) -> ScanModel {
        ScanModel(draft: d, onClose: { [weak self] in self?.scanClosed() }, onSave: { [weak self] m, done in self?.save(m, done) })
    }

    /// A scan's pages where they go: a new PDF in the Scans folder, opened at its first page; or
    /// into their document (opened first if it isn't the one open) after its page, one step to undo.
    private func save(_ m: ScanModel, _ done: @escaping @MainActor (Bool) -> Void) {
        let target = m.draft.target
        guard let entry = target.entry else {
            try? FileManager.default.createDirectory(at: Self.scansFolder, withIntermediateDirectories: true)
            let url = Self.scanURL(m.fileName ?? Self.newScanName())
            return m.draft.writePDF(to: url) { [weak self] ok in
                done(ok)
                guard ok, let self else { return }
                // Written whole: the draft can go (reader.h).
                m.draft.discard()
                self.scan = nil
                self.open(url: url, page: 0)
            }
        }
        let insert: (ReaderSession) -> Void = { [weak self] s in
            s.insertScan(m.draft, at: (target.after ?? s.document.pageCount - 1) + 1) { ok in
                done(ok)
                guard ok, let self else { return }
                // The draft stays till the document is saved (reader.h): then let go of.
                let dir = m.draft.dir
                m.draft.close()
                self.held.insert(dir)
                s.whenSaved { [weak self] in
                    self?.held.remove(dir)
                    ScanDraft.discard(dir)
                }
                self.scan = nil
            }
        }
        if let s = session ?? tabs?.sessions.values.first(where: { $0.entry == entry }), s.entry == entry { return insert(s) }
        pendingInsert = (entry, insert, done)
        open(entry: entry)
    }

    /// Try a sample: the app's two-page sample copied into Documents (once; it stays as left), opened.
    func openSample() {
        let url = URL.documentsDirectory.appending(path: "Sample.pdf")
        DispatchQueue.global(qos: .userInitiated).async {
            if !FileManager.default.fileExists(atPath: url.path), let source = Bundle.main.url(forResource: "Sample", withExtension: "pdf") {
                try? FileManager.default.copyItem(at: source, to: url)
            }
            DispatchQueue.main.async { MainActor.assumeIsolated { self.open(url: url, page: 0) } }
        }
    }

    nonisolated static var scansFolder: URL { URL.documentsDirectory.appending(path: "Scans", directoryHint: .isDirectory) }

    /// A scan made with no document open goes in Documents/Scans (Files: On My iPhone › the app ›
    /// Scans), by default named for when it was made.
    static func newScanName() -> String {
        let f = DateFormatter()
        f.locale = Locale(identifier: "en_US_POSIX")
        f.dateFormat = "yyyy-MM-dd HH.mm"
        return freeScanName(f.string(from: .now))
    }

    /// `name`, or the first of "name 2", "name 3"… that no scan has.
    static func freeScanName(_ name: String) -> String {
        var free = name, n = 2
        while scanExists(free) {
            free = "\(name) \(n)"
            n += 1
        }
        return free
    }

    static func scanExists(_ name: String) -> Bool { FileManager.default.fileExists(atPath: scanURL(name).path) }

    private static func scanURL(_ name: String) -> URL { scansFolder.appending(path: name + ".pdf") }

    /// Where a recent document's file is now; nil when it's gone (said as opening it says it).
    func locate(_ id: Library.Entry.ID) -> URL? {
        guard let e = library.entry(id) else { return nil }
        if let url = library.url(of: e) { return url }
        failure = Failure(name: e.name, reason: Strings.moved, kind: .moved, entry: id)
        return nil
    }

    /// Rename… on a recent document: its file renamed where it is (through its session when it's
    /// open in a window), its entry following. `done`: whether it was.
    func rename(_ id: Library.Entry.ID, at url: URL, to name: String, done: @escaping @MainActor (Bool) -> Void) {
        if let s = ReaderSession.open(id) { return s.rename(to: name, done: done) }
        let target = FileName.target(url, name)
        guard target != url else { return done(true) }
        let library = self.library
        DispatchQueue.global(qos: .userInitiated).async {
            let scoped = url.startAccessingSecurityScopedResource()
            let moved = (try? FileName.move(url, to: target)) != nil
            if scoped { url.stopAccessingSecurityScopedResource() }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    if moved {
                        library.renamed(id, url: target, name: name)
                        // A tab not loaded yet takes the new name too.
                        if let held = WindowTabs.holding(id) { held.tabs.renamed(held.id, entry: id, title: name) }
                    }
                    done(moved)
                }
            }
        }
    }

    private func scanClosed() {
        scan = nil
        loadDrafts()
    }

    /// What went wrong opening `a`, said so the alert can offer what fixes it.
    static func failure(_ error: Error, _ a: Attempt, entry: Library.Entry.ID?) -> Failure {
        guard let e = error as? FfiError else { return Failure(name: a.name, reason: error.localizedDescription, entry: entry) }
        switch e.status {
        case READER_STATUS_IO where (try? a.url.checkResourceIsReachable()) != true:
            return Failure(name: a.name, reason: Strings.moved, kind: .moved, entry: entry)
        case READER_STATUS_IO:
            return Failure(name: a.name, reason: Strings.noAccess, kind: .noAccess, entry: entry)
        case READER_STATUS_INVALID_PDF:
            return Failure(name: a.name, reason: Strings.damaged, kind: .damaged, entry: entry)
        case READER_STATUS_TRUNCATED:
            return Failure(name: a.name, reason: Strings.truncated, kind: .damaged, entry: entry)
        case READER_STATUS_DRM_PROTECTED:
            return Failure(name: a.name, reason: Strings.openDrmBody, kind: .other, entry: entry)
        case READER_STATUS_FORMAT_DISABLED:
            // The core's message names the format ("epub: EPUB support is turned off…"): use its
            // code and name, else the file's extension in the registry, else the generic words.
            let info = e.disabledFormat(for: a.url)
            let name = info?.name ?? ""
            return Failure(name: a.name,
                           reason: name.isEmpty ? Strings.openFormatDisabledGeneric : Strings.openFormatDisabled(name),
                           kind: .other,
                           entry: entry,
                           disabledFormatCode: info?.code ?? e.formatCode,
                           disabledFormatName: info?.name,
                           sourceURL: a.url)
        case READER_STATUS_INVALID_DOCUMENT:
            return Failure(name: a.name, reason: Strings.openDamagedDocument, kind: .damaged, entry: entry)
        default:
            return Failure(name: a.name, reason: e.localizedDescription, entry: entry)
        }
    }
}

/// Keep the screen on (Settings): the system's idle timer off while any window has a document open.
@MainActor
enum ScreenOn {
    static let key = "keep-screen-on"
    static let windows = NSHashTable<WindowModel>.weakObjects()

    static func update() {
        UIApplication.shared.isIdleTimerDisabled = UserDefaults.standard.bool(forKey: key) && windows.allObjects.contains { $0.session != nil || $0.tabs?.shown == true }
    }
}

/// A document being opened.
struct Attempt {
    let id = UUID()
    let url: URL
    let name: String
    let page: Int?
    /// The page point under the top bar on `page`.
    let offset: Double?
    let animated: Bool
    /// The app holds the file's security scope until the document is closed (or not opened).
    let scoped: Bool
    let started: ContinuousClock.Instant
    /// A document link's destination, resolved in the file once it's open.
    var remote: RemoteDestination? = nil
    /// The iPad's tab it opens in, at its place.
    var tab: UInt64? = nil
    var camera: Tabs.Camera? = nil
    /// The document it opens in place of (its file reopened: reduced, or a copy put somewhere).
    weak var replacing: ReaderSession? = nil
}

/// The password prompt's state: what's typed, whether a try is running, and what's wrong.
@MainActor
@Observable
final class PasswordPrompt: Identifiable {
    let attempt: Attempt
    var password = ""
    var trying = false
    var problem: String?
    /// The file's gone: it's the unsaved changes, kept sealed with its password, that open.
    let changesOnly: Bool

    init(attempt: Attempt) {
        self.attempt = attempt
        changesOnly = (try? attempt.url.checkResourceIsReachable()) != true
    }
}