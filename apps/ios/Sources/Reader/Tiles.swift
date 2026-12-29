import CoreGraphics
import Foundation

/// The pages' images as the surface asks for them: a preview a page (stretched until sharp tiles
/// cover it) and 512-pixel tiles at a level for the zoom. Shared by the surface and by the first
/// render an opening starts before the surface exists, so both ask for the same keys.
enum Tiles {
    static let size: CGFloat = 512

    /// Sharp tiles' scale for `zoom`, in 1/64 pixels a page point: rounded up to a quarter octave,
    /// so a small zoom change keeps the tiles there and they're never softer than the screen.
    static func level(fit: CGFloat, screenScale: CGFloat, zoom: CGFloat) -> Int {
        let steps = (log2(max(zoom, 1)) * 4).rounded(.up)
        return Int((fit * screenScale * pow(2, steps / 4) * 64).rounded())
    }

    static func previewScale(fit: CGFloat, screenScale: CGFloat) -> CGFloat { fit * screenScale * 0.4 }

    static func previewKey(_ page: Int, rev: Int = 0, theme: PageTheme) -> TileStore.Key { .init(page: page, level: TileStore.preview, x: 0, y: 0, rev: rev, theme: theme) }

    /// Tile `key`'s pixels at its level, on a page of `size` points.
    static func rect(_ key: TileStore.Key, _ size: CGSize) -> CGRect {
        let s = CGFloat(key.level) / 64
        let w = (size.width * s).rounded(.up), h = (size.height * s).rounded(.up)
        let x = CGFloat(key.x) * Self.size, y = CGFloat(key.y) * Self.size
        return CGRect(x: x, y: y, width: min(Self.size, w - x), height: min(Self.size, h - y))
    }

    /// Where tile `key` sits in its page's view, which shows page points at `fit`.
    /// Tile `key`'s area of its page, in page points.
    static func pageRect(_ key: TileStore.Key, _ size: CGSize) -> CGRect {
        let s = CGFloat(key.level) / 64, r = rect(key, size)
        return CGRect(x: r.minX / s, y: r.minY / s, width: r.width / s, height: r.height / s)
    }

    static func frame(_ key: TileStore.Key, _ size: CGSize, fit: CGFloat) -> CGRect {
        let k = CGFloat(key.level) / 64 / fit
        let r = rect(key, size)
        return CGRect(x: r.minX / k, y: r.minY / k, width: r.width / k, height: r.height / k)
    }

    /// The tiles at `level` covering `area`'s part of page `i` (`page`: its displayed frame at
    /// zoom 1, at `rotation`), in page space so the tiles stay upright in their page view.
    static func needed(_ i: Int, page: CGRect, size: CGSize, level: Int, fit: CGFloat, in area: CGRect, rev: Int = 0, theme: PageTheme, rotation: Int = 0) -> [TileStore.Key] {
        let part = area.intersection(page)
        guard !part.isNull, part.width > 0, part.height > 0 else { return [] }
        let display = CGRect(x: (part.minX - page.minX) / fit, y: (part.minY - page.minY) / fit, width: part.width / fit, height: part.height / fit)
        let core = PageLayout.rectToPage(display, size: size, rotation: rotation).intersection(CGRect(origin: .zero, size: size))
        guard !core.isNull, core.width > 0, core.height > 0 else { return [] }
        let s = CGFloat(level) / 64
        let px = CGRect(x: core.minX * s, y: core.minY * s, width: core.width * s, height: core.height * s)
        let w = (size.width * s).rounded(.up), h = (size.height * s).rounded(.up)
        let t = Self.size
        var out: [TileStore.Key] = []
        for ty in Int(px.minY / t)...max(Int(px.minY / t), Int((min(px.maxY, h) - 1) / t)) {
            for tx in Int(px.minX / t)...max(Int(px.minX / t), Int((min(px.maxX, w) - 1) / t)) {
                guard CGFloat(tx) * t < w, CGFloat(ty) * t < h else { continue }
                out.append(.init(page: i, level: level, x: tx, y: ty, rev: rev, theme: theme))
            }
        }
        return out
    }

    /// The render for `key` of a page of `size` points.
    static func work(_ doc: PdfDocument, _ key: TileStore.Key, _ size: CGSize, previewScale: CGFloat) -> TileStore.Work {
        let page = key.page
        if key.level == TileStore.preview {
            // Whole pixels: a part-covered last pixel carries the paper colour (a hairline).
            let rect = CGRect(x: 0, y: 0, width: (size.width * previewScale).rounded(.down), height: (size.height * previewScale).rounded(.down))
            return { doc.render(page: page, scale: previewScale, rect: rect, cancel: $0, theme: key.theme) }
        }
        let s = CGFloat(key.level) / 64, rect = rect(key, size)
        return { doc.render(page: page, scale: s, rect: rect, cancel: $0, theme: key.theme) }
    }

    /// Asks `store` for the first screen of `doc` opened at `start` in a view of `view` points:
    /// its pages' previews and the sharp tiles of what shows, before the surface exists.
    static func firstScreen(_ store: TileStore, _ doc: PdfDocument, sizes: [CGSize], start: Int, view: CGSize, screenScale: CGFloat, appDark: Bool, rotation: Int = 0) {
        guard view.width > 0, sizes.indices.contains(start) else { return }
        let theme = PageThemePrefs.defaultTheme(appDark: appDark)
        let hints = doc.layoutHints
        let perRow = PageLayout.perRow(sizes, view: view, hints: hints, rotation: rotation)
        let zoom = PageLayout.fitZoom(sizes, width: view.width, perRow: perRow, height: PageLayout.fitsPage ? view.height : nil, rotation: rotation)
        let layout = PageLayout(sizes: sizes, zoom: zoom, viewport: view, scale: screenScale, arrange: PageLayout.arrange(perRow: perRow, hints: hints), rotation: rotation)
        let fit = layout.zoom
        let area = CGRect(x: 0, y: layout.frames[start].minY - PageLayout.gap, width: view.width, height: view.height)
        let level = level(fit: fit, screenScale: screenScale, zoom: 1)
        let preview = previewScale(fit: fit, screenScale: screenScale)
        var wants: [TileStore.Want] = []
        for i in layout.range(area.minY, area.maxY) {
            wants.append(.init(key: previewKey(i, theme: theme), priority: 0))
            for k in needed(i, page: layout.frames[i], size: sizes[i], level: level, fit: fit, in: area, theme: theme, rotation: rotation) { wants.append(.init(key: k, priority: 1)) }
        }
        _ = store.sync(wants) { work(doc, $0, sizes[$0.page], previewScale: preview) }
    }
}
