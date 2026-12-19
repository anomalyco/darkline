import Foundation
import ReaderFFI

/// One iPad window's tabs: the core's tablet tab model (reader_tabs_*). Send an event, carry out
/// its effects in order, redraw the strip when the reply has a view, and save `saved` after a
/// `.persist`. Used from one thread at a time (the main actor).
final class Tabs {
    struct Camera: Codable, Equatable, Sendable {
        var page: UInt32
        /// How far down the page, 0..1.
        var offset: Float
        /// 1 = fit.
        var zoom: Float
    }

    enum Choice: String, Codable, Sendable {
        case save, dontSave = "dont_save", cancel
    }

    enum Event: Encodable, Sendable {
        case start
        case open(doc: String, title: String, camera: Camera? = nil)
        case select(UInt64)
        /// +1 next, -1 previous, wrapping.
        case step(Int)
        /// 0-based; 8 and up: the last tab.
        case nth(Int)
        case close(UInt64)
        case closeOthers(UInt64)
        case answer(Choice)
        case saved(UInt64, ok: Bool)
        case move(UInt64, to: Int)
        /// The tab and its live session move to another window (Move to New Window): nothing is
        /// released; the other window opens it with its camera, then `.edited`.
        case detach(UInt64)
        /// The tab's document moved to another reference (Rename, Save As).
        case renamed(UInt64, doc: String, title: String)
        case reopen
        case camera(UInt64, Camera)
        case edited(UInt64, Bool)
        case loaded(UInt64)
        /// The document can't be opened and has no journal.
        case gone(UInt64)
        case playing(UInt64, Bool)
        case mute(UInt64, Bool)
        /// A clip started in another window (its reply's `others` says so already: rarely sent).
        case silence
        case background, memory, leave
        /// Put tab id in a new group named and coloured by the app.
        case newGroup(UInt64, name: String, color: Int)
        /// Put tab id in an existing group, or take it out with nil.
        case setGroup(UInt64, group: UInt64?)
        case editGroup(UInt64, name: String, color: Int, collapsed: Bool)
        /// Remove the group, leaving its tabs open and ungrouped.
        case ungroup(UInt64)
        /// Close the group's tabs, asking about each edited one.
        case closeGroup(UInt64)
        /// Move the group's range so its first tab is at 0-based tab index to.
        case moveGroup(UInt64, to: Int)
        case layout(vertical: Bool, width: Double, pinned: Bool)

        private enum Key: String, CodingKey {
            case type, doc, title, camera, id, group, by, n, choice, ok, to, edited, playing, muted
            case name, color, collapsed, vertical, width, pinned
        }

        func encode(to encoder: Encoder) throws {
            var c = encoder.container(keyedBy: Key.self)
            func type(_ t: String, _ id: UInt64? = nil) throws {
                try c.encode(t, forKey: .type)
                if let id { try c.encode(id, forKey: .id) }
            }
            switch self {
            case .start: try type("start")
            case let .open(doc, title, camera):
                try type("open")
                try c.encode(doc, forKey: .doc)
                try c.encode(title, forKey: .title)
                try c.encodeIfPresent(camera, forKey: .camera)
            case let .select(id): try type("select", id)
            case let .step(by): try type("step"); try c.encode(by, forKey: .by)
            case let .nth(n): try type("nth"); try c.encode(max(n, 0), forKey: .n)
            case let .close(id): try type("close", id)
            case let .closeOthers(id): try type("close_others", id)
            case let .answer(choice): try type("answer"); try c.encode(choice, forKey: .choice)
            case let .saved(id, ok): try type("saved", id); try c.encode(ok, forKey: .ok)
            case let .move(id, to): try type("move", id); try c.encode(max(to, 0), forKey: .to)
            case let .detach(id): try type("detach", id)
            case let .renamed(id, doc, title):
                try type("renamed", id)
                try c.encode(doc, forKey: .doc)
                try c.encode(title, forKey: .title)
            case .reopen: try type("reopen")
            case let .camera(id, camera): try type("camera", id); try c.encode(camera, forKey: .camera)
            case let .edited(id, edited): try type("edited", id); try c.encode(edited, forKey: .edited)
            case let .loaded(id): try type("loaded", id)
            case let .gone(id): try type("gone", id)
            case let .playing(id, playing): try type("playing", id); try c.encode(playing, forKey: .playing)
            case let .mute(id, muted): try type("mute", id); try c.encode(muted, forKey: .muted)
            case .silence: try type("silence")
            case .background: try type("background")
            case .memory: try type("memory")
            case .leave: try type("leave")
            case let .newGroup(id, name, color):
                try type("new_group", id)
                try c.encode(name, forKey: .name)
                try c.encode(color, forKey: .color)
            case let .setGroup(id, group):
                try type("set_group", id)
                if let group { try c.encode(group, forKey: .group) } else { try c.encodeNil(forKey: .group) }
            case let .editGroup(group, name, color, collapsed):
                try c.encode("edit_group", forKey: .type)
                try c.encode(group, forKey: .group)
                try c.encode(name, forKey: .name)
                try c.encode(color, forKey: .color)
                try c.encode(collapsed, forKey: .collapsed)
            case let .ungroup(group):
                try c.encode("ungroup", forKey: .type)
                try c.encode(group, forKey: .group)
            case let .closeGroup(group):
                try c.encode("close_group", forKey: .type)
                try c.encode(group, forKey: .group)
            case let .moveGroup(group, to):
                try c.encode("move_group", forKey: .type)
                try c.encode(group, forKey: .group)
                try c.encode(max(to, 0), forKey: .to)
            case let .layout(vertical, width, pinned):
                try c.encode("layout", forKey: .type)
                try c.encode(vertical, forKey: .vertical)
                try c.encode(width, forKey: .width)
                try c.encode(pinned, forKey: .pinned)
            }
        }
    }

