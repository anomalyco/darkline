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
    /// The part `rect` (pixels) of page `page` drawn at `scale` pixels a point, on white, with its
    /// annotations or (a form field's box under its text typed in place) without; nil when
    /// cancelled or failed.
    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, annotations: Bool) -> RenderedImage?
    /// As `render` with annotations, the one at place `hiding` of the page's `/Annots` left out:
    /// the page under a text box typed in place.
    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, hiding: Int) -> RenderedImage?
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
    func notes(page: Int) -> [PageNote] { notes(page: page, also: nil) }

    /// A document without 3D annotations (every implementation but the core's).
    func models3D(page: Int) -> [Model3DInfo] { [] }

    func openScene3D(page: Int, annotIndex: Int, cancel: Cancel) throws -> Scene3D {
        throw FfiError(READER_STATUS_UNSUPPORTED)
    }

    /// A document without layers (every implementation but the core's).
    var hasLayers: Bool { false }
    var layerGeneration: UInt64 { 0 }
    func layers() -> LayerSnapshot? { nil }
    func setLayerVisible(id: UInt64, visible: Bool) -> LayerToggleResult { .notFound }
    func resetLayers() -> Bool { false }
    func applySetOcgState(json: String) -> Bool { false }

    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel) -> RenderedImage? {
        render(page: page, scale: scale, rect: rect, cancel: cancel, annotations: true)
    }
}

enum Destination: Sendable, Equatable {
    /// A page, and the point at its top (page points) when the link names one.
    case page(Int, CGPoint?)
    case url(URL)
    /// A `GoTo3DView` link: the annotation at place `annot` of `page` and the view to apply
    /// (`kind` is READER_LINK_3D_VIEW_*, with `index` for INDEX or `name` for NAME).
    case model(page: Int, annot: Int, view: Model3DLink)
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
              let scheme = schemes.first(where: { lower.hasPrefix($0) }), lower.count > scheme.count else { return false }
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
