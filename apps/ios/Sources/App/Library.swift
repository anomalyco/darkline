import Foundation
import Observation
import UIKit

/// The documents opened before, most recent first, shared by every window. A recent document is a
/// security-scoped bookmark, so it opens again from wherever it lives (Files, iCloud Drive, another
/// app's folder) without asking. Making a bookmark asks the file system (and a file provider) and
/// saving encodes the list, so both happen on `io`, never on the main thread.
@MainActor
@Observable
final class Library {
    struct Entry: Codable, Identifiable, Hashable {
        var id = UUID()
        var name: String
        var bookmark: Data
        /// Where it opens again: the page the line under the top bar is on.
        var page: Int
        /// Where on `page` the reader was: the page point under the top bar (nil when it wasn't
        /// known: the page's top).
        var offset: Double?
        /// The page the reader named while it was open, the one filling the view: at a page's
        /// edge `page` is still the page before, so Home says this one and agrees with the
        /// reader (nil in an entry written before it was kept: `page`).
        var shown: Int?
        var pages: Int
        var opened: Date
        /// It asked for a password when it was last opened (Home shows a lock; no thumbnail is kept).
        var locked: Bool?
        /// Where its file was when it was last opened (`Library.place`): what tells it from another
        /// document of the same name (nil in an entry written before it was kept: its bookmark's).
        var path: String?
    }

    private(set) var entries: [Entry] = []
    /// Home's thumbnails: each document's first page, small, kept in Caches (the system may clear
    /// them; the next open draws them again).
    private(set) var thumbs: [Entry.ID: UIImage] = [:]
    @ObservationIgnored private var thumbsRead = false
    @ObservationIgnored private var launchDocuments: [URL] = []
    @ObservationIgnored private let io = DispatchQueue(label: "recents", qos: .utility)
    @ObservationIgnored private var saveQueued = false

    private static let key = "recents"
    private static let keep = 30

    init() {
        if let data = UserDefaults.standard.data(forKey: Self.key), let e = try? JSONDecoder().decode([Entry].self, from: data) { entries = e }
        launchDocuments = Self.launchArguments()
        #if DEBUG
        // The smoke test's sample opens in its pages every time (a killed run can leave it in reading
        // mode).
        if ProcessInfo.processInfo.arguments.contains("-ReaderSample"), let id = entries.first(where: { $0.name == "Sample" })?.id { ReaderSession.forgetReading(id) }
        #endif
    }

    func entry(_ id: Entry.ID) -> Entry? { entries.first { $0.id == id } }

    /// The entry of the document at `url` (named `name`), when it's been opened before: the one
    /// whose file was there, else one of that name whose bookmark finds it there now (its folder
    /// moved: the app's own after an update). Never by its name alone: another document of the same
    /// name and page count would open on this one's journal, place and tab.
    func entryID(for url: URL, name: String) -> Entry.ID? {
        let here = Self.place(url)
        if let e = entries.first(where: { e in (e.path ?? lastURL(of: e).map(Self.place)) == here }) { return e.id }
        return entries.first { $0.name == name && self.url(of: $0).map(Self.place) == here }?.id
    }

    /// A file's place as entries keep it: its path, links resolved (`/private/var` and `/var` alike).
    nonisolated static func place(_ url: URL) -> String { url.resolvingSymlinksInPath().standardizedFileURL.path }

    /// Where the entry's file is now, if it's still there.
    func url(of e: Entry) -> URL? {
        var stale = false
        return try? URL(resolvingBookmarkData: e.bookmark, bookmarkDataIsStale: &stale)
    }

    /// Where the entry's file last was (its bookmark's path), when the bookmark no longer finds it.
    func lastURL(of e: Entry) -> URL? {
        (URL.resourceValues(forKeys: [.pathKey], fromBookmarkData: e.bookmark)?.path).map { URL(fileURLWithPath: $0) }
    }

    /// What `remove` took out, to put back (Undo): each entry at its place, with its thumbnail.
    struct Removal: Identifiable {
        let id = UUID()
        fileprivate let entries: [(at: Int, entry: Entry)]
        fileprivate let thumbs: [Entry.ID: UIImage]
    }

