import ReaderFFI
import UIKit

/// Reading mode's runs of figures as tiles, as the desktop's: the core's runs (reader_flow's `runs`:
/// figures with no words between them, each with its own caption or one under them all) set as the
/// core packs them (reader_justify), justified rows across the column the way Google Photos and
/// Flickr lay out a gallery. Each keeps its shape; a row fills the column near nine lines' height;
/// a last row that would grow past half again that isn't stretched.
enum FigureTiles {
    /// A run: its figures' rows and their own captions' (offsets from its first figure's row), a
    /// caption under them all, and the offset past it.
    struct Run: Sendable {
        var figures: [Int] = []
        var captions: [Int?] = []
        var shared: Int?
        var end = 0

        /// The rows drawn with the first figure (the later figures and the captions).
        var inside: [Int] { Array(figures.dropFirst()) + captions.compactMap { $0 } + [shared].compactMap { $0 } }
    }

    /// Where a run's tiles and captions go, from the text's leading edge and the run's top, and
    /// its height; right to left where the document reads so.
    struct Layout: Sendable {
        var run: Run
        var rtl = false
        var tiles: [CGRect] = []
        var captions: [CGRect?] = []
        var shared: CGRect?
        var height: CGFloat = 0
    }

    static let gap: CGFloat = 6, captionGap: CGFloat = 4

    /// Rows of tiles for pictures of these shapes (width over height), as the core packs a run
    /// (reader_justify): each fills `width` (less `gap` between tiles) near `height`; the last row
    /// fills too unless that would take it past half again `height`. Each range with whether it
    /// fills.
    static func justify(_ aspects: [CGFloat], width: CGFloat, height: CGFloat, gap: CGFloat) -> [(range: Range<Int>, fills: Bool)] {
        let shapes = aspects.map { Float($0) }
        var s: OpaquePointer?
        guard reader_justify(shapes, UInt32(shapes.count), Float(width), Float(height), Float(gap), &s) == READER_STATUS_OK, let s else { return [] }
        defer { reader_string_free(s) }
        var len = 0
        guard let bytes = reader_string_utf8(s, &len), let rows = (try? JSONSerialization.jsonObject(with: Data(bytes: bytes, count: len))) as? [[Any]] else { return [] }
        return rows.compactMap { r in
            guard r.count == 3, let first = r[0] as? Int, let end = r[1] as? Int, first <= end, end <= aspects.count else { return nil }
            return (first..<end, (r[2] as? Bool) ?? ((r[2] as? Int) == 1))
        }
    }

    /// The run set out across `width`: `aspects` its figures' shapes, `alone` the height each
    /// would have on its own (a row that doesn't fill is as tall as its tallest alone, at least
    /// `target`, never wider than the column), `own` their captions, `shared` the one under all.
    static func layout(_ run: Run, aspects: [CGFloat], alone: [CGFloat], own: [NSAttributedString?], shared: NSAttributedString?, width: CGFloat, target: CGFloat, rtl: Bool) -> Layout {
        var l = Layout(run: run, rtl: rtl)
        l.tiles = Array(repeating: .zero, count: aspects.count)
        l.captions = Array(repeating: nil, count: aspects.count)
        var y: CGFloat = 0
        for (range, fills) in justify(aspects, width: width, height: target, gap: gap) {
            if y > 0 { y += gap }
            let sum = range.map { aspects[$0] }.reduce(0, +)
            let most = (width - gap * CGFloat(range.count - 1)) / max(sum, 0.001)
            let tall = (fills ? most : min(range.map { alone[$0] }.reduce(target, max), most)).rounded()
            var x: CGFloat = 0, below: CGFloat = 0
            for n in range {
                // Widths rounded as they add up: a filling row ends at the column's edge.
                let w = (n == range.upperBound - 1 && fills) ? width - x : (aspects[n] * tall).rounded()
                l.tiles[n] = CGRect(x: rtl ? width - x - w : x, y: y, width: w, height: tall)
                if let t = own[n] {
                    let h = textHeight(t, width: w)
                    l.captions[n] = CGRect(x: l.tiles[n].minX, y: y + tall + captionGap, width: w, height: h)
                    below = max(below, captionGap + h)
                }
                x += w + gap
            }
            y += tall + below
        }
        if let shared {
            let h = textHeight(shared, width: width)
            l.shared = CGRect(x: 0, y: y + gap, width: width, height: h)
            y += gap + h
        }
        l.height = y
        return l
    }

    static func textHeight(_ t: NSAttributedString, width: CGFloat) -> CGFloat {
        ceil(t.boundingRect(with: CGSize(width: max(width, 1), height: .greatestFiniteMagnitude), options: [.usesLineFragmentOrigin, .usesFontLeading], context: nil).height)
    }
}

