import CoreGraphics
import Foundation
import ImageIO
import ReaderFFI
import Synchronization
import UIKit

/// A page's corners in its photo, normalised to the photo turned upright, from its top left: top
/// left, top right, bottom right, bottom left (the core's order).
struct Quad: Equatable, Sendable {
    var points: [CGPoint]

    /// Most of the photo: where the corners start when no page was found.
    static let inset = Quad(points: [CGPoint(x: 0.08, y: 0.06), CGPoint(x: 0.92, y: 0.06), CGPoint(x: 0.92, y: 0.94), CGPoint(x: 0.08, y: 0.94)])

    /// Its share of the photo.
    var area: CGFloat {
        var a: CGFloat = 0
        for i in 0..<points.count {
            let p = points[i], q = points[(i + 1) % points.count]
            a += p.x * q.y - q.x * p.y
        }
        return abs(a) / 2
    }

    /// How far its corners are from o's, the farthest (a share of the photo's side).
    func distance(to o: Quad) -> CGFloat {
        zip(points, o.points).map { hypot($0.x - $1.x, $0.y - $1.y) }.max() ?? 1
    }

    /// x then y, as the core takes them.
    var floats: [Float] { points.flatMap { [Float($0.x), Float($0.y)] } }

    init(points: [CGPoint]) {
        self.points = points
    }

    init(_ f: (Float, Float, Float, Float, Float, Float, Float, Float)) {
        points = [CGPoint(x: CGFloat(f.0), y: CGFloat(f.1)), CGPoint(x: CGFloat(f.2), y: CGFloat(f.3)), CGPoint(x: CGFloat(f.4), y: CGFloat(f.5)), CGPoint(x: CGFloat(f.6), y: CGFloat(f.7))]
    }
}

/// How a scanned page keeps its colours (READER_SCAN_*): by itself (colour where it has coloured
/// ink, else grey or black and white), black and white, or every colour.
enum ScanMode: Int, CaseIterable, Sendable {
    case auto, text, colour

    var name: String {
        switch self {
        case .auto: Strings.auto
        case .text: Strings.textMode
        case .colour: Strings.colourMode
        }
    }
}

/// A captured page, as the core keeps it: where it's cut and where it was found, its colour mode
/// and quarter turns, the words recognised on it, and (once processed) its bytes in each mode.
struct ScanPage: Identifiable, Equatable, Sendable {
    let id: UUID
    var corners: Quad
    var found: Quad
    var mode: ScanMode
    var turns: Int
    var words: Int
    /// Bytes in the file in each mode (Auto, Text, Colour); 0 before it's processed.
    var sizes: [Int]

    init(id: UUID, _ i: ReaderScanPageInfo) {
        self.id = id
        corners = i.has_corners != 0 ? Quad(i.corners) : Quad(points: [CGPoint(x: 0, y: 0), CGPoint(x: 1, y: 0), CGPoint(x: 1, y: 1), CGPoint(x: 0, y: 1)])
        found = i.has_found != 0 ? Quad(i.found) : corners
        mode = ScanMode(rawValue: Int(i.mode)) ?? .auto
        turns = Int(i.turn)
        words = Int(i.words)
        sizes = [Int(i.sizes.0), Int(i.sizes.1), Int(i.sizes.2)]
    }

    var size: Int { sizes[mode.rawValue] }
}

/// Where a scan's pages go (kept in the draft as its target): after a recent document's page
/// after (0-based), or (no entry) a new PDF in Scans.
struct ScanTarget: Codable, Equatable, Sendable {
    var entry: UUID?
    var name: String?
    var after: Int?
}

/// A draft on disk, as Home lists it.
struct ScanDraftInfo: Identifiable, Sendable {
    let dir: URL
    let target: ScanTarget
    let pages: Int
    var id: URL { dir }
}

