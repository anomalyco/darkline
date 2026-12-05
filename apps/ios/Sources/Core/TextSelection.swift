import CoreGraphics
import Foundation
import ReaderFFI

/// A selection of a document's text, from a caret on one page to one on another: the core's
/// (reader_selection_*, the desktop's model). Its calls read the pages' text, so callers make them
/// off the main thread, one at a time.
final class TextSelection: @unchecked Sendable {
    enum Granularity { case character, word, line }
    enum End { case start, end }

    /// A caret: before character `index` of `page`'s text.
    struct Caret: Equatable, Sendable {
        let page: Int
        let index: Int
    }

    /// Where it runs, its ends' carets, and whether each end's line reads right to left.
    struct Span: Equatable, Sendable {
        let start: Caret
        let end: Caret
        let startRTL: Bool
        let endRTL: Bool
        var startPage: Int { start.page }
        var endPage: Int { end.page }
    }

    private let handle: OpaquePointer

    init?(document: OpaquePointer) {
        var s: OpaquePointer?
        guard reader_selection_new(document, &s) == READER_STATUS_OK, let s else { return nil }
        handle = s
    }

    deinit { reader_selection_free(handle) }

    /// The core's handle, for a call that takes the selection (marking its text).
    func withHandle<R>(_ f: (OpaquePointer) -> R) -> R { f(handle) }

    /// Starts at `point` (page points) of `page`: an empty caret for `.character` (a pointer's
    /// press, grown by `extend`), else the word or line there.
    func start(page: Int, at point: CGPoint, by g: Granularity) {
        let k: Int32 = switch g {
        case .character: READER_SELECT_CHAR
        case .word: READER_SELECT_WORD
        case .line: READER_SELECT_LINE
        }
        _ = reader_selection_start(handle, UInt32(page), Float(point.x), Float(point.y), UInt32(k))
    }

    /// Moves the moving end (where the gesture is) to `point` of `page`, any page.
    func extend(page: Int, to point: CGPoint) {
        _ = reader_selection_extend(handle, UInt32(page), Float(point.x), Float(point.y))
    }

    /// Moves the end that isn't `fixed` (a handle dragged, the other end staying). Past `fixed` the
    /// ends swap: the moving one is the end then, and stays the one moved, as on Android
    /// (the core anchors at the end that stays, so moving the end that started would re-anchor there).
    func move(keeping fixed: Caret, page: Int, to point: CGPoint) {
        let end = span?.start == fixed ? READER_SELECTION_END : READER_SELECTION_START
        _ = reader_selection_move(handle, UInt32(end), UInt32(page), Float(point.x), Float(point.y))
    }

    func all() { _ = reader_selection_all(handle) }

    func clear() { reader_selection_clear(handle) }

    /// Where it runs, or nil when it covers no text.
    var span: Span? {
        var r = ReaderSelectionRange()
        guard reader_selection_range(handle, &r) != 0 else { return nil }
        return Span(start: Caret(page: Int(r.start_page), index: Int(r.start_index)), end: Caret(page: Int(r.end_page), index: Int(r.end_index)),
                    startRTL: r.start_rtl != 0, endRTL: r.end_rtl != 0)
    }

    /// Its highlight on `pages` (those in view): a rectangle a line, page points, by page.
    func rects(pages: Range<Int>) -> [Int: [CGRect]] {
        guard !pages.isEmpty else { return [:] }
        var s: OpaquePointer?
        guard reader_selection_rects(handle, UInt32(pages.lowerBound), UInt32(pages.count), &s) == READER_STATUS_OK, let s else { return [:] }
        defer { reader_search_free(s) }
        var nh = 0, nr = 0
        guard let hits = reader_search_hits(s, &nh), let rects = reader_search_rects(s, &nr) else { return [:] }
        var out: [Int: [CGRect]] = [:]
        for i in 0..<nh {
            let h = hits[i]
            out[Int(h.page), default: []] += (0..<Int(h.rect_count)).map { j in
                let r = rects[Int(h.first_rect) + j]
                return CGRect(x: CGFloat(r.x0), y: CGFloat(r.y0), width: CGFloat(r.x1 - r.x0), height: CGFloat(r.y1 - r.y0))
            }
        }
        return out
    }

    /// The selected text as copying gives it (lines and pages joined by newlines, a hyphenated
    /// word joined up). A whole book's reads every page.
    func text() -> String? {
        var t: OpaquePointer?
        guard reader_selection_text(handle, &t) == READER_STATUS_OK, let t else { return nil }
        defer { reader_string_free(t) }
        var len = 0
        guard let bytes = reader_string_utf8(t, &len), len > 0 else { return nil }
        return String(decoding: UnsafeBufferPointer(start: bytes, count: len), as: UTF8.self)
    }
}
