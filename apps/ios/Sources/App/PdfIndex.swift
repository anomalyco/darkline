import Foundation
import Observation
import UniformTypeIdentifiers

/// All PDFs (Home's second tab): every PDF in the app's own folder (its scans among them) and in the
/// folders picked with Add folder (iOS shows an app only those), read off the main thread with only
/// the resource keys the list shows. The list is kept in Caches and shown at once the next time; it's
/// read again only as the tab appears or the app comes back with it showing, never polled, and
/// changes only when something did. An iCloud file not downloaded is listed as it is, never fetched.
@MainActor
@Observable
final class PdfIndex {
    struct Item: Codable, Hashable, Identifiable, Sendable {
        /// Its folder (Folder.id; nil: the app's own) and its path in it.
        var folder: UUID?
        var path: String
        var name: String
        var modified: Date
        var size: Int64
        var id: String { (folder?.uuidString ?? "") + "/" + path }
        /// One of the scans: in the app's Scans folder (WindowModel.scansFolder).
        var isScan: Bool { folder == nil && path.hasPrefix("Scans/") }
    }

    /// A folder picked: a security-scoped bookmark, and its name as Files gives it.
    struct Folder: Codable, Hashable, Identifiable, Sendable {
        var id = UUID()
        var name: String
        var bookmark: Data
    }

    private(set) var items: [Item] = []
    /// Scans deleted whose Undo still shows: left out of the lists, their files still there.
    private(set) var hidden: Set<Item.ID> = []
    /// The list as Home shows it, without those.
    var shown: [Item] { hidden.isEmpty ? items : items.filter { !hidden.contains($0.id) } }
    private(set) var folders: [Folder] = []
    /// Where each folder picked is, its access started and held while the app runs (its PDFs open
    /// from it).
    @ObservationIgnored private var roots: [UUID: URL] = [:]
    @ObservationIgnored private var reading = false
    @ObservationIgnored private var again = false
    /// Bumped as the folders or the list change here (a folder added or removed, a scan deleted):
    /// a read begun before is out of date, and is made again rather than shown.
    @ObservationIgnored private var generation = 0

    private static let foldersKey = "all-pdfs-folders"
    nonisolated private static let cache = URL.cachesDirectory.appending(path: "AllPDFs.json")
    nonisolated private static let keys: [URLResourceKey] = [.isRegularFileKey, .contentTypeKey, .contentModificationDateKey, .fileSizeKey]

    /// The folders picked; the list as it was last read, off the main thread.
    init() {
        if let d = UserDefaults.standard.data(forKey: Self.foldersKey), let f = try? JSONDecoder().decode([Folder].self, from: d) { folders = f }
        DispatchQueue.global(qos: .utility).async {
            let start = DispatchTime.now()
            let cached = (try? Data(contentsOf: Self.cache)).flatMap { try? JSONDecoder().decode([Item].self, from: $0) } ?? []
            DebugLog.write("all pdfs: \(cached.count) from the cache in \(Self.ms(since: start)) ms")
            DispatchQueue.main.async { MainActor.assumeIsolated { if !self.reading, self.items.isEmpty { self.items = cached } } }
        }
    }

    /// The name a row shows for where it is: the folder it's in.
    func folderName(_ i: Item) -> String {
        let parent = (i.path as NSString).deletingLastPathComponent
        if !parent.isEmpty { return (parent as NSString).lastPathComponent }
        guard let id = i.folder else { return About.name }
        return folders.first { $0.id == id }?.name ?? ""
    }

    /// Where an item's file is (its folder's access started).
    func url(of i: Item) -> URL? {
        guard let id = i.folder else { return URL.documentsDirectory.appending(path: i.path) }
        if roots[id] == nil, let f = folders.first(where: { $0.id == id }), let url = Self.resolve(f) { roots[id] = url }
        return roots[id]?.appending(path: i.path)
    }