/// The core's scan session (safe from several threads), and the order of its pages by our ids,
/// under a lock: a write changes the core and the order together; processing finds its page's
/// index there just before it asks; once closed, nothing asks.
private final class ScanHandle: @unchecked Sendable {
    let ptr: OpaquePointer
    private let lock = NSLock()
    private var ids: [UUID] = []
    private(set) var closed = false

    init(_ ptr: OpaquePointer) { self.ptr = ptr }

    func set(_ ids: [UUID]) { lock.withLock { self.ids = ids } }

    /// A write: the core's call and the order's change together (none if it failed, or closed).
    func write(_ call: (OpaquePointer) -> ReaderStatus, then change: (inout [UUID]) -> Void = { _ in }) -> Bool {
        lock.withLock {
            guard !closed, call(ptr) == READER_STATUS_OK else { return false }
            change(&ids)
            return true
        }
    }

    /// Page `id`'s index now (nil: gone, or closed).
    func index(_ id: UUID) -> Int? { lock.withLock { closed ? nil : ids.firstIndex(of: id) } }

    func close() { lock.withLock { closed = true } }
}

/// The draft folders open now, in any window (the app's windows share one process): one opening at
/// a time, so Home in another window neither lists nor lets go of a scan under way, and a draft
/// isn't opened twice. Released once the core has closed it.
enum LiveDrafts {
    private nonisolated static let open = Mutex<Set<String>>([])

    nonisolated static func claim(_ dir: URL) -> Bool { open.withLock { $0.insert(key(dir)).inserted } }
    nonisolated static func release(_ dir: URL) { open.withLock { _ = $0.remove(key(dir)) } }
    private nonisolated static func key(_ dir: URL) -> String { dir.standardizedFileURL.path(percentEncoded: false) }
}

/// A scan under way: the core's (reader_scan_*), over its draft folder, which keeps every photo
/// and change synced before the call that made it returns, so nothing captured is lost; a crash,
/// the system closing the app or Close leaves it to resume (Home's Resume scan) until it's saved
/// or discarded. In Application Support/ScanDrafts/<id>, kept out of backups; nothing goes to
/// Photos. The core's calls run on one queue, in order; `pages` mirrors its pages for the screens.
@MainActor
@Observable
final class ScanDraft {
    private(set) var pages: [ScanPage]
    let target: ScanTarget
    @ObservationIgnored let dir: URL
    @ObservationIgnored private let scan: ScanHandle
    /// Writes (each synced to the draft before it returns) in order, never behind processing; and
    /// processing, which takes a few hundred milliseconds a page.
    @ObservationIgnored private let writes = DispatchQueue(label: "scan-writes", qos: .userInitiated)
    @ObservationIgnored private let work = DispatchQueue(label: "scan-work", qos: .userInitiated)
    @ObservationIgnored private var closed = false
    /// A write failed (the change isn't kept): the scanner says so.
    @ObservationIgnored var onFailure: (@MainActor () -> Void)?

    nonisolated static var root: URL { URL.applicationSupportDirectory.appending(path: "ScanDrafts", directoryHint: .isDirectory) }

    /// A new scan for `target`.
    convenience init?(target: ScanTarget) {
        try? FileManager.default.createDirectory(at: Self.root, withIntermediateDirectories: true)
        var root = Self.root, values = URLResourceValues()
        values.isExcludedFromBackup = true
        try? root.setResourceValues(values)
        // Claimed before the core makes its folder: Home in another window never sees it unclaimed.
        let dir = Self.root.appending(path: UUID().uuidString, directoryHint: .isDirectory)
        guard LiveDrafts.claim(dir) else { return nil }
        guard let h = Self.open(dir) else {
            LiveDrafts.release(dir)
            return nil
        }
        self.init(h.0, h.1, target: target)
        if let json = try? JSONEncoder().encode(target), let s = String(data: json, encoding: .utf8) {
            let scan = self.scan
            writes.async { _ = scan.write { p in s.withCString { reader_scan_set_target(p, $0) } } }
        }
    }

