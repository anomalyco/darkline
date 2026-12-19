import SwiftUI
import UIKit

/// One iPad window's open documents, a tab each: the core's tablet tab model (`Tabs`) decides, and
/// this carries out what it says. A tab's document is its `ReaderSession`, and its pages are that
/// session's `ReaderController`, both kept while the tab is loaded, so a tab shown again is as it was,
/// at once: no reload, no blank frame. One document lives in one tab in the whole app; opening it
/// again brings its window forward. The phone has none (one document a window).
@MainActor
@Observable
final class WindowTabs {
    /// What the strip shows.
    private(set) var strip = Tabs.View(tabs: [], active: nil, closed: 0) {
        didSet {
            if count != strip.tabs.count { count = strip.tabs.count }
            if closedCount != strip.closed { closedCount = strip.closed }
        }
    }
    /// How many tabs, and closed ones, apart from the strip: what reads only these (the menu bar,
    /// the reader's bars) isn't redrawn as a tab is picked or its dot or speaker changes.
    private(set) var count = 0
    private(set) var closedCount = 0
    /// The loaded tabs' documents.
    private(set) var sessions: [UInt64: ReaderSession] = [:]
    /// The reader shows: Back with two or more tabs goes Home and keeps them.
    var shown = false {
        didSet { if shown != oldValue { ScreenOn.update() } }
    }
    /// The tab whose unsaved changes the close prompt asks about (Save, Don't Save, Cancel).
    private(set) var asking: UInt64?
    /// New tab's file picker (+, ⌘T).
    var picking = false
    /// A group the next document opened (Open in group) joins.
    var openGroup: UInt64?
    /// A tab whose document didn't open: why, in its place.
    private(set) var failures: [UInt64: WindowModel.Failure] = [:]

    /// The tabs as last saved: every tab's document (its recent entry), title and place, and the
    /// closed ones', newest last.
    private struct Saved: Decodable {
        struct Tab: Decodable {
            let id: UInt64
            let doc: String
            let title: String
            let camera: Tabs.Camera
            let edited: Bool
        }

        struct Closed: Decodable { let tab: Tab }

        var tabs: [Tab] = []
        var active: UInt64?
        var closed: [Closed] = []
    }

    @ObservationIgnored private var model = Tabs()
    @ObservationIgnored private var saved = Saved()
    @ObservationIgnored private var surfaces: [UInt64: ReaderController] = [:]
    /// The hidden tabs that keep their screen's tiles, the one hidden last first. Older ones keep the
    /// previews of the pages they showed (the right page at once, sharp a frame or two later): with
    /// every hidden tab's tiles kept, thirty tabs took 730 MB on the 13-inch iPad (Android keeps 3 too).
    @ObservationIgnored private var warm: [UInt64] = []
    private static let warmKept = 3
    /// A document just opened, for the Load its open causes.
    @ObservationIgnored private var opened: ReaderSession?
    /// Tabs whose document is opening (Load), and whether Don't Save came meanwhile.
    @ObservationIgnored private var loading: [UInt64: Bool] = [:]
    /// Tabs let go of while their document was opening: it closes as it comes (true: dropping its edits).
    @ObservationIgnored private var dropped: [UInt64: Bool] = [:]
    /// Save asked for a tab whose document is still opening: it saves once it's in.
    @ObservationIgnored private var saveOnLoad: UInt64?
    /// Saved from the close prompt, the signed-file alert first: the tab closes once it's read.
    @ObservationIgnored private var savedSigned: UInt64?
    /// The saved tabs not written with the window yet.
    @ObservationIgnored private var unwritten: Data?
    /// A tab picked in the strip: when, for the switch's perf line.
    @ObservationIgnored private var picked: (id: UInt64, at: CFTimeInterval)?
    @ObservationIgnored private var frameWatch: FirstFrame?
    @ObservationIgnored private nonisolated(unsafe) var observers: [NSObjectProtocol] = []