    /// Reads the folders again (the tab appearing, the app coming back with it showing), off the main
    /// thread; the list changes only if something in it did.
    func refresh() {
        guard !reading else { return again = true }
        reading = true
        let folders = self.folders, known = roots, generation = self.generation
        DispatchQueue.global(qos: .utility).async {
            let start = DispatchTime.now(), cpu = Self.threadCPU()
            var found: [Item] = [], seen = Set<String>(), placed: [UUID: URL] = [:]
            Self.read(URL.documentsDirectory, folder: nil, into: &found, seen: &seen)
            for f in folders {
                if let url = known[f.id] {
                    Self.read(url, folder: f.id, into: &found, seen: &seen)
                } else if let url = Self.resolve(f) {
                    placed[f.id] = url
                    Self.read(url, folder: f.id, into: &found, seen: &seen)
                }
            }
            let wall = Self.ms(since: start), used = Self.threadCPU() - cpu
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    // Each folder's access is started once and held (`roots`): one resolved here
                    // that's had its access started meanwhile, or isn't listed any more, ends it.
                    for (id, url) in placed {
                        if self.roots[id] == nil, self.folders.contains(where: { $0.id == id }) { self.roots[id] = url } else { url.stopAccessingSecurityScopedResource() }
                    }
                    guard generation == self.generation else {
                        self.reading = false
                        return self.refresh()
                    }
                    let changed = found != self.items
                    if changed {
                        self.items = found
                        Self.keep(found)
                    }
                    DebugLog.write("all pdfs: read \(found.count) in \(wall) ms, \(Int(used)) ms CPU\(changed ? "" : ", unchanged")")
                    self.reading = false
                    if self.again {
                        self.again = false
                        self.refresh()
                    }
                }
            }
        }
    }

    /// A folder picked (the document picker's folder mode): kept by a bookmark, its PDFs read now.
    /// One already listed isn't added again.
    func add(_ url: URL) {
        let scoped = url.startAccessingSecurityScopedResource()
        let path = url.standardizedFileURL.path
        guard roots.values.allSatisfy({ $0.standardizedFileURL.path != path }), let bookmark = try? url.bookmarkData() else {
            if scoped { url.stopAccessingSecurityScopedResource() }
            return
        }
        let f = Folder(name: (try? url.resourceValues(forKeys: [.localizedNameKey]))?.localizedName ?? url.lastPathComponent, bookmark: bookmark)
        folders.append(f)
        roots[f.id] = url
        generation += 1
        saveFolders()
        refresh()
    }

    /// A folder no longer listed (its files stay where they are).
    func remove(_ f: Folder) {
        folders.removeAll { $0.id == f.id }
        roots.removeValue(forKey: f.id)?.stopAccessingSecurityScopedResource()
        items.removeAll { $0.folder == f.id }
        generation += 1
        saveFolders()
        Self.keep(items)
    }

    func hide(_ i: Item) { hidden.insert(i.id) }
    func unhide(_ i: Item) { hidden.remove(i.id) }

    /// A scan's file deleted for good (its Undo over), coordinated with its other readers and writers,
    /// off the main thread; then out of the list.
    func delete(_ i: Item, at url: URL) {
        DispatchQueue.global(qos: .utility).async {
            var failed: NSError?
            NSFileCoordinator().coordinate(writingItemAt: url, options: .forDeleting, error: &failed) { try? FileManager.default.removeItem(at: $0) }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    self.generation += 1
                    self.items.removeAll { $0.id == i.id }
                    self.hidden.remove(i.id)
                    Self.keep(self.items)
                }
            }
        }
    }

    private func saveFolders() {
        if let d = try? JSONEncoder().encode(folders) { UserDefaults.standard.set(d, forKey: Self.foldersKey) }
    }

    /// The list written to the cache, off the main thread.
    private static func keep(_ items: [Item]) {
        DispatchQueue.global(qos: .utility).async { if let d = try? JSONEncoder().encode(items) { try? d.write(to: cache, options: .atomic) } }
    }

    /// A folder's place, its access started.
    nonisolated private static func resolve(_ f: Folder) -> URL? {
        var stale = false
        guard let url = try? URL(resolvingBookmarkData: f.bookmark, bookmarkDataIsStale: &stale) else { return nil }
        _ = url.startAccessingSecurityScopedResource()
        return url
    }

    /// The PDFs in `root` and under it (by type; hidden files and packages left out), each once.
    nonisolated private static func read(_ root: URL, folder: UUID?, into found: inout [Item], seen: inout Set<String>) {
        guard let e = FileManager.default.enumerator(at: root, includingPropertiesForKeys: keys, options: [.skipsHiddenFiles, .skipsPackageDescendants]) else { return }
        let base = root.standardizedFileURL.path + "/", wanted = Set(keys)
        for case let url as URL in e {
            guard let v = try? url.resourceValues(forKeys: wanted), v.isRegularFile == true,
                  v.contentType?.conforms(to: .pdf) == true || (url.pathExtension.isEmpty && FileName.hasPdfHeader(url)) else { continue }
            let full = url.standardizedFileURL.path
            guard seen.insert(full).inserted else { continue }
            let path = full.hasPrefix(base) ? String(full.dropFirst(base.count)) : url.lastPathComponent
            found.append(Item(folder: folder, path: path, name: url.deletingPathExtension().lastPathComponent, modified: v.contentModificationDate ?? .distantPast, size: Int64(v.fileSize ?? 0)))
        }
    }

    nonisolated private static func ms(since start: DispatchTime) -> Int { Int((DispatchTime.now().uptimeNanoseconds - start.uptimeNanoseconds) / 1_000_000) }

    /// This thread's CPU time, in milliseconds.
    nonisolated private static func threadCPU() -> Double {
        var t = timespec()
        clock_gettime(CLOCK_THREAD_CPUTIME_ID, &t)
        return Double(t.tv_sec) * 1000 + Double(t.tv_nsec) / 1_000_000
    }
}
