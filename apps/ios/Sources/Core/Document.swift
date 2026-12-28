import CoreGraphics
import Foundation
import ReaderFFI
import Synchronization

/// One open document from the Rust core, through its C interface. Every call may come from any
/// thread: rendering, text and search run off the main thread. Geometry is in page points, the
/// origin at the page's top left, y down, with the page's rotation applied.
protocol PdfDocument: AnyObject, Sendable {
    var pageCount: Int { get }
    /// Each page's size in points, as shown: a long document's may be the quick layout's (the
    /// first page's for most) until `exactPageSizes` has read them all.
    var pageSizes: [CGSize] { get }
    /// Every page's size read exactly, when `pageSizes` wasn't (nil when it was); slow for a long
    /// document: off the main thread.
    func exactPageSizes() -> [CGSize]?
    var title: String? { get }
    /// How the file asks to be laid out side by side (its `/PageLayout` and `/Direction`).
    var layoutHints: LayoutHints { get }
    /// Whether the document is a PDF.
    var isPdf: Bool { get }
    /// Whether the document can be edited, annotated or signed.
    var isEditable: Bool { get }
    /// Whether the document can be converted to an editable PDF copy.
    var canConvertToPdf: Bool { get }
    /// The core's capability bits (`READER_CAP_*`).
    var capabilities: UInt64 { get }
    /// The document's format as its reader names it ("PDF", "EPUB", …).
    var formatName: String { get }
    /// The part `rect` (pixels) of page `page` drawn at `scale` pixels a point, with its
    /// annotations or (a form field's box under its text typed in place) without; nil when
    /// cancelled or failed.
    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, annotations: Bool, theme: PageTheme) -> RenderedImage?
    /// As `render` with annotations, the one at place `hiding` of the page's `/Annots` left out:
    /// the page under a text box typed in place.
    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, hiding: Int, theme: PageTheme) -> RenderedImage?
    func outline() -> [OutlineItem]
    func links(page: Int) -> [PageLink]
    func text(page: Int) -> PageText
    /// A new, empty selection of the document's text.
    func makeSelection() -> TextSelection?
    /// Page `page`'s notes (sticky notes, and markups with a comment), in reading order.
    func notes(page: Int, also: Int?) -> [PageNote]
    /// Where page `page`'s note markers go, never over text (`reader_document_note_markers`).
    func noteMarkers(page: Int, zoom: CGFloat, room: CGFloat, sizes: NoteSizes) -> [NoteMarker]
    /// Calls `found` (on the calling thread) with the pages that have matches, in page order, a
    /// batch at a time (the pages searched since the last).
    func search(_ query: String, cancel: Cancel, found: ([SearchPage]) -> Void)
    /// Page `page`'s 3D annotations (`/Subtype /3D`), in `/Annots` order: dictionaries only, no
    /// model decoded, cheap enough to ask while scrolling.
    func models3D(page: Int) -> [Model3DInfo]
    /// Decode the 3D model at place `annotIndex` of `page` into a scene. Off the main thread: a
    /// large model is tens of milliseconds.
    func openScene3D(page: Int, annotIndex: Int, cancel: Cancel) throws -> Scene3D
    /// Whether the document declares layers the panel can show.
    var hasLayers: Bool { get }
    /// Whether the document contains any playable audio or video (computed once at open; O(1)).
    var hasMedia: Bool { get }
    /// Bumped on every change to the layer state: tiles of another generation are stale.
    var layerGeneration: UInt64 { get }
    /// The layers panel's rows and state, when the document has any.
    func layers() -> LayerSnapshot?
    /// Turn a layer on or off from the panel: a `/Locked` group doesn't move.
    func setLayerVisible(id: UInt64, visible: Bool) -> LayerToggleResult
    /// Back to the document's default layer configuration.
    func resetLayers() -> Bool
    /// Run a `SetOCGState` action written as JSON, as a link or an outline item carries it: whether
    /// any layer's visibility changed.
    func applySetOcgState(json: String) -> Bool
    /// Whether the catalog asks to open in presentation mode (`/PageMode /FullScreen`).
    var isFullScreen: Bool { get }
    /// Page `page`'s `/Trans` and `/Dur` (nil when the core can't read it), and the remote
    /// destination a `/GoToR` link names resolved against this document.
    func pagePresentation(page: Int) -> PagePresentation?
    func resolveRemoteDest(page: Int, top: CGFloat?, destName: String?) -> (page: Int, top: CGFloat?)?
}