    enum Effect: Decodable, Equatable, Sendable {
        /// Open the document and its edit session at `camera`, recovering its journal.
        case load(UInt64, doc: String, camera: Camera)
        case show(UInt64)
        /// Off screen: its videos pause, its sounds keep playing.
        case hide(UInt64)
        /// Save / Don't Save / Cancel; answer with `.answer`.
        case ask(UInt64)
        /// Write the file, then send `.saved`. The only effect that writes it.
        case save(UInt64)
        /// Drop the unsaved edits and the journal.
        case discard(UInt64)
        /// End the edit session (the journal keeps unsaved edits) and close the document.
        case release(UInt64)
        case pause(UInt64)
        case mute(UInt64, Bool)
        /// Drop render caches, never the edit session.
        case trim(UInt64)
        case persist

        private enum Key: String, CodingKey { case type, id, doc, camera, muted }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Key.self)
            let type = try c.decode(String.self, forKey: .type)
            if type == "persist" {
                self = .persist
                return
            }
            let id = try c.decode(UInt64.self, forKey: .id)
            switch type {
            case "load": self = try .load(id, doc: c.decode(String.self, forKey: .doc), camera: c.decode(Camera.self, forKey: .camera))
            case "show": self = .show(id)
            case "hide": self = .hide(id)
            case "ask": self = .ask(id)
            case "save": self = .save(id)
            case "discard": self = .discard(id)
            case "release": self = .release(id)
            case "pause": self = .pause(id)
            case "mute": self = try .mute(id, c.decode(Bool.self, forKey: .muted))
            case "trim": self = .trim(id)
            default: throw DecodingError.dataCorruptedError(forKey: .type, in: c, debugDescription: "effect \(type)")
            }
        }
    }

    /// What the strip shows.
    struct View: Decodable, Equatable, Sendable {
        enum Audio: String, Decodable, Sendable { case playing, muted }

        struct Tab: Decodable, Equatable, Sendable, Identifiable {
            let id: UInt64
            let title: String
            let edited: Bool
            /// The speaker: nil shows none.
            let audio: Audio?
            /// The tab group it belongs to, if any.
            let group: UInt64?

            init(id: UInt64, title: String, edited: Bool, audio: Audio?, group: UInt64? = nil) {
                (self.id, self.title, self.edited, self.audio, self.group) = (id, title, edited, audio, group)
            }

            private enum Key: String, CodingKey { case id, title, edited, audio, group }

            init(from decoder: Decoder) throws {
                let c = try decoder.container(keyedBy: Key.self)
                id = try c.decode(UInt64.self, forKey: .id)
                title = try c.decode(String.self, forKey: .title)
                edited = try c.decode(Bool.self, forKey: .edited)
                audio = try c.decodeIfPresent(Audio.self, forKey: .audio)
                group = try c.decodeIfPresent(UInt64.self, forKey: .group)
            }
        }

        /// A named, coloured range of tabs in the strip.
        struct Group: Decodable, Equatable, Sendable, Identifiable {
            let id: UInt64
            let name: String
            /// Index into the group colour palette, 0..7.
            let color: Int
            let collapsed: Bool
        }

        /// The strip's orientation and, for the vertical rail, its width and whether it's pinned open.
        struct Layout: Decodable, Equatable, Sendable {
            let vertical: Bool
            let width: Double
            let pinned: Bool

            init(vertical: Bool = false, width: Double = 240, pinned: Bool = true) {
                (self.vertical, self.width, self.pinned) = (vertical, width, pinned)
            }

            private enum Key: String, CodingKey { case vertical, width, pinned }

            init(from decoder: Decoder) throws {
                let c = try decoder.container(keyedBy: Key.self)
                vertical = try c.decodeIfPresent(Bool.self, forKey: .vertical) ?? false
                width = try c.decodeIfPresent(Double.self, forKey: .width) ?? 240
                pinned = try c.decodeIfPresent(Bool.self, forKey: .pinned) ?? true
            }
        }

        let tabs: [Tab]
        let active: UInt64?
        /// Recently Closed's count.
        let closed: Int
        let groups: [Group]
        let layout: Layout

        init(tabs: [Tab], active: UInt64?, closed: Int, groups: [Group] = [], layout: Layout = Layout()) {
            (self.tabs, self.active, self.closed, self.groups, self.layout) = (tabs, active, closed, groups, layout)
        }

        private enum Key: String, CodingKey { case tabs, active, closed, groups, layout }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Key.self)
            tabs = try c.decode([Tab].self, forKey: .tabs)
            active = try c.decodeIfPresent(UInt64.self, forKey: .active)
            closed = try c.decode(Int.self, forKey: .closed)
            groups = try c.decodeIfPresent([Group].self, forKey: .groups) ?? []
            layout = try c.decodeIfPresent(Layout.self, forKey: .layout) ?? Layout()
        }
    }

    struct Reply: Decodable, Sendable {
        let effects: [Effect]
        /// Nil when nothing the strip shows changed.
        let view: View?
        /// Other windows a clip starting here paused (one clip heard in the app): hand each its
        /// effects and view; `window` is theirs.
        let others: [Other]

        struct Other: Decodable, Sendable {
            let window: UInt64
            let effects: [Effect]
            let view: View?
        }

        private enum Key: String, CodingKey { case effects, view, others }

        init(effects: [Effect] = [], view: View? = nil, others: [Other] = []) {
            (self.effects, self.view, self.others) = (effects, view, others)
        }

        init(from decoder: Decoder) throws {
            let c = try decoder.container(keyedBy: Key.self)
            effects = try c.decode([Effect].self, forKey: .effects)
            view = try c.decodeIfPresent(View.self, forKey: .view)
            others = try c.decodeIfPresent([Other].self, forKey: .others) ?? []
        }
    }

    private let handle: OpaquePointer

    /// From what `saved` gave (nil: no tabs). Saved data that doesn't read starts with none.
    init(saved: Data? = nil) {
        var h: OpaquePointer?
        let s = (saved ?? Data()).withUnsafeBytes { reader_tabs_new($0.bindMemory(to: UInt8.self).baseAddress, $0.count, &h) }
        guard s == READER_STATUS_OK, let h else { fatalError("reader_tabs_new: \(s)") }
        handle = h
    }

    deinit { reader_tabs_free(handle) }

    /// This window's id, as other windows' replies name it in `others`.
    var window: UInt64 { reader_tabs_window(handle) }

    /// One event's effects and, when it changed, the strip. An event the core refuses does nothing.
    func step(_ event: Event) -> Reply {
        guard let json = try? JSONEncoder().encode(event) else { return Reply() }
        var out: OpaquePointer?
        let s = json.withUnsafeBytes { reader_tabs_step(handle, $0.bindMemory(to: UInt8.self).baseAddress, $0.count, &out) }
        guard s == READER_STATUS_OK, let reply = Self.data(out).flatMap({ try? JSONDecoder().decode(Reply.self, from: $0) }) else {
            return Reply()
        }
        return reply
    }

    /// The tabs to save (SceneStorage), after a `.persist`.
    var saved: Data? {
        var out: OpaquePointer?
        guard reader_tabs_saved(handle, &out) == READER_STATUS_OK else { return nil }
        return Self.data(out)
    }

    /// A ReaderString's bytes, copied, and the string freed.
    private static func data(_ s: OpaquePointer?) -> Data? {
        guard let s else { return nil }
        defer { reader_string_free(s) }
        var len = 0
        guard let bytes = reader_string_utf8(s, &len) else { return nil }
        return Data(bytes: bytes, count: len)
    }
}