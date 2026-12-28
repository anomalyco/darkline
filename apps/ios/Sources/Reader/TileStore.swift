import CoreGraphics
import Foundation
import os

/// Renders page images on a few worker threads, the most urgent first, and keeps them under a byte
/// budget (least recently used out first). Its owner says once a frame what it wants (`sync`, one
/// lock), and gets what finished in batches on the main thread (`onReady`, one hop however many
/// finished meanwhile). Its owner calls `shutdown()` when done with it: the workers hold the
/// store until then. `park()` lets the workers end once nothing's left to render (an iPad tab
/// out of sight), and none start again until `unpark()` (it's shown).
final class TileStore: @unchecked Sendable {
    struct Key: Hashable, Sendable {
        let page: Int
        /// The render scale in 1/64 pixels a point; `TileStore.preview` for a page's preview.
        let level: Int
        let x: Int
        let y: Int
        /// The page's revision it shows (an edit redraws a page under a new one).
        var rev = 0
        let theme: PageTheme
    }

    static let preview = -1

    typealias Work = @Sendable (Cancel) -> RenderedImage?

    struct Want {
        let key: Key
        /// Lower is sooner.
        let priority: Double
    }

    /// Finished images, for the owner (the main thread).
    @MainActor var onReady: (([(Key, RenderedImage)]) -> Void)?

    private struct Job {
        var priority: Double
        let seq: UInt64
        let work: Work
    }

    /// A kept image in the recency list (most recent at `head`): each holds the one older than
    /// it, the cache and `head` hold the rest, so letting go of them lets go of every entry.
    private final class Entry {
        let key: Key
        let image: RenderedImage
        weak var newer: Entry?
        var older: Entry?
        init(_ key: Key, _ image: RenderedImage) {
            self.key = key
            self.image = image
        }
    }

    private let cond = NSCondition()
    private var pending: [Key: Job] = [:]
    private var running: [Key: Cancel] = [:]
    /// Keys wanted again while their cancelled render was still running: queued as it ends.
    private var renewed: [Key: Job] = [:]
    private var cache: [Key: Entry] = [:]
    private var head: Entry?
    private var tail: Entry?
    private var ready: [(Key, RenderedImage)] = []
    private var flushQueued = false
    private var bytes = 0
    private var tick: UInt64 = 0
    private let budget: Int
    private var stopped = false
    private var parked = false
    /// Workers running, of `workers` at most.
    private var alive = 0
    private let workers: Int
    private let name: String
    private let signposter = OSSignposter(subsystem: Perf.subsystem, category: "render")

    init(budget: Int, workers: Int, name: String) {
        self.budget = budget
        self.workers = workers
        self.name = name
        cond.lock()
        start()
        cond.unlock()
    }

    /// The workers end as the work asked for runs out, and none start until `unpark()`.
    func park() {
        cond.lock()
        defer { cond.unlock() }
        parked = true
        cond.broadcast()
    }

    func unpark() {
        cond.lock()
        defer { cond.unlock() }
        parked = false
        if !pending.isEmpty { start() }
    }

    /// Under the lock: every worker runs (work was asked for), unless parked.
    private func start() {
        while alive < workers, !stopped, !parked {
            alive += 1
            let t = Thread { [weak self] in self?.loop() }
            t.name = "\(name) \(alive - 1)"
            t.qualityOfService = .userInitiated
            t.start()
        }
    }

    /// The image for `key` if it's kept (and marks it used).
    func cached(_ key: Key) -> RenderedImage? {
        cond.lock()
        defer { cond.unlock() }
        return touch(key)?.image
    }

    /// The frame's wants, in one go: returns those kept (to show now), asks for the rest (`make`
    /// gives the work for a key not asked for yet), re-ranks what's waiting, and drops or stops
    /// what's no longer wanted.
    func sync(_ wants: [Want], make: (Key) -> Work) -> [(Key, RenderedImage)] {
        cond.lock()
        defer { cond.unlock() }
        var hits: [(Key, RenderedImage)] = []
        var wanted = Set<Key>(minimumCapacity: wants.count)
        var added = 0
        for w in wants {
            wanted.insert(w.key)
            if let e = touch(w.key) {
                hits.append((w.key, e.image))
            } else if let c = running[w.key] {
                // Stopped by an earlier frame (scrolled away and back): its image will be dropped,
                // so it's asked for again once that render ends (`loop`), else it'd never come.
                guard c.isCancelled else { continue }
                if renewed[w.key] != nil {
                    renewed[w.key]!.priority = w.priority
                } else {
                    tick += 1
                    renewed[w.key] = Job(priority: w.priority, seq: tick, work: make(w.key))
                }
            } else if pending[w.key] != nil {
                pending[w.key]!.priority = w.priority
            } else {
                tick += 1
                pending[w.key] = Job(priority: w.priority, seq: tick, work: make(w.key))
                added += 1
            }
        }
        for k in pending.keys where !wanted.contains(k) { pending[k] = nil }
        for k in renewed.keys where !wanted.contains(k) { renewed[k] = nil }
        for (k, c) in running where !wanted.contains(k) { c.cancel() }
        if added > 0 { start() }
        if added > 1 { cond.broadcast() } else if added == 1 { cond.signal() }
        return hits
    }