/// A page's `/Trans`, normalized: its style (a `READER_TRANS_*` code), the effect's seconds (0
/// for a cut), `/Dm`, `/M`, `/Di` in degrees (or -1 for `/None`), `/SS` and `/B`.
struct PageTransition: Sendable, Equatable {
    var style: UInt32
    var duration: Float
    var dimension: UInt32
    var motion: UInt32
    var direction: Int32
    var scale: Float
    var opaque: Bool
}

/// A page's `/Trans` and `/Dur` (seconds; nil: no auto-advance).
struct PagePresentation: Sendable, Equatable {
    var transition: PageTransition?
    var duration: Float?
}

/// One page layer of a `TransitionFrame`: `source` is `READER_LAYER_OLD` or `_NEW`, `rect` and
/// `clips` are stage space (points, origin top-left), and `mask` is a `READER_TRANS_MASK_*`.
struct TransitionLayer: Sendable {
    var present: Bool
    var source: UInt32
    var rect: CGRect
    var offset: CGPoint
    var scale: CGFloat
    var opacity: CGFloat
    var mask: UInt32
    /// Clips in use (0..=16); `clips` keeps the record's 16.
    var clipCount: Int
    var clips: [CGRect]
}

/// The frame at one progress: the layers to paint in order (the new page over the old one) and
/// whether the transition is over.
struct TransitionFrame: Sendable {
    var layers: [TransitionLayer]
    var progress: Float
    var done: Bool
}

/// A transition fixed for one page pair and stage: immutable once made, sampled per frame, and
/// freed when it goes out of scope (`reader_transition_plan_free`).
final class TransitionPlan: @unchecked Sendable {
    private let plan: OpaquePointer
    /// Milliseconds until the transition is done (0 for a cut).
    let durationMs: UInt64
    /// Whether it reveals through a mask (Dissolve, Glitter, the diagonal Wipe).
    let hasMask: Bool

    /// A plan from a page's `/Trans` (`reduceMotion`: the platform's Reduce Motion preference),
    /// for the pair `fromPage` to `toPage` on a `stage` with the pages at `oldRect` and `newRect`.
    init?(presentation: PagePresentation, reducedMotion: Bool, fromPage: Int, toPage: Int, stage: CGSize, oldRect: CGRect, newRect: CGRect) {
        var spec = ReaderPagePresentation()
        if let t = presentation.transition {
            spec.has_transition = 1
            spec.style = t.style
            spec.duration = t.duration
            spec.dimension = t.dimension
            spec.motion = t.motion
            spec.direction = t.direction
            spec.scale = t.scale
            spec.opaque = t.opaque ? 1 : 0
        }
        if let d = presentation.duration {
            spec.has_duration = 1
            spec.page_duration = d
        }
        let r = { (c: CGRect) in ReaderRect(x0: Float(c.minX), y0: Float(c.minY), x1: Float(c.maxX), y1: Float(c.maxY)) }
        var p: OpaquePointer?
        let status = reader_transition_plan_new(&spec, reducedMotion ? 1 : 0, UInt32(max(fromPage, 0)), UInt32(max(toPage, 0)),
                                                Float(stage.width), Float(stage.height), r(oldRect), r(newRect), &p)
        guard status == READER_STATUS_OK, let p else { return nil }
        plan = p
        durationMs = reader_transition_plan_duration_ms(p)
        hasMask = reader_transition_plan_has_mask(p) != 0
    }

    deinit { reader_transition_plan_free(plan) }

    /// The frame at progress `t` (0..=1), or nil when the core fails.
    func sample(_ t: Float) -> TransitionFrame? {
        var f = ReaderTransitionFrame()
        guard reader_transition_plan_sample(plan, t, &f) == READER_STATUS_OK else { return nil }
        return TransitionFrame(layers: [Self.layer(f.layers.0), Self.layer(f.layers.1)], progress: f.progress, done: f.done != 0)
    }