    /// Writes the saved tabs with the window (SceneStorage).
    @ObservationIgnored var persist: ((Data) -> Void)?
    /// Opens tab `id`'s document (its recent entry) at its place: `loaded` or `failed` follows.
    @ObservationIgnored var load: ((UInt64, UUID, Tabs.Camera) -> Void)?
    /// A tab's document let go of (Home's thumbnail drawn again, as it is now).
    @ObservationIgnored var released: ((ReaderSession) -> Void)?
    /// The window's scene, to bring it forward.
    @ObservationIgnored weak var scene: UIWindowScene?

    /// Every window's tabs, for the one tab a document lives in.
    private static let all = NSHashTable<WindowTabs>.weakObjects()
    /// A tab moving to a new window (Move to New Window), as it is: its live session (none if it
    /// wasn't loaded), title, place, whether it's edited and muted.
    struct Handover {
        let session: ReaderSession?
        let title: String
        let camera: Tabs.Camera
        let edited: Bool
        let muted: Bool
    }

    /// Tabs moving to a new window, by their document's recent entry.
    private static var handed: [UUID: Handover] = [:]

    init() {
        Self.all.add(self)
        let center = NotificationCenter.default
        observers = [
            // Background tabs let go of their render caches; the active one trims as it always has (ReaderController).
            center.addObserver(forName: UIApplication.didReceiveMemoryWarningNotification, object: nil, queue: .main) { [weak self] _ in
                MainActor.assumeIsolated { self?.send(.memory) }
            },
            // The system closed the window: its documents let go, never saved (their journals keep the edits).
            center.addObserver(forName: UIScene.didDisconnectNotification, object: nil, queue: .main) { [weak self] n in
                let gone = n.object.map { ObjectIdentifier($0 as AnyObject) }
                MainActor.assumeIsolated {
                    guard let self, let scene = self.scene, gone == ObjectIdentifier(scene) else { return }
                    self.leave()
                }
            },
        ]
    }

    deinit { observers.forEach(NotificationCenter.default.removeObserver) }

    /// The window's tabs as saved with it, none loaded.
    func restore(_ data: Data?) {
        model = Tabs(saved: data)
        guard let data else { return }
        read(data)
        strip = Tabs.View(tabs: saved.tabs.map { .init(id: $0.id, title: $0.title, edited: $0.edited, audio: nil) }, active: saved.active, closed: saved.closed.count)
    }

    var isEmpty: Bool { count == 0 }
    /// Two or more: the strip shows (with one, the reader is as it was before tabs).
    var stripShown: Bool { count >= 2 }
    var current: ReaderSession? { strip.active.flatMap { sessions[$0] } }
    var currentFailure: WindowModel.Failure? { strip.active.flatMap { failures[$0] } }
    var activeEntry: UUID? { strip.active.flatMap(entry) }
    /// Recently Closed (+'s touch and hold): their titles, newest first.
    var closedTitles: [String] { saved.closed.reversed().map(\.tab.title) }

    func title(_ id: UInt64) -> String { sessions[id]?.title ?? strip.tabs.first { $0.id == id }?.title ?? "" }
    private func entry(_ id: UInt64) -> UUID? { saved.tabs.first { $0.id == id }.flatMap { UUID(uuidString: $0.doc) } }
    private func tab(of entry: UUID) -> UInt64? { saved.tabs.first { $0.doc == entry.uuidString }?.id }

    /// The window and tab holding `entry`'s document, if one does.
    static func holding(_ entry: UUID) -> (tabs: WindowTabs, id: UInt64)? {
        all.allObjects.lazy.compactMap { t in t.tab(of: entry).map { (t, $0) } }.first
    }

    /// The document of every tab in the app's windows is kept in the recents (it's how a tab opens).
    static func holds(_ entry: UUID) -> Bool { holding(entry) != nil }

    /// A tab handed over by Move to New Window, for the window it opens in.
    static func take(_ entry: UUID) -> Handover? { handed.removeValue(forKey: entry) }

    // MARK: Events