    /// Asks for one image (a thumbnail): it comes through `onReady`.
    func request(_ key: Key, priority: Double, work: @escaping Work) {
        cond.lock()
        defer { cond.unlock() }
        guard cache[key] == nil else { return }
        if let c = running[key] {
            // Back to the previous paper before its cancelled thumbnail finished.
            if c.isCancelled {
                tick += 1
                renewed[key] = Job(priority: priority, seq: tick, work: work)
            }
        } else if pending[key] != nil {
            pending[key]!.priority = priority
        } else {
            tick += 1
            pending[key] = Job(priority: priority, seq: tick, work: work)
            start()
            cond.signal()
        }
    }

    /// Drops the work asked for that `keep` no longer wants, and stops it if it's running.
    func cancel(unless keep: (Key) -> Bool) {
        cond.lock()
        defer { cond.unlock() }
        for k in pending.keys where !keep(k) { pending[k] = nil }
        for k in renewed.keys where !keep(k) { renewed[k] = nil }
        for (k, c) in running where !keep(k) { c.cancel() }
    }

    /// Page `page`'s kept images under new keys (an edit's new revision), or let go of (nil).
    func rekey(page: Int, _ to: (Key) -> Key?) {
        cond.lock()
        defer { cond.unlock() }
        for (k, e) in cache where k.page == page {
            remove(e)
            if let n = to(k) { keep(n, e.image) }
        }
    }

    /// Lets go of every kept image `keep` doesn't want (a memory warning).
    func purge(keeping keep: (Key) -> Bool) {
        cond.lock()
        defer { cond.unlock() }
        for (k, e) in cache where !keep(k) { remove(e) }
    }

    /// Stops the workers (each ends after its current render), drops the work asked for (which holds
    /// the document) and the kept images. The threads end and let go of the store.
    func shutdown() {
        cond.lock()
        defer { cond.unlock() }
        stopped = true
        pending = [:]
        renewed = [:]
        for c in running.values { c.cancel() }
        cache = [:]
        head = nil
        tail = nil
        bytes = 0
        ready = []
        cond.broadcast()
    }

    var keptBytes: Int {
        cond.lock()
        defer { cond.unlock() }
        return bytes
    }

    // MARK: Under the lock

    /// The kept entry for `key`, moved to the front.
    private func touch(_ key: Key) -> Entry? {
        guard let e = cache[key] else { return nil }
        if head !== e {
            unlink(e)
            link(e)
        }
        return e
    }

    private func link(_ e: Entry) {
        e.older = head
        e.newer = nil
        head?.newer = e
        head = e
        if tail == nil { tail = e }
    }

    private func unlink(_ e: Entry) {
        e.newer?.older = e.older
        e.older?.newer = e.newer
        if head === e { head = e.older }
        if tail === e { tail = e.newer }
        e.newer = nil
        e.older = nil
    }

    private func remove(_ e: Entry) {
        unlink(e)
        cache[e.key] = nil
        bytes -= e.image.bytes
    }

    /// Keeps `image`, the least recently used going first to make room; one bigger than the
    /// whole budget isn't kept.
    private func keep(_ key: Key, _ image: RenderedImage) {
        guard image.bytes <= budget, cache[key] == nil else { return }
        while bytes + image.bytes > budget, let old = tail { remove(old) }
        let e = Entry(key, image)
        cache[key] = e
        link(e)
        bytes += image.bytes
    }

    // MARK: Workers

    private func loop() {
        while true {
            cond.lock()
            while pending.isEmpty, !stopped, !parked { cond.wait() }
            if stopped || pending.isEmpty {
                alive -= 1
                cond.unlock()
                return
            }
            let (key, job) = pending.min { ($0.value.priority, $0.value.seq) < ($1.value.priority, $1.value.seq) }!
            pending[key] = nil
            let cancel = Cancel()
            running[key] = cancel
            cond.unlock()

            let state = signposter.beginInterval("tile", "page \(key.page) level \(key.level)")
            let image = job.work(cancel)
            signposter.endInterval("tile", state)

            cond.lock()
            running[key] = nil
            if let again = renewed.removeValue(forKey: key), cancel.isCancelled, !stopped { pending[key] = again }
            if let image, !cancel.isCancelled, !stopped {
                keep(key, image)
                ready.append((key, image))
                if !flushQueued {
                    flushQueued = true
                    DispatchQueue.main.async { MainActor.assumeIsolated { self.flush() } }
                }
            }
            cond.unlock()
        }
    }

    /// Hands what finished since the last flush to the owner, in one go.
    @MainActor private func flush() {
        cond.lock()
        let batch = ready
        ready = []
        flushQueued = false
        cond.unlock()
        if !batch.isEmpty { onReady?(batch) }
    }
}