    /// Copy the cells the mask reveals in `(prevT, nextT]` from `newPixels` into `dst` (RGBA8,
    /// `width` x `height`): the CPU fallback, cost proportional to the cells that changed.
    func applyMaskDelta(dst: UnsafeMutablePointer<UInt8>, newPixels: UnsafePointer<UInt8>, width: Int, height: Int, prevT: Float, nextT: Float) -> Bool {
        guard width > 0, height > 0 else { return false }
        return reader_transition_plan_apply_mask_delta(plan, dst, newPixels, width * height * 4, UInt32(width), UInt32(height), prevT, nextT) == READER_STATUS_OK
    }

    private static func layer(_ l: ReaderTransitionLayer) -> TransitionLayer {
        var raw = l.clips
        let rects: [ReaderRect] = withUnsafePointer(to: &raw) { p in
            p.withMemoryRebound(to: ReaderRect.self, capacity: 16) { Array(UnsafeBufferPointer(start: $0, count: 16)) }
        }
        let clips = rects.map { CGRect(x: CGFloat($0.x0), y: CGFloat($0.y0), width: CGFloat($0.x1 - $0.x0), height: CGFloat($0.y1 - $0.y0)) }
        return TransitionLayer(present: l.present != 0, source: l.source,
                               rect: CGRect(x: CGFloat(l.x), y: CGFloat(l.y), width: CGFloat(l.w), height: CGFloat(l.h)),
                               offset: CGPoint(x: CGFloat(l.offset_x), y: CGFloat(l.offset_y)),
                               scale: CGFloat(l.scale), opacity: CGFloat(l.opacity), mask: l.mask, clipCount: Int(l.clip_count), clips: clips)
    }
}

/// A viewer command (`/S /Named`): its `READER_NAMED_*` code and its `/N` name as the file writes it.
struct NamedAction: Sendable, Equatable {
    var code: UInt32
    var name: String

    /// The page it turns to from `current` in a document of `count` pages, or nil when it doesn't turn.
    func targetPage(current: Int, count: Int) -> Int? {
        switch code {
        case UInt32(READER_NAMED_NEXT_PAGE): return current + 1 < count ? current + 1 : nil
        case UInt32(READER_NAMED_PREV_PAGE): return current > 0 ? current - 1 : nil
        case UInt32(READER_NAMED_FIRST_PAGE): return count > 0 && current > 0 ? 0 : nil
        case UInt32(READER_NAMED_LAST_PAGE): return count > 0 && current < count - 1 ? count - 1 : nil
        default: return nil
        }
    }
}

/// What a `/GoToR` link names: another file (`file`, its display name, and `hint`, a relative path
/// for a sandboxed platform or "" for an absolute one), whether the name may be used at all
/// (`blocked`: a URL, a device path, a name that isn't a PDF…, refused on the name alone), whether it
/// opens in a new window, and the destination in it: `destName` (resolved with
/// `resolveRemoteDest`) or `destPage` (0-based, nil when it names none) and `destTop`.
struct RemoteDestination: Sendable, Equatable {
    var file: String
    var hint: String
    var blocked: Bool
    var newWindow: Bool
    var destName: String?
    var destPage: Int?
    var destTop: CGFloat?
}

/// How a file asks its spreads to be paired: two pages side by side, the first alone (a book's
/// cover), read right to left.
struct LayoutHints: Equatable, Sendable {
    var twoPages = false
    var coverAlone = false
    var rightToLeft = false
}

/// A render: its pixels, or the one colour of a tile that's all one colour (blank paper, a
/// margin), which shows as a layer's background with no pixels kept. Immutable once made.
struct RenderedImage: @unchecked Sendable {
    let image: CGImage?
    let solid: CGColor?
    var bytes: Int { image.map { $0.bytesPerRow * $0.height } ?? 64 }
}

/// Stops a render or a search: set from any thread, read by the work (and by the core, which stops
/// at its next check).
final class Cancel: @unchecked Sendable {
    private let flag = Atomic<Bool>(false)
    let handle: OpaquePointer = reader_cancel_new()
    deinit { reader_cancel_free(handle) }
    func cancel() {
        flag.store(true, ordering: .relaxed)
        reader_cancel_cancel(handle)
    }
    var isCancelled: Bool { flag.load(ordering: .relaxed) }
}