    /// One event to the model, and what it says done, here and in the other windows a clip starting
    /// here silenced (one clip heard in the whole app: the core has paused them already).
    func send(_ event: Tabs.Event) {
        let reply = model.step(event)
        apply(reply.view, reply.effects)
        for o in reply.others {
            Self.all.allObjects.first { $0.model.window == o.window }?.apply(o.view, o.effects)
        }
    }

    private func apply(_ view: Tabs.View?, _ effects: [Tabs.Effect]) {
        if let view { strip = view }
        effects.forEach(perform)
        if strip.tabs.isEmpty {
            shown = false
            openGroup = nil
        }
    }

    /// A document just opened (from Home, Files, "Open in", the picker): a new tab after the
    /// active one, shown.
    func open(_ s: ReaderSession) {
        shown = true
        let group = openGroup
        openGroup = nil
        let before = Set(strip.tabs.map(\.id))
        opened = s
        send(.open(doc: s.entry.uuidString, title: s.name, camera: nil))
        if let group {
            let added = strip.tabs.first { !before.contains($0.id) }?.id ?? strip.active
            if let added { setGroup(added, group) }
        }
        // Its tab was here already (opened meanwhile): that one shows, and this goes.
        if let s = opened {
            opened = nil
            s.close()
        }
    }

    /// The window's tabs back (relaunched, or the system brought the window back): the reader, the
    /// active tab loaded; the others load as they're first shown.
    func start() {
        shown = true
        send(.start)
    }

    /// Tab `id` shows, its window brought forward.
    func reveal(_ id: UInt64) {
        if let s = scene?.session, scene?.activationState != .foregroundActive {
            UIApplication.shared.activateSceneSession(for: UISceneSessionActivationRequest(session: s))
        }
        shown = true
        send(.select(id))
    }

    func select(_ id: UInt64) {
        if id != strip.active { picked = (id, CACurrentMediaTime()) }
        send(.select(id))
    }

    func step(_ by: Int) { send(.step(by)) }
    func nth(_ n: Int) { send(.nth(n)) }
    func close(_ id: UInt64) { send(.close(id)) }
    func closeActive() { if let id = strip.active { close(id) } }
    func closeOthers(_ id: UInt64) { send(.closeOthers(id)) }
    func mute(_ id: UInt64, _ on: Bool) { send(.mute(id, on)) }

    func move(_ id: UInt64, to: Int) { send(.move(id, to: to)) }

    /// Switch the strip between the horizontal bar and the vertical rail, or change the rail.
    func setLayout(vertical: Bool? = nil, width: Double? = nil, pinned: Bool? = nil) {
        let l = strip.layout
        send(.layout(vertical: vertical ?? l.vertical, width: min(max(width ?? l.width, 180), 420), pinned: pinned ?? l.pinned))
    }

    /// The first colour no group uses, else the next in order.
    private func unusedColor() -> Int {
        let used = Set(strip.groups.map { (($0.color % 8) + 8) % 8 })
        let next = Int((strip.groups.map(\.id).max() ?? 0) % 8) + 1
        return (0..<8).first { !used.contains($0) } ?? next % 8
    }

    /// Open the document picker for a new tab, optionally in a group.
    func pickDocument(in group: UInt64? = nil) {
        openGroup = group
        picking = true
    }

    /// Put tab id in a new group, named as the new tab group and coloured the first unused colour.
    func newGroup(_ id: UInt64) {
        send(.newGroup(id, name: TabText.newTabGroup, color: unusedColor()))
    }

    /// Put tab id in group, or in none.
    func setGroup(_ id: UInt64, _ group: UInt64?) {
        if group == nil || strip.groups.contains(where: { $0.id == group }) { send(.setGroup(id, group: group)) }
    }

    func editGroup(_ id: UInt64, name: String? = nil, color: Int? = nil, collapsed: Bool? = nil) {
        guard let g = strip.groups.first(where: { $0.id == id }) else { return }
        send(.editGroup(id, name: name ?? g.name, color: min(max(color ?? g.color, 0), 7), collapsed: collapsed ?? g.collapsed))
    }

