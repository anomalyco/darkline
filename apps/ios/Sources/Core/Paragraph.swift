import CoreGraphics
import Foundation
import ReaderFFI

/// A paragraph of a page's text being changed (the desktop's paragraph editing): opened once on
/// the edits' queue (`DocumentEdit.openParagraph`), then each keystroke's text set anew a line at a
/// time as the edit will set it, right here: where each caret goes and its glyphs, drawn by the
/// rasteriser the page's tiles use. One thread at a time (the main one, once opened).
final class Paragraph: @unchecked Sendable {
    private let handle: OpaquePointer

    /// What a text as typed would do: the area drawn (page points; empty: nothing set anew), too
    /// long for the room below, the font standing in for characters its fonts lack and how many,
    /// and where the caret goes at each UTF-16 code unit boundary (x, its line's baseline).
    struct Preview: Sendable {
        let rect: CGRect
        let overflow: Bool
        let substitute: String?
        let substituted: Int
        let carets: [(x: CGFloat, baseline: CGFloat)]
    }

    init(handle: OpaquePointer) {
        self.handle = handle
    }

    deinit {
        reader_paragraph_free(handle)
    }

    /// Its text as editing started.
    var text: String {
        let n = reader_paragraph_text(handle, nil, 0)
        var b = [UInt8](repeating: 0, count: n)
        reader_paragraph_text(handle, &b, n)
        return String(decoding: b, as: UTF8.self)
    }

    /// The paragraph as an edit to `text` would set it (nil: it can't be set, a character no
    /// font has).
    func preview(_ text: String) -> Preview? {
        var info = ReaderParagraphInfo()
        guard reader_paragraph_preview(handle, text, &info) == READER_STATUS_OK else { return nil }
        return previewed(info)
    }

    /// The paragraph as Fit sets `text` at `share` of its size (`fit`'s): drawn so while that edit's
    /// page is drawn.
    func previewFit(_ text: String, share: CGFloat) -> Preview? {
        var info = ReaderParagraphInfo()
        guard reader_paragraph_preview_fit(handle, text, Float(share), &info) == READER_STATUS_OK else { return nil }
        return previewed(info)
    }

    private func previewed(_ info: ReaderParagraphInfo) -> Preview {
        var n = 0
        let c = reader_paragraph_carets(handle, &n)
        let carets = (0..<n).map { i in (x: CGFloat(c![i].x), baseline: CGFloat(c![i].baseline)) }
        let name = withUnsafeBytes(of: info.substitute) { b in String(decoding: b.prefix { $0 != 0 }, as: UTF8.self) }
        let r = info.rect
        return Preview(rect: CGRect(x: CGFloat(r.x0), y: CGFloat(r.y0), width: CGFloat(r.x1 - r.x0), height: CGFloat(r.y1 - r.y0)),
                       overflow: info.overflow != 0, substitute: name.isEmpty ? nil : name, substituted: Int(info.substituted), carets: carets)
    }

    /// The last preview drawn at `scale` pixels per point over `area` (page points): the lines set
    /// anew on paper, the text below pushed in its place, transparent elsewhere.
    func draw(scale: CGFloat, area: CGRect, darkPages: Bool) -> CGImage? {
        let w = Int((area.width * scale).rounded(.up)), h = Int((area.height * scale).rounded(.up))
        guard w > 0, h > 0, w <= 8192, h <= 8192 else { return nil }
        let stride = w * 4
        var px = [UInt8](repeating: 0, count: stride * h)
        guard reader_paragraph_draw(handle, Float(scale), Float(area.minX), Float(area.minY), UInt32(w), UInt32(h), &px, stride, px.count, darkPages ? UInt32(READER_RENDER_DARK_PAGES) : 0) == READER_STATUS_OK,
              let data = CGDataProvider(data: Data(px) as CFData) else { return nil }
        return CGImage(width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride, space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedLast.rawValue), provider: data, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
    }

    /// The share of its size the paragraph needs to fit `text` in the room below it, and that size
    /// (points): nil when even a tenth smaller won't do.
    func fit(_ text: String) -> (share: CGFloat, size: CGFloat)? {
        var f: Float = 0, s: Float = 0
        guard reader_paragraph_fit(handle, text, &f, &s) == READER_STATUS_OK, f > 0 else { return nil }
        return (CGFloat(f), CGFloat(s))
    }
}