extension PdfDocument {
    /// A PDF (every implementation but the core's).
    var isPdf: Bool { true }
    var isEditable: Bool { true }
    var canConvertToPdf: Bool { false }
    var capabilities: UInt64 { UInt64(READER_CAP_EDITABLE) }
    var formatName: String { "PDF" }

    func notes(page: Int) -> [PageNote] { notes(page: page, also: nil) }

    /// A document without 3D annotations (every implementation but the core's).
    func models3D(page: Int) -> [Model3DInfo] { [] }

    func openScene3D(page: Int, annotIndex: Int, cancel: Cancel) throws -> Scene3D {
        throw FfiError(READER_STATUS_UNSUPPORTED)
    }

    /// A document without layers (every implementation but the core's).
    var hasLayers: Bool { false }
    var hasMedia: Bool { false }
    var layerGeneration: UInt64 { 0 }
    func layers() -> LayerSnapshot? { nil }
    func setLayerVisible(id: UInt64, visible: Bool) -> LayerToggleResult { .notFound }
    func resetLayers() -> Bool { false }
    func applySetOcgState(json: String) -> Bool { false }

    /// A document without a presentation (every implementation but the core's).
    var isFullScreen: Bool { false }
    func pagePresentation(page: Int) -> PagePresentation? { nil }
    func resolveRemoteDest(page: Int, top: CGFloat?, destName: String?) -> (page: Int, top: CGFloat?)? { nil }

    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, theme: PageTheme = .original) -> RenderedImage? {
        render(page: page, scale: scale, rect: rect, cancel: cancel, annotations: true, theme: theme)
    }
}

enum Destination: Sendable, Equatable {
    /// A page, and the point at its top (page points) when the link names one.
    case page(Int, CGPoint?)
    case url(URL)
    /// A `GoTo3DView` link: the annotation at place `annot` of `page` and the view to apply
    /// (`kind` is READER_LINK_3D_VIEW_*, with `index` for INDEX or `name` for NAME).
    case model(page: Int, annot: Int, view: Model3DLink)
    /// A viewer command (`/S /Named`): page navigation, Print, Back or Forward, or a name this
    /// build doesn't do.
    case named(NamedAction)
    /// A place in another file (`/S /GoToR`): never opened by the core, and only by the reader
    /// once its name is allowed and the destination resolved against the target document.
    case remote(RemoteDestination)
    /// A URI the app doesn't open: a tap says why in the pill, never silently nothing.
    case disallowedUri(String)
    /// A `/S /SubmitForm` action: classified and refused, never sent here.
    case submit(SubmitAction)
    /// A `/S /Launch` action's file or command: data, never run.
    case launch(String)
}

/// A form-submit action as the core carries it: its URL, fields, Table 237 flags, the host the
/// resolver sees, and why it is refused (nil: a public https host).
struct SubmitAction: Sendable, Equatable {
    let url: String
    let fields: [String]
    let flags: UInt32
    let host: String
    let refusal: SubmitRefusal?

    init?(json: String) {
        guard let data = json.data(using: .utf8),
              let o = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
              let url = o["url"] as? String else { return nil }
        self.url = url
        self.fields = o["fields"] as? [String] ?? []
        self.flags = (o["flags"] as? NSNumber)?.uint32Value ?? 0
        self.host = o["display_host"] as? String ?? ""
        self.refusal = SubmitRefusal(wire: o["refused"] as? String)
    }

    init(url: String, fields: [String], flags: UInt32, host: String, refusal: SubmitRefusal?) {
        self.url = url
        self.fields = fields
        self.flags = flags
        self.host = host
        self.refusal = refusal
    }
}

/// Why a submit is refused, as `reader.js/1` and the link JSON spell it.
enum SubmitRefusal: String, Sendable {
    case http
    case privateAddress = "private"
    case scheme

    init?(wire: String?) {
        guard let wire else { return nil }
        self.init(rawValue: wire)
    }
}

/// The view a model link selects (a `GoTo3DView` action's `/V`).
struct Model3DLink: Sendable, Equatable {
    var kind: UInt32
    var index: Int
    var name: String?
}

/// The links this app opens, the desktop's rule (apps/desktop/src/open_url.rs; the security
/// audit's H-3): only http, https and mailto, never tel:, sms:, file:, shortcuts:, javascript: or
/// an app's own scheme; no control, space or format characters (bidi overrides and zero-width
/// characters reorder or hide what's shown); at most 8 KiB; a mail link only with a subject, body
/// and addressees (never a header that attaches a file). Checked on the URI as the PDF has it:
/// URL(string:) would percent-encode what it shouldn't hold.
enum LinkPolicy {
    private static let schemes = ["http://", "https://", "mailto:"]