/// A run of figures as tiles: each a button that opens the image viewer, named "Figure, page 3"
/// (its alt text too when no caption shows), its own caption under it, a shared one under all.
final class GalleryCell: UITableViewCell {
    final class Tile: UIView {
        var key: String?
        var region: (page: Int, rect: CGRect)?
        /// Its sharp pixels are in (a draft never goes over them).
        var sharp = false
        var onOpen: (() -> Void)?

        override init(frame: CGRect) {
            super.init(frame: frame)
            layer.contentsGravity = .resize
            isAccessibilityElement = true
            accessibilityTraits = [.image, .button]
            addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tapped)))
        }

        required init?(coder: NSCoder) { fatalError() }

        @objc private func tapped() { onOpen?() }

        override func accessibilityActivate() -> Bool {
            onOpen?()
            return true
        }
    }

    private var tiles: [Tile] = []
    private var labels: [CellText] = []
    var onOpen: ((Int) -> Void)?

    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        selectionStyle = .none
    }

    required init?(coder: NSCoder) { fatalError() }

    /// The run at `origin` (the text's left edge, below the padding): its figures' blocks and
    /// their pixels' keys, their own captions and the shared one.
    func show(_ l: FigureTiles.Layout, origin: CGPoint, figures: [FlowBlock], keys: [String?], captions: [NSAttributedString?], shared: NSAttributedString?, colors: ReadingStyle.Colors) {
        while tiles.count < figures.count {
            let t = Tile()
            contentView.addSubview(t)
            tiles.append(t)
        }
        while labels.count < captions.count + 1 {
            let label = CellText()
            contentView.addSubview(label)
            labels.append(label)
        }
        for v in tiles { v.isHidden = true }
        for v in labels { v.isHidden = true }
        var order: [UIView] = []
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        for (n, b) in figures.enumerated() {
            let t = tiles[n]
            t.isHidden = false
            // On whole pixels: between two, its edge blends with the line colour behind it.
            let k = max(traitCollection.displayScale, 1), f = l.tiles[n].offsetBy(dx: origin.x, dy: origin.y)
            let x = (f.minX * k).rounded() / k, y = (f.minY * k).rounded() / k
            t.frame = CGRect(x: x, y: y, width: (f.maxX * k).rounded() / k - x, height: (f.maxY * k).rounded() / k - y)
            t.layer.contents = nil
            t.backgroundColor = colors.line
            t.key = keys[n]
            t.region = b.region
            t.sharp = false
            let page = (b.region?.page ?? b.page) + 1
            // Named with what's said of it, as the viewer reads it: its own caption, else the shared
            // one on the first of the figures under it (said once: Figure 2's two halves each said it),
            // else its alt text; never the core's placeholder alt, "Figure". Neither caption is read
            // again after it.
            let alt = b.alt.flatMap { $0.isEmpty || $0 == "Figure" ? nil : $0 }
            let said = captions[n]?.string ?? (shared == nil ? alt : n == 0 ? shared?.string : nil)
            t.accessibilityLabel = Strings.figurePage(page) + (said.map { ", " + $0 } ?? "")
            t.accessibilityHint = Strings.openImage
            t.onOpen = { [weak self] in self?.onOpen?(n) }
            t.accessibilityIdentifier = "figure-tile-\(n)"
            order.append(t)
            if let c = captions[n], let f = l.captions[n] {
                labels[n].isHidden = false
                labels[n].frame = f.offsetBy(dx: origin.x, dy: origin.y)
                labels[n].set(c, width: f.width)
            }
        }
        if let shared, let f = l.shared {
            let label = labels[captions.count]
            label.isHidden = false
            label.frame = f.offsetBy(dx: origin.x, dy: origin.y)
            label.set(shared, width: f.width)
        }
        CATransaction.commit()
        accessibilityElements = order
    }

    /// Pixels for the tile showing `key` (a draft only while it has no sharp ones).
    func set(_ img: RegionImage, key: String) {
        for t in tiles where !t.isHidden && t.key == key && (!img.draft || !t.sharp) {
            CATransaction.begin()
            CATransaction.setDisableActions(true)
            t.layer.contents = img.image.image
            t.backgroundColor = img.image.solid.map { UIColor(cgColor: $0) } ?? .white
            CATransaction.commit()
            t.sharp = !img.draft
        }
    }

    /// The tile showing the figure at `rect` of `page`, if it's here.
    func tile(page: Int, rect: CGRect) -> UIView? {
        tiles.first { t in
            guard !t.isHidden, let r = t.region else { return false }
            return r.page == page && abs(r.rect.minX - rect.minX) < 1 && abs(r.rect.minY - rect.minY) < 1
        }
    }
}

/// A row drawn by another (a later figure of a run, or a caption in it): nothing of its own.
final class EmptyCell: UITableViewCell {
    override init(style: UITableViewCell.CellStyle, reuseIdentifier: String?) {
        super.init(style: style, reuseIdentifier: reuseIdentifier)
        backgroundColor = .clear
        selectionStyle = .none
        accessibilityElementsHidden = true
    }

    required init?(coder: NSCoder) { fatalError() }
}