    /// Entries out of the list (their files stay where they are); their thumbnails' files stay
    /// until `forget`, for Undo.
    @discardableResult func remove(_ ids: [Entry.ID]) -> Removal {
        let taken = entries.enumerated().filter { ids.contains($0.element.id) }.map { (at: $0.offset, entry: $0.element) }
        let r = Removal(entries: taken, thumbs: thumbs.filter { ids.contains($0.key) })
        entries.removeAll { ids.contains($0.id) }
        for id in ids { thumbs[id] = nil }
        save()
        return r
    }

    /// Undo: the entries back where they were.
    func restore(_ r: Removal) {
        for (at, e) in r.entries where !entries.contains(where: { $0.id == e.id }) {
            entries.insert(e, at: min(at, entries.count))
        }
        thumbs.merge(r.thumbs) { now, _ in now }
        save()
    }

    /// The removal's Undo is over: the thumbnails of the entries not back go.
    func forget(_ r: Removal) {
        forgetThumbnails(r.entries.map(\.entry.id).filter { id in !entries.contains { $0.id == id } })
    }

    /// A document renamed (Rename…): its entry by the new name, its bookmark made again from `io`.
    func renamed(_ id: Entry.ID, url: URL, name: String) {
        guard let i = entries.firstIndex(where: { $0.id == id }) else { return }
        entries[i].name = name
        entries[i].path = Self.place(url)
        save()
        bookmark(id, url)
    }

    /// Puts the document first in the list now; its bookmark follows from `io`.
    func remember(url: URL, name: String, pages: Int, page: Int) -> Entry.ID {
        // By where its file is, whatever its page count now (another app may have changed it under
        // unsaved edits: the entry they're journaled under is still its own).
        var e = entryID(for: url, name: name).flatMap(entry) ?? Entry(name: name, bookmark: Data(), page: page, pages: pages, opened: .now)
        e.opened = .now
        e.name = name
        e.pages = pages
        e.path = Self.place(url)
        entries.removeAll { $0.id == e.id }
        entries.insert(e, at: 0)
        // Past the list's length the oldest go, but not one whose document has unsaved edits (its
        // entry is the only way back to them: its journal's folder is named by it), nor one open in
        // an iPad tab (it's how the tab opens it).
        let past = entries.dropFirst(Self.keep).filter { !Editing.kept(Editing.journal(for: $0.id.uuidString)).edits && !WindowTabs.holds($0.id) }.map(\.id)
        forgetThumbnails(past)
        entries.removeAll { past.contains($0.id) }
        bookmark(e.id, url)
        save()
        return e.id
    }