    static func allowed(_ uri: String) -> Bool {
        let lower = uri.lowercased()
        guard uri.utf8.count <= 8192,
              !uri.unicodeScalars.contains(where: { $0.properties.generalCategory == .control || $0.properties.generalCategory == .format || $0.properties.isWhitespace }),
              let scheme = schemes.first(where: { lower.hasPrefix($0) }), lower.count > scheme.count,
              // A raw '\' ends the host for every browser (WHATWG treats it as '/'), so a URI carrying one can open a different host than the pill shows; refuse it (writers encode it as %5C).
              scheme == "mailto:" || !uri.contains("\\") else { return false }
        return scheme != "mailto:" || mailHeadersOK(uri)
    }

    private static func mailHeadersOK(_ uri: String) -> Bool {
        guard let q = uri.firstIndex(of: "?") else { return true }
        return uri[uri.index(after: q)...].split(separator: "&", omittingEmptySubsequences: false).allSatisfy { h in
            let name = h.split(separator: "=", maxSplits: 1, omittingEmptySubsequences: false).first.map(String.init) ?? ""
            // A name that doesn't decode is refused with the rest.
            return ["subject", "body", "cc", "bcc", "to", ""].contains(name.removingPercentEncoding?.lowercased() ?? "\u{0}")
        }
    }
}

struct OutlineItem: Identifiable, Sendable {
    let id: Int
    let title: String
    let destination: Destination?
    var children: [OutlineItem]?
    /// The item's own `SetOCGState` action as JSON (nil: none): a bookmark that switches layers.
    var ocgAction: String? = nil
}

struct PageLink: Sendable {
    let rect: CGRect
    let destination: Destination
    /// The link's `SetOCGState` action as JSON (nil: not a layers link).
    var ocgAction: String? = nil
    /// True when a `SetOCGState` link also chains `/Next` to a `GoTo` page destination; false
    /// toggles layers in place without scrolling.
    var ocgNavigates: Bool = false
}

struct TextWord: Sendable {
    let rect: CGRect
    /// Words on the same line share it; lines go in reading order.
    let line: Int
    /// Its characters in the page's text.
    let chars: Range<Int>
}

/// A page's text: its words for selecting, and the characters' text for copying.
final class PageText: @unchecked Sendable {
    let words: [TextWord]
    private let handle: OpaquePointer?

    init(words: [TextWord], handle: OpaquePointer?) {
        self.words = words
        self.handle = handle
    }

    deinit { if let handle { reader_text_free(handle) } }

    static let empty = PageText(words: [], handle: nil)

    /// The whole page's text, lines joined by newlines.
    var all: String {
        guard let handle else { return "" }
        var n = 0
        guard let p = reader_text_utf8(handle, &n), n > 0 else { return "" }
        return String(decoding: UnsafeBufferPointer(start: p, count: n), as: UTF8.self)
    }

    /// Characters `chars` as copying gives them (lines joined by newlines, a hyphenated word joined up).
    func string(_ chars: Range<Int>) -> String {
        guard let handle else { return "" }
        let n = reader_text_range(handle, chars.lowerBound, chars.upperBound, nil, 0)
        guard n > 0 else { return "" }
        var bytes = [UInt8](repeating: 0, count: n)
        _ = reader_text_range(handle, chars.lowerBound, chars.upperBound, &bytes, n)
        return String(decoding: bytes, as: UTF8.self)
    }
}

struct SearchPage: Sendable {
    let page: Int
    /// Each match, as one rectangle a line it spans.
    let hits: [[CGRect]]
    /// Each match's caret range on the page (what replacing just it names).
    let spans: [Range<Int>]
}

enum Documents {
    /// Opens the file at `url` (the caller holds its security scope). It reads the file's
    /// structure: call it off the main thread.
    /// `start`: the page shown first, whose size is read exactly however long the document.
    static func open(url: URL, password: String? = nil, start: Int = 0) throws -> PdfDocument { try FfiDocument(url: url, password: password, start: start) }
}