    /// A scan left unfinished, its pages read back; nil if it's open (in another window).
    convenience init?(resuming dir: URL) {
        guard LiveDrafts.claim(dir) else { return nil }
        guard let h = Self.open(dir) else {
            LiveDrafts.release(dir)
            return nil
        }
        self.init(h.0, h.1, target: Self.target(h.1))
    }

    private init(_ dir: URL, _ scan: ScanHandle, target: ScanTarget) {
        self.dir = dir
        self.scan = scan
        self.target = target
        pages = (0..<Int(reader_scan_page_count(scan.ptr))).map { i in
            var info = ReaderScanPageInfo()
            _ = reader_scan_page(scan.ptr, UInt32(i), &info)
            return ScanPage(id: UUID(), info)
        }
        scan.set(pages.map(\.id))
    }

    nonisolated private static func open(_ dir: URL) -> (URL, ScanHandle)? {
        var s: OpaquePointer?
        guard dir.withUnsafeFileSystemRepresentation({ reader_scan_open($0, &s) }) == READER_STATUS_OK, let s else { return nil }
        return (dir, ScanHandle(s))
    }

    nonisolated private static func target(_ scan: ScanHandle) -> ScanTarget {
        var t: OpaquePointer?
        guard reader_scan_target(scan.ptr, &t) == READER_STATUS_OK, let t else { return ScanTarget() }
        defer { reader_string_free(t) }
        var len = 0
        guard let p = reader_string_utf8(t, &len) else { return ScanTarget() }
        return (try? JSONDecoder().decode(ScanTarget.self, from: Data(bytes: p, count: len))) ?? ScanTarget()
    }

    /// The drafts on disk, newest first; those with no page are let go of. A scan under way (in any
    /// window) is neither listed nor let go of: each draft is claimed while it's looked at. Off the
    /// main thread.
    nonisolated static func all() -> [ScanDraftInfo] {
        let fm = FileManager.default
        guard let dirs = try? fm.contentsOfDirectory(at: root, includingPropertiesForKeys: [.creationDateKey]) else { return [] }
        let found = dirs.compactMap { d -> (ScanDraftInfo, Date)? in
            guard LiveDrafts.claim(d) else { return nil }
            defer { LiveDrafts.release(d) }
            guard let h = open(d)?.1 else { return nil }
            let n = Int(reader_scan_page_count(h.ptr)), t = target(h)
            guard n > 0 else {
                _ = reader_scan_discard(h.ptr)
                return nil
            }
            reader_scan_close(h.ptr)
            let made = (try? d.resourceValues(forKeys: [.creationDateKey]).creationDate) ?? .distantPast
            return (ScanDraftInfo(dir: d, target: t, pages: n), made)
        }
        return found.sorted { $0.1 > $1.1 }.map(\.0)
    }

    /// A draft's first page as it'll be, small (Home's row). Off the main thread.
    nonisolated static func firstPage(_ dir: URL, side: Int) -> UIImage? {
        guard let h = open(dir)?.1 else { return nil }
        defer { reader_scan_close(h.ptr) }
        return preview(h, 0, side)
    }

    /// Lets a draft on disk go (Home's Discard), unless it's open in a scan (in another window).
    nonisolated static func discard(_ dir: URL) {
        DispatchQueue.global(qos: .utility).async {
            guard LiveDrafts.claim(dir) else { return }
            defer { LiveDrafts.release(dir) }
            if let h = open(dir)?.1 { _ = reader_scan_discard(h.ptr) } else { try? FileManager.default.removeItem(at: dir) }
        }
    }

    // MARK: Pages