    /// The entry's bookmark made from `io`, then kept.
    private func bookmark(_ id: Entry.ID, _ url: URL) {
        io.async {
            guard let bookmark = try? url.bookmarkData() else { return }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let i = self.entries.firstIndex(where: { $0.id == id }) else { return }
                    self.entries[i].bookmark = bookmark
                    self.save()
                }
            }
        }
    }

    func positionRecorder(_ id: Entry.ID) -> (Int, Double?, Int) -> Void {
        { [weak self] p, y, shown in self?.setPosition(id, p, y, shown) }
    }

    private func setPosition(_ id: Entry.ID, _ page: Int, _ offset: Double?, _ shown: Int) {
        guard let i = entries.firstIndex(where: { $0.id == id }), entries[i].page != page || entries[i].offset != offset || entries[i].shown != shown else { return }
        entries[i].page = page
        entries[i].offset = offset
        entries[i].shown = shown
        save()
    }

    /// Writes the list from `io`, at most twice a second: changes meanwhile go in the same write.
    private func save() {
        guard !saveQueued else { return }
        saveQueued = true
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) {
            MainActor.assumeIsolated {
                self.saveQueued = false
                let list = self.entries, key = Self.key
                self.io.async {
                    if let data = try? JSONEncoder().encode(list) { UserDefaults.standard.set(data, forKey: key) }
                }
            }
        }
    }

    nonisolated static let thumbnails = URL.cachesDirectory.appending(path: "Recents", directoryHint: .isDirectory)
    nonisolated static func thumbnail(_ id: Entry.ID) -> URL { thumbnails.appending(path: id.uuidString + ".png") }
    /// A thumbnail's width, as Home shows it.
    nonisolated static let thumbWidth: CGFloat = 32

    /// Home's thumbnails, read once off the main thread (Home's first appearing).
    func readThumbnails() {
        guard !thumbsRead else { return }
        thumbsRead = true
        let ids = entries.map(\.id)
        io.async {
            var found: [Entry.ID: UIImage] = [:]
            for id in ids {
                if let i = UIImage(contentsOfFile: Self.thumbnail(id).path) { found[id] = i.preparingForDisplay() ?? i }
            }
            DispatchQueue.main.async { MainActor.assumeIsolated { self.thumbs.merge(found) { kept, _ in kept } } }
        }
    }

    /// `id` shown (opened, or left): whether it needed a password, and (if not) its first page
    /// drawn small off the main thread, as Home shows it. A protected document's page isn't kept
    /// on disk in the clear (one from before goes).
    func shown(_ id: Entry.ID, locked: Bool, document: PdfDocument, scale: CGFloat) {
        guard let i = entries.firstIndex(where: { $0.id == id }) else { return }
        if entries[i].locked != locked {
            entries[i].locked = locked
            save()
        }
        guard !locked else { return forgetThumbnails([id]) }
        let doc = Unsendable(document)
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 1) {
            guard let size = doc.value.pageSizes.first, size.width > 0 else { return }
            let s = Self.thumbWidth * scale / size.width
            let rect = CGRect(x: 0, y: 0, width: (size.width * s).rounded(.up), height: (size.height * s).rounded(.up))
            guard let cg = doc.value.render(page: 0, scale: s, rect: rect, cancel: Cancel(), theme: .original)?.image else { return }
            let image = UIImage(cgImage: cg, scale: scale, orientation: .up)
            try? FileManager.default.createDirectory(at: Self.thumbnails, withIntermediateDirectories: true)
            try? image.pngData()?.write(to: Self.thumbnail(id), options: .atomic)
            DispatchQueue.main.async {
                MainActor.assumeIsolated { if self.entries.contains(where: { $0.id == id }) { self.thumbs[id] = image } }
            }
        }
    }

    private func forgetThumbnails(_ ids: [Entry.ID]) {
        guard !ids.isEmpty else { return }
        for id in ids { thumbs[id] = nil }
        io.async { for id in ids { try? FileManager.default.removeItem(at: Self.thumbnail(id)) } }
    }

    /// Lets go of journal folders no edit will come back from, a moment after launch, off the main
    /// thread (a journal is a folder named by its entry). Unsaved edits go only with Don't Save, never
    /// with age: a folder holding them stays unless its entry's out of the list (no opening reaches
    /// them) and it has no copy of its document to open them from. One without edits goes once its
    /// entry's out of the list or it's untouched for 30 days. The folders are listed first, so a
    /// session begun meanwhile (its entry in the list) isn't touched.
    func pruneJournals() {
        let kept = Set(entries.map(\.id.uuidString))
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 1) {
            let fm = FileManager.default
            let keys: [URLResourceKey] = [.contentModificationDateKey]
            guard let items = try? fm.contentsOfDirectory(at: Editing.journal, includingPropertiesForKeys: keys) else { return }
            let old = Date.now.addingTimeInterval(-30 * 24 * 3600)
            for url in items {
                let listed = kept.contains(url.lastPathComponent)
                let journal = Editing.kept(url)
                let gone = journal.edits
                    ? !listed && !journal.base
                    : !listed || ((try? url.resourceValues(forKeys: Set(keys)))?.contentModificationDate ?? .distantPast) < old
                if gone { try? fm.removeItem(at: url) }
            }
        }
    }

    /// The documents asked for at launch, for the first window to open (once).
    func takeLaunchDocuments() -> [URL] {
        defer { launchDocuments = [] }
        return launchDocuments
    }

    /// `-ReaderOpen PATH` (absolute, or in the app's Documents) opens a document at launch, as Files
    /// would, for measuring (repeated, the iPad opens each in a tab); `-ReaderSample` (debug builds) opens
    /// a made-up one for the smoke test, in its pages.
    private static func launchArguments() -> [URL] {
        let args = ProcessInfo.processInfo.arguments
        let paths = args.indices.dropLast().filter { args[$0] == "-ReaderOpen" }.map { args[$0 + 1] }
        if !paths.isEmpty { return paths.map { $0.hasPrefix("/") ? URL(fileURLWithPath: $0) : URL.documentsDirectory.appending(path: $0) } }
        #if DEBUG
        if args.contains("-ReaderSample") { return [Sample.make()] }
        #endif
        return []
    }
}