    func toggleGroup(_ id: UInt64) {
        guard let g = strip.groups.first(where: { $0.id == id }) else { return }
        editGroup(id, collapsed: !g.collapsed)
    }

    func ungroup(_ id: UInt64) { send(.ungroup(id)) }
    func closeGroup(_ id: UInt64) { send(.closeGroup(id)) }
    func moveGroup(_ id: UInt64, to: Int) { send(.moveGroup(id, to: max(to, 0))) }

    func reopen() { send(.reopen) }

    /// A Recently Closed row: the newest reopens where it was; an older one opens in a new tab, at
    /// its place.
    func reopen(_ index: Int) {
        guard index > 0 else { return reopen() }
        let c = saved.closed.reversed()[index].tab
        shown = true
        send(.open(doc: c.doc, title: c.title, camera: c.camera))
    }

    /// The close prompt answered.
    func answer(_ c: Tabs.Choice) {
        asking = nil
        send(.answer(c))
    }

    /// The signed-file alert after a Save read: its tab closes, if the close prompt saved it.
    func signedAlertRead() {
        guard let id = savedSigned else { return }
        savedSigned = nil
        send(.saved(id, ok: true))
    }

    /// The reader left with the system's Back (or its swipe): one clean tab closes; two or more go
    /// Home, kept (as does an edited one, whose Back asks first and never gets here).
    func left() {
        if strip.tabs.count >= 2 || strip.tabs.contains(where: \.edited) {
            leave()
        } else if let id = strip.active {
            close(id)
        }
    }

    /// Home, or the window closing: every document lets go, unsaved edits kept in their journals,
    /// the list kept for the next opening.
    func leave() {
        reportAll()
        send(.leave)
        write()
    }

    /// The app went to the background: what plays pauses, the places are saved. Nothing's written.
    func backgrounded() {
        reportAll()
        send(.background)
        write()
    }

    /// A tab's document renamed (Rename…): the tab takes its new name.
    func renamed(_ s: ReaderSession) {
        guard let id = sessions.first(where: { $0.value === s })?.key else { return }
        renamed(id, entry: s.entry, title: s.name)
    }

    func renamed(_ id: UInt64, entry: UUID, title: String) {
        send(.renamed(id, doc: entry.uuidString, title: title))
    }

    /// The tab showing `old` goes on with `new`, its file opened again in its place (reduced, or a copy
    /// put somewhere, which the tab then refers to): the old document lets go (unsaved edits stay in
    /// its journal), its pages made again for the new one.
    func replace(_ old: ReaderSession, with new: ReaderSession) {
        guard let id = sessions.first(where: { $0.value === old })?.key else { return open(new) }
        detachSession(id)
        old.close()
        released?(old)
        if new.entry != old.entry || new.name != old.name { renamed(id, entry: new.entry, title: new.name) }
        attach(new, id)
    }

    /// Move to New Window: tab `id` goes, as it is (its document, edits and place), into a new window.
    func moveToNewWindow(_ id: UInt64, open: (DocumentRef) -> Void) {
        guard let entry = entry(id), let tab = saved.tabs.first(where: { $0.id == id }) else { return }
        let camera = surfaces[id]?.camera ?? tab.camera
        let s = detachSession(id)
        s?.resume(at: camera)
        Self.handed[entry] = Handover(session: s, title: tab.title, camera: camera, edited: s?.editState.unsaved ?? tab.edited,
                                      muted: strip.tabs.first { $0.id == id }?.audio == .muted)
        // Out of this window as it is: nothing's released, saved or dropped.
        send(.detach(id))
        open(DocumentRef(entry: entry))
    }

    /// A tab moved here from another window: opened at its place, its live session taken over, then
    /// edited, muted and playing as it was.
    func adopt(_ h: Handover, entry: UUID) {
        shown = true
        opened = h.session
        send(.open(doc: entry.uuidString, title: h.title, camera: h.camera))
        opened = nil
        guard let id = tab(of: entry) else { return }
        send(.edited(id, h.edited))
        if h.muted { send(.mute(id, true)) }
        if let s = h.session, s.media.playing { send(.playing(id, true)) }
    }