    /// Keeps a photo (in place of page `replacing`, a retake): on disk with the manifest before
    /// `done` (nil if it couldn't be).
    func add(_ jpeg: Data, quad: Quad, exif: Int, replacing: Int?, attachBurst: (@Sendable (OpaquePointer, UInt32) -> Void)? = nil, done: @escaping @MainActor (ScanPage?) -> Void) {
        let scan = self.scan, corners = quad.floats, id = UUID()
        writes.async {
            var index: UInt32 = 0
            let ok = scan.write({ p in
                jpeg.withUnsafeBytes { b in
                    corners.withUnsafeBufferPointer { c in
                        reader_scan_add(p, b.bindMemory(to: UInt8.self).baseAddress, b.count, c.baseAddress, UInt32(exif), Int32(replacing ?? -1), &index)
                    }
                }
            }, then: { ids in
                if let i = replacing, ids.indices.contains(i) { ids[i] = id } else { ids.append(id) }
            })
            if ok { attachBurst?(scan.ptr, index) }
            var info = ReaderScanPageInfo()
            let read = ok && reader_scan_page(scan.ptr, index, &info) == READER_STATUS_OK
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard read else { return done(nil) }
                    let page = ScanPage(id: id, info)
                    if let i = replacing, self.pages.indices.contains(i) { self.pages[i] = page } else { self.pages.append(page) }
                    done(page)
                }
            }
        }
    }

    func update(_ page: ScanPage) {
        guard let i = pages.firstIndex(where: { $0.id == page.id }), pages[i] != page else { return }
        // Its sizes stay as they were till the page is made again (no line comes and goes).
        var p = page
        p.sizes = pages[i].sizes
        pages[i] = p
        let scan = self.scan, corners = p.corners.floats, mode = UInt32(p.mode.rawValue), turn = UInt32(p.turns % 4), id = p.id
        written { scan.index(id).map { i in scan.write { p in corners.withUnsafeBufferPointer { reader_scan_set(p, UInt32(i), $0.baseAddress, mode, turn) } } } ?? false }
    }

    func move(from: Int, to: Int) {
        guard from != to, pages.indices.contains(from), pages.indices.contains(to) else { return }
        pages.insert(pages.remove(at: from), at: to)
        let scan = self.scan
        written { scan.write({ reader_scan_move($0, UInt32(from), UInt32(to)) }, then: { $0.insert($0.remove(at: from), at: to) }) }
    }

    func remove(_ id: UUID) {
        guard let i = pages.firstIndex(where: { $0.id == id }) else { return }
        pages.remove(at: i)
        let scan = self.scan
        written { scan.index(id).map { j in scan.write({ reader_scan_delete($0, UInt32(j)) }, then: { $0.remove(at: j) }) } ?? false }
    }

    func thumbOverText(_ id: UUID, done: @escaping @MainActor (Bool) -> Void) {
        let scan = self.scan
        work.async {
            var flag: UInt32 = 0
            let hit = scan.index(id).map { reader_scan_thumb_over_text(scan.ptr, UInt32($0), &flag) == READER_STATUS_OK && flag != 0 } ?? false
            DispatchQueue.main.async { MainActor.assumeIsolated { done(hit) } }
        }
    }

    func fillMargin(_ id: UUID, mask: [UInt8], width: Int, height: Int, done: @escaping @MainActor (Float?, UIImage?, UIImage?) -> Void) {
        let scan = self.scan
        work.async {
            guard let i = scan.index(id) else {
                DispatchQueue.main.async { MainActor.assumeIsolated { done(nil, nil, nil) } }
                return
            }
            var guarded: Float = 0
            let ok = mask.withUnsafeBufferPointer { b in
                reader_scan_fill_margin(scan.ptr, UInt32(i), b.baseAddress, b.count, UInt32(width), UInt32(height), &guarded) == READER_STATUS_OK
            }
            let thumb = ok ? Self.preview(scan, i, 240) : nil
            let pic = ok ? Self.preview(scan, i, 1200) : nil
            DispatchQueue.main.async { MainActor.assumeIsolated { done(ok ? guarded : nil, thumb, pic) } }
        }
    }

    func clearMargin(_ id: UUID, done: @escaping @MainActor (UIImage?, UIImage?) -> Void) {
        let scan = self.scan
        work.async {
            guard let i = scan.index(id), reader_scan_clear_margin(scan.ptr, UInt32(i)) == READER_STATUS_OK else {
                DispatchQueue.main.async { MainActor.assumeIsolated { done(nil, nil) } }
                return
            }
            var info = ReaderScanPageInfo()
            _ = reader_scan_process(scan.ptr, UInt32(i), nil, &info)
            let thumb = Self.preview(scan, i, 240)
            let pic = Self.preview(scan, i, 1200)
            DispatchQueue.main.async { MainActor.assumeIsolated { done(thumb, pic) } }
        }
    }

    /// Makes page `id` as it'll go into the document (its bytes in each mode), with its thumbnail,
    /// its larger picture and (text) a larger image for recognising its words; `done` hears nil when
    /// it couldn't be made (or the page went), so what waits for it (Save, for its words) doesn't
    /// wait for ever.
    func process(_ id: UUID, text: Bool, done: @escaping @MainActor (ScanPage?, UIImage?, UIImage?, CVPixelBuffer?) -> Void) {
        let scan = self.scan
        work.async {
            var info = ReaderScanPageInfo()
            guard let i = scan.index(id), reader_scan_process(scan.ptr, UInt32(i), nil, &info) == READER_STATUS_OK else {
                DispatchQueue.main.async { MainActor.assumeIsolated { done(nil, nil, nil, nil) } }
                return
            }
            let at = { scan.index(id) }
            let thumb = at().flatMap { Self.preview(scan, $0, 240) }, picture = at().flatMap { Self.preview(scan, $0, 1400) }, words = text ? at().flatMap { Self.textBuffer(scan, $0, 2400) } : nil
            let shown = Unsendable((thumb, picture, words))
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let j = self.pages.firstIndex(where: { $0.id == id }) else { return done(nil, nil, nil, nil) }
                    var p = self.pages[j]
                    p.sizes = [Int(info.sizes.0), Int(info.sizes.1), Int(info.sizes.2)]
                    self.pages[j] = p
                    done(p, shown.value.0, shown.value.1, shown.value.2)
                }
            }
        }
    }

    /// Page `id`'s review picture again (it's made: the core draws it from what it kept).
    func picture(_ id: UUID, done: @escaping @MainActor (UIImage?) -> Void) {
        let scan = self.scan
        work.async {
            let image = Unsendable(scan.index(id).flatMap { Self.preview(scan, $0, 1400) })
            DispatchQueue.main.async { MainActor.assumeIsolated { done(image.value) } }
        }
    }

    /// Home's thumbnail of the draft, a small JPEG beside its pages (it goes with the draft).
    nonisolated static let thumbnailName = "home-thumbnail.jpg"

    func keepThumbnail(_ image: UIImage) {
        guard !closed else { return }
        let url = dir.appending(path: Self.thumbnailName), scan = self.scan, shown = Unsendable(image)
        work.async {
            guard !scan.closed else { return }
            let k = min(1, 120 / max(shown.value.size.width, shown.value.size.height, 1))
            let size = CGSize(width: (shown.value.size.width * k).rounded(), height: (shown.value.size.height * k).rounded())
            let format = UIGraphicsImageRendererFormat()
            format.scale = 1
            let small = UIGraphicsImageRenderer(size: size, format: format).jpegData(withCompressionQuality: 0.8) { _ in shown.value.draw(in: CGRect(origin: .zero, size: size)) }
            try? small.write(to: url, options: .atomic)
        }
    }

    /// A draft's thumbnail for Home: its file, else (the app ended before its first page was made)
    /// that page made once, small, and kept for the next time. Off the main thread.
    nonisolated static func thumbnail(_ dir: URL) -> UIImage? {
        let url = dir.appending(path: thumbnailName)
        if let i = UIImage(contentsOfFile: url.path) { return i }
        guard let page = firstPage(dir, side: 120) else { return nil }
        try? page.jpegData(compressionQuality: 0.8)?.write(to: url, options: .atomic)
        return page
    }

    /// Page `id`'s recognised words (laid over it as invisible text when it goes in).
    func setWords(_ id: UUID, _ words: [ScanWord]) {
        guard let i = pages.firstIndex(where: { $0.id == id }) else { return }
        pages[i].words = words.count
        let scan = self.scan
        written {
            guard let j = scan.index(id) else { return false }
            var ok = false
            ScanWord.withC(words) { w, n in ok = scan.write { reader_scan_set_words($0, UInt32(j), w, n) } }
            return ok
        }
    }

    /// Page `id`'s photo as the camera gave it (the corner editor shows it whole).
    func photo(_ id: UUID, done: @escaping @MainActor (URL?) -> Void) {
        let scan = self.scan
        writes.async {
            var s: OpaquePointer?
            var url: URL?
            if let i = scan.index(id), reader_scan_photo_path(scan.ptr, UInt32(i), &s) == READER_STATUS_OK, let s {
                var len = 0
                if let p = reader_string_utf8(s, &len) { url = URL(fileURLWithPath: String(decoding: UnsafeBufferPointer(start: p, count: len), as: UTF8.self)) }
                reader_string_free(s)
            }
            let found = url
            DispatchQueue.main.async { MainActor.assumeIsolated { done(found) } }
        }
    }

    /// The scan as a new document at `url` (every page with its text layer; the core writes it beside
    /// and renames it into place, so it's whole or not there); `done` with whether it was.
    func writePDF(to url: URL, done: @escaping @MainActor (Bool) -> Void) {
        let scan = self.scan
        writes.async {
            let ok = scan.write { p in url.withUnsafeFileSystemRepresentation { reader_scan_write_pdf(p, $0, -1, nil) } }
            DispatchQueue.main.async { MainActor.assumeIsolated { done(ok) } }
        }
    }

    /// The scan, for the edit session's reader_edit_insert_scan, once what's queued is done.
    func withScan(_ body: @escaping @Sendable (OpaquePointer) -> Void) {
        let scan = self.scan
        writes.async { body(scan.ptr) }
    }

    /// Closes the scan; its draft stays.
    func close() {
        guard !closed else { return }
        closed = true
        let scan = self.scan, work = self.work, dir = self.dir
        writes.async {
            // Nothing asks once it's closed; what's being made finishes first.
            scan.close()
            work.sync {}
            reader_scan_close(scan.ptr)
            LiveDrafts.release(dir)
        }
    }

    /// Closes the scan and lets its draft go (its pages are in a document, or thrown away).
    func discard() {
        guard !closed else { return }
        closed = true
        let scan = self.scan, work = self.work, dir = self.dir
        writes.async {
            scan.close()
            work.sync {}
            _ = reader_scan_discard(scan.ptr)
            LiveDrafts.release(dir)
        }
    }

    /// A write on the writes queue; failed, the pages are read back as the core has them and the
    /// scanner says so.
    private func written(_ call: @escaping @Sendable () -> Bool) {
        let scan = self.scan
        writes.async {
            guard !call(), !scan.closed else { return }
            let n = Int(reader_scan_page_count(scan.ptr))
            let infos = (0..<n).map { i -> ReaderScanPageInfo in
                var info = ReaderScanPageInfo()
                _ = reader_scan_page(scan.ptr, UInt32(i), &info)
                return info
            }
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    // The ids kept where the pages are the same.
                    self.pages = infos.enumerated().map { i, info in ScanPage(id: self.pages.indices.contains(i) ? self.pages[i].id : UUID(), info) }
                    scan.set(self.pages.map(\.id))
                    self.onFailure?()
                }
            }
        }
    }

    /// Page `i` drawn as it'll be, fitting `side` × `side` pixels.
    nonisolated private static func preview(_ scan: ScanHandle, _ i: Int, _ side: Int) -> UIImage? {
        let stride = side * 4, capacity = stride * side
        let pixels = UnsafeMutablePointer<UInt8>.allocate(capacity: capacity)
        var w: UInt32 = 0, h: UInt32 = 0
        guard reader_scan_preview(scan.ptr, UInt32(i), UInt32(side), UInt32(side), pixels, stride, capacity, UInt32(READER_RENDER_BGRX), &w, &h) == READER_STATUS_OK, w > 0, h > 0 else {
            pixels.deallocate()
            return nil
        }
        guard let provider = CGDataProvider(dataInfo: nil, data: pixels, size: capacity, releaseData: { _, data, _ in UnsafeMutableRawPointer(mutating: data).deallocate() }),
              let img = CGImage(width: Int(w), height: Int(h), bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride, space: CGColorSpace(name: CGColorSpace.sRGB)!,
                                bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue), provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        else { return nil }
        return UIImage(cgImage: img)
    }

    /// Page `i` at most `side` long for reading its words: a pixel buffer on an IOSurface, ours
    /// to let go of. (Given a CGImage, Vision's CoreImage makes a surface from it and caches it, with
    /// the image, for as long as the app runs: 24 MiB a page on an iPhone.)
    nonisolated private static func textBuffer(_ scan: ScanHandle, _ i: Int, _ side: Int) -> CVPixelBuffer? {
        let stride = side * 4, capacity = stride * side
        let pixels = UnsafeMutablePointer<UInt8>.allocate(capacity: capacity)
        defer { pixels.deallocate() }
        var w: UInt32 = 0, h: UInt32 = 0
        var buffer: CVPixelBuffer?
        guard reader_scan_preview(scan.ptr, UInt32(i), UInt32(side), UInt32(side), pixels, stride, capacity, UInt32(READER_RENDER_BGRX), &w, &h) == READER_STATUS_OK, w > 0, h > 0,
              CVPixelBufferCreate(nil, Int(w), Int(h), kCVPixelFormatType_32BGRA, [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &buffer) == kCVReturnSuccess, let buffer
        else { return nil }
        CVPixelBufferLockBaseAddress(buffer, [])
        defer { CVPixelBufferUnlockBaseAddress(buffer, []) }
        guard let base = CVPixelBufferGetBaseAddress(buffer) else { return nil }
        // BGRX's fourth byte is 255: the same bytes as opaque BGRA.
        let row = CVPixelBufferGetBytesPerRow(buffer)
        for y in 0..<Int(h) { memcpy(base + y * row, pixels + y * stride, Int(w) * 4) }
        return buffer
    }

    /// The degrees a JPEG says it's turned from upright (its orientation tag).
    nonisolated static func exif(_ jpeg: Data) -> Int {
        guard let src = CGImageSourceCreateWithData(jpeg as CFData, nil),
              let props = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let o = props[kCGImagePropertyOrientation] as? UInt32 else { return 0 }
        switch CGImagePropertyOrientation(rawValue: o) {
        case .right, .rightMirrored: return 90
        case .down, .downMirrored: return 180
        case .left, .leftMirrored: return 270
        default: return 0
        }
    }
}

/// A recognised word: its text and its box's corners (TL, TR, BR, BL), normalised to the page as
/// shown, y down.
struct ScanWord: Sendable {
    let text: String
    let quad: Quad

    /// The words as the core's records, their texts alive for the call.
    static func withC(_ words: [ScanWord], _ body: (UnsafePointer<ReaderScanWord>?, Int) -> Void) {
        let texts = words.map { strdup($0.text) }
        defer { texts.forEach { free($0) } }
        let records = zip(words, texts).map { w, t in
            let f = w.quad.floats
            return ReaderScanWord(text: t, text_len: strlen(t!), quad: (f[0], f[1], f[2], f[3], f[4], f[5], f[6], f[7]))
        }
        records.withUnsafeBufferPointer { body($0.baseAddress, $0.count) }
    }
}

/// Something handed to the main thread that's used only there after.
struct Unsendable<T>: @unchecked Sendable {
    let value: T
    init(_ value: T) { self.value = value }
}