    // MARK: Loading

    /// Tab `id`'s document opened (`load`).
    func loaded(_ s: ReaderSession, _ id: UInt64) {
        if let discard = dropped.removeValue(forKey: id) {
            s.discarding = discard
            return s.close()
        }
        guard loading.removeValue(forKey: id) != nil else { return s.close() }
        attach(s, id)
    }

    /// Tab `id`'s document didn't open: why, in its place (`f`), the tab kept. Its password not
    /// given: the tab goes, unless its document has journaled edits (it stays, to be opened again).
    func failed(_ id: UInt64, _ f: WindowModel.Failure?) {
        loading[id] = nil
        dropped[id] = nil
        if let f { return failures[id] = f }
        guard let entry = entry(id), Editing.kept(Editing.journal(for: entry.uuidString)).edits else { return send(.gone(id)) }
        failures[id] = WindowModel.Failure(name: title(id), reason: Strings.passwordProtected, kind: .noAccess, entry: entry)
    }

    /// The tab's pages: the ones kept since it was last shown, else new ones, kept.
    func surface(for s: ReaderSession) -> ReaderController {
        guard let id = sessions.first(where: { $0.value === s })?.key else { return ReaderController(session: s) }
        if let c = surfaces[id] { return c }
        let c = ReaderController(session: s)
        surfaces[id] = c
        return c
    }

    private func attach(_ s: ReaderSession, _ id: UInt64) {
        sessions[id] = s
        failures[id] = nil
        if strip.tabs.first(where: { $0.id == id })?.audio == .muted { s.media.setMuted(true) }
        s.onEdited = { [weak self] edited in self?.send(.edited(id, edited)) }
        s.onSettled = { [weak self] in self?.report(id) }
        s.onStepTab = { [weak self] by in self?.step(by) }
        s.media.onAudio = { [weak self] playing, muted in
            self?.send(.playing(id, playing))
            self?.send(.mute(id, muted))
        }
        send(.loaded(id))
        if s.editState.unsaved { send(.edited(id, true)) }
        // What the loaded tabs cost, once this one's first page is in (a perf line).
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self, self.sessions[id] != nil else { return }
            Perf.memory("tabs-\(self.sessions.count)")
        }
        if saveOnLoad == id {
            saveOnLoad = nil
            save(s, id)
        }
    }

    // MARK: Effects

    private func perform(_ effect: Tabs.Effect) {
        switch effect {
        case let .load(id, doc, camera):
            if let s = opened, s.entry.uuidString == doc {
                opened = nil
                attach(s, id)
            } else if let entry = UUID(uuidString: doc) {
                loading[id] = false
                load?(id, entry, camera)
            }
        case let .show(id):
            if let p = picked, p.id == id {
                picked = nil
                watchFirstFrame(id, since: p.at, warm: warm.contains(id))
            }
            warm.removeAll { $0 == id }
            sessions[id]?.store.unpark()
            surfaces[id]?.hiddenTab = false
        case let .hide(id):
            guard let s = sessions[id] else { return }
            report(id)
            // Off screen its video pauses; a sound plays on (the desktop's rule).
            if s.media.clip?.isVideo == true { s.media.pause() }
            // What's on screen stays, for showing it again at once; the rest goes.
            surfaces[id]?.hiddenTab = true
            surfaces[id]?.trim(core: false)
            // Its render workers end once they're done (they start again as it's shown): thirty tabs
            // held 102 threads, most of them idle.
            s.store.park()
            warm.removeAll { $0 == id }
            warm.insert(id, at: 0)
            for cold in warm.dropFirst(Self.warmKept) { surfaces[cold]?.trimHidden() }
            warm = Array(warm.prefix(Self.warmKept))
        case let .ask(id):
            // After the alert answered before it has gone (one at a time: Close Other Tabs).
            Task { @MainActor in self.asking = id }
        case let .save(id):
            if let s = sessions[id] { save(s, id) } else { saveOnLoad = id }
        case let .discard(id):
            if let s = sessions[id] { s.discarding = true } else if loading[id] != nil { loading[id] = true }
        case let .release(id):
            release(id)
        case let .pause(id):
            sessions[id]?.media.pause()
        case let .mute(id, muted):
            sessions[id]?.media.setMuted(muted)
        case let .trim(id):
            warm.removeAll { $0 == id }
            surfaces[id]?.trimHidden()
        case .persist:
            guard let data = model.saved else { return }
            read(data)
            // Written with the window a moment later, once (a page settling persists its place; the
            // write re-evaluates the window's views), and at once when the app or the reader is left.
            if unwritten == nil { DispatchQueue.main.asyncAfter(deadline: .now() + 0.5) { [weak self] in self?.write() } }
            unwritten = data
        }
    }

    private func save(_ s: ReaderSession, _ id: UInt64) {
        s.saveNow { [weak self, weak s] ok in
            guard let self else { return }
            if ok, s?.keptText == true { self.savedSigned = id } else { self.send(.saved(id, ok: ok)) }
        }
    }

    private func release(_ id: UInt64) {
        if let discard = loading.removeValue(forKey: id) { dropped[id] = discard }
        failures[id] = nil
        if saveOnLoad == id { saveOnLoad = nil }
        guard let s = detachSession(id) else { return }
        s.close()
        released?(s)
    }

    /// Tab `id`'s session out of this window, not closed (it's closed, replaced or moving on).
    @discardableResult private func detachSession(_ id: UInt64) -> ReaderSession? {
        warm.removeAll { $0 == id }
        surfaces[id] = nil
        guard let s = sessions.removeValue(forKey: id) else { return nil }
        s.onEdited = nil
        s.onSettled = nil
        s.onStepTab = nil
        s.media.onAudio = nil
        return s
    }

    private func write() {
        guard let data = unwritten else { return }
        unwritten = nil
        persist?(data)
    }

    private func read(_ data: Data) {
        if let s = try? JSONDecoder().decode(Saved.self, from: data) { saved = s }
    }

    /// Where tab `id`'s pages are, saved with the tabs.
    private func report(_ id: UInt64) {
        guard let c = surfaces[id]?.camera else { return }
        send(.camera(id, c))
    }

    private func reportAll() { surfaces.keys.sorted().forEach(report) }

    /// Tap to the first frame showing tab `id`'s page (every page in view drawn), a perf line.
    private func watchFirstFrame(_ id: UInt64, since: CFTimeInterval, warm: Bool) {
        let n = strip.tabs.count, kept = surfaces[id] != nil
        var blank = 0
        frameWatch = FirstFrame { [weak self] target in
            guard let self, let c = self.surfaces[id], c.viewIfLoaded?.window != nil else { return false }
            guard c.drawn else {
                blank += 1
                return false
            }
            Perf.report("tab-switch ms=\(String(format: "%.1f", (target - since) * 1000)) tabs=\(n) kept=\(kept ? 1 : 0) warm=\(warm ? 1 : 0) blank-frames=\(blank)")
            self.frameWatch = nil
            return true
        }
    }
}

/// Calls `check` each frame with the time it shows, until it says it's done (at most two seconds).
@MainActor
private final class FirstFrame: NSObject {
    private var link: CADisplayLink?
    private let started = CACurrentMediaTime()
    private let check: (CFTimeInterval) -> Bool

    init(_ check: @escaping (CFTimeInterval) -> Bool) {
        self.check = check
        super.init()
        let l = CADisplayLink(target: self, selector: #selector(frame(_:)))
        l.add(to: .main, forMode: .common)
        link = l
    }

    @objc private func frame(_ l: CADisplayLink) {
        if check(l.targetTimestamp) || CACurrentMediaTime() - started > 2 {
            l.invalidate()
            link = nil
        }
    }
}
