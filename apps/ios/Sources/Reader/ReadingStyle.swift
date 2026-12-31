import UIKit

/// How reading mode sets text: its size (Dynamic Type's body size, then steps of 10% up or down),
/// serif (Charter) or sans, and the theme (the flow's only: the bars follow the system). The same
/// for every document, kept between launches.
struct ReadingStyle: Equatable, Sendable {
    enum Theme: String, CaseIterable, Sendable { case auto, light, sepia, dark }

    var step = 0
    var sans = false
    var theme = Theme.auto

    static let steps = -3...8
    static let keys = (step: "reading-step", sans: "reading-sans", theme: "reading-theme")

    static var saved: ReadingStyle {
        let d = UserDefaults.standard
        return ReadingStyle(step: min(max(d.integer(forKey: keys.step), steps.lowerBound), steps.upperBound), sans: d.bool(forKey: keys.sans),
                            theme: Theme(rawValue: d.string(forKey: keys.theme) ?? "") ?? .auto)
    }

    func save() {
        let d = UserDefaults.standard
        d.set(step, forKey: Self.keys.step)
        d.set(sans, forKey: Self.keys.sans)
        d.set(theme.rawValue, forKey: Self.keys.theme)
    }

    /// The flow's colours: Rune's (the generated theme) in light and dark; sepia's paper and ink
    /// its own (the design's), there being no sepia in Rune.
    struct Colors {
        let background, ink, muted, faint, line: UIColor

        private static func rune(_ name: String, _ style: UIUserInterfaceStyle) -> UIColor {
            UIColor(named: name)!.resolvedColor(with: UITraitCollection(userInterfaceStyle: style))
        }

        private static func dynamic(_ color: UIColor, _ style: UIUserInterfaceStyle) -> UIColor {
            UIColor { traits in
                color.resolvedColor(with: traits.modifyingTraits { $0.userInterfaceStyle = style })
            }
        }

        private static func of(_ style: UIUserInterfaceStyle) -> Colors {
            Colors(background: rune("BgBase", style), ink: dynamic(.label, style),
                   muted: dynamic(Palette.textMuted, style), faint: dynamic(Palette.textFaint, style),
                   line: dynamic(Palette.border, style))
        }

        static let light = of(.light)
        static let dark = of(.dark)
        static let sepia = Colors(background: UIColor(red: 0.965, green: 0.933, blue: 0.859, alpha: 1), ink: UIColor(red: 0.235, green: 0.184, blue: 0.114, alpha: 1),
                                  muted: UIColor(red: 0.42, green: 0.353, blue: 0.251, alpha: 1), faint: UIColor(red: 0.604, green: 0.529, blue: 0.408, alpha: 1),
                                  line: UIColor(red: 0.235, green: 0.184, blue: 0.114, alpha: 0.15))
    }

    /// The body text's size: Dynamic Type's, then the steps.
    func size(_ traits: UITraitCollection) -> CGFloat {
        (UIFontMetrics(forTextStyle: .body).scaledValue(for: 17, compatibleWith: traits) * pow(1.1, CGFloat(step))).rounded()
    }

    /// A comfortable line: about 36 ems, at most 680 points.
    var maxLineWidth: CGFloat { min(680, 36 * 17 * pow(1.1, CGFloat(step))) }

    private func body(_ size: CGFloat) -> UIFont {
        sans ? .systemFont(ofSize: size) : UIFont(name: "Charter-Roman", size: size) ?? .systemFont(ofSize: size)
    }

    private static func with(_ f: UIFont, bold: Bool, italic: Bool) -> UIFont {
        var t = f.fontDescriptor.symbolicTraits
        if bold { t.insert(.traitBold) }
        if italic { t.insert(.traitItalic) }
        guard let d = f.fontDescriptor.withSymbolicTraits(t) else { return f }
        return UIFont(descriptor: d, size: f.pointSize)
    }

    /// Space above and below a block's text.
    func padding(_ kind: FlowBlock.Kind, traits: UITraitCollection) -> (top: CGFloat, bottom: CGFloat) {
        let s = size(traits)
        switch kind {
        case .title: return ((0.5 * s).rounded(), (0.8 * s).rounded())
        case .heading: return ((0.9 * s).rounded(), (0.35 * s).rounded())
        case .caption: return (0, (0.9 * s).rounded())
        case .footnote: return (0, (0.45 * s).rounded())
        case .figure, .table: return ((0.3 * s).rounded(), (0.3 * s).rounded())
        default: return (0, (0.6 * s).rounded())
        }
    }

    /// Whether the text's first strong character is written right to left (Hebrew, Arabic, Syriac,
    /// Thaana, N'Ko and their presentation forms); digits and punctuation decide nothing.
    nonisolated static func rightToLeft(_ text: String) -> Bool {
        for u in text.unicodeScalars {
            switch u.value {
            case 0x0590...0x08FF, 0xFB1D...0xFDFF, 0xFE70...0xFEFF: return true
            default: if u.properties.isAlphabetic { return false }
            }
        }
        return false
    }

    /// A block's text, set: spans with their weight, slant, code and superscripts; footnote marks
    /// and links as links (`note:`, `page:`, and the PDF's own URIs, checked when tapped).
    func attributed(_ b: FlowBlock, colors: Colors, traits: UITraitCollection) -> NSAttributedString? {
        let s = size(traits)
        let para = NSMutableParagraphStyle()
        para.lineHeightMultiple = 1.2
        para.hyphenationFactor = 0.3
        // Each paragraph by its own text's direction, not the app's language: English in an Arabic
        // app stays on the left, Arabic in an English one on the right (natural follows the app).
        let rtl = Self.rightToLeft(b.text)
        para.baseWritingDirection = rtl ? .rightToLeft : .leftToRight
        para.alignment = rtl ? .right : .left
        var base = body(s), color = colors.ink
        switch b.kind {
        case .page, .figure, .table: return nil
        case .title:
            base = .systemFont(ofSize: (s * 1.45).rounded(), weight: .bold)
            para.lineHeightMultiple = 1.05
            para.hyphenationFactor = 0
        case let .heading(level):
            base = .systemFont(ofSize: (s * [1.3, 1.18, 1.08, 1, 1, 1][level - 1]).rounded(), weight: .semibold)
            para.lineHeightMultiple = 1.05
            para.hyphenationFactor = 0
        case .caption:
            base = Self.with(.systemFont(ofSize: (s * 0.85).rounded()), bold: false, italic: true)
            color = colors.muted
        case .footnote:
            base = body((s * 0.85).rounded())
            color = colors.muted
        case .code:
            let out = NSAttributedString(string: b.lines.joined(separator: "\n"), attributes: [.font: UIFont.monospacedSystemFont(ofSize: (s * 0.82).rounded(), weight: .regular), .foregroundColor: color, .paragraphStyle: para])
            return out
        case .list, .para:
            break
        }
        var attrs: [NSAttributedString.Key: Any] = [.font: base, .foregroundColor: color, .paragraphStyle: para]
        // A title or heading's level, for VoiceOver (with the header trait its text view carries).
        switch b.kind {
        case .title: attrs[.accessibilityTextHeadingLevel] = 1
        case let .heading(level): attrs[.accessibilityTextHeadingLevel] = level
        default: break
        }
        let out = NSMutableAttributedString()
        func add(_ spans: [FlowBlock.Span]) {
            for sp in spans {
                var a = attrs
                var f = Self.with(base, bold: sp.bold, italic: sp.italic)
                if sp.code { f = .monospacedSystemFont(ofSize: (base.pointSize * 0.9).rounded(), weight: sp.bold ? .semibold : .regular) }
                if sp.sup {
                    f = f.withSize((base.pointSize * 0.7).rounded())
                    a[.baselineOffset] = (base.pointSize * 0.35).rounded()
                }
                a[.font] = f
                if let n = sp.note {
                    a[.link] = URL(string: "note:\(n)")
                    a[.font] = Self.with(f, bold: true, italic: false)
                } else if let p = sp.page {
                    a[.link] = URL(string: "page:\(p):\(Int(sp.top ?? 0))")
                } else if let u = sp.uri, LinkPolicy.allowed(u), let url = URL(string: u) {
                    a[.link] = url
                }
                out.append(NSAttributedString(string: sp.text, attributes: a))
            }
        }
        switch b.kind {
        case let .footnote(_, mark):
            // Its mark read as the mark's link in the text is ("Footnote 4"), not as a bare "4".
            out.append(NSAttributedString(string: mark + " ", attributes: attrs.merging([.font: Self.with(base, bold: true, italic: false), .spokenAs: Strings.footnote(mark.trimmingCharacters(in: .whitespaces)) + ", "]) { $1 }))
            add(b.spans)
        case let .list(ordered):
            for (k, it) in b.items.enumerated() {
                let item = NSMutableParagraphStyle()
                item.setParagraphStyle(para)
                let indent = CGFloat(it.depth) * s * 1.2
                let bullet = ordered ? (it.number ?? "\(k + 1).") : "•"
                let w = ceil((bullet as NSString).size(withAttributes: [.font: base]).width) + s * 0.5
                item.firstLineHeadIndent = indent
                item.headIndent = indent + max(w, s * 1.2)
                item.tabStops = [NSTextTab(textAlignment: .left, location: indent + max(w, s * 1.2))]
                item.paragraphSpacing = (s * 0.3).rounded()
                let start = out.length
                if k > 0 { out.append(NSAttributedString(string: "\n", attributes: attrs)) }
                // A bullet isn't read (VoiceOver said "bullet" before every item); a number is.
                out.append(NSAttributedString(string: bullet + "\t", attributes: ordered ? attrs : attrs.merging([.spokenAs: ""]) { $1 }))
                add(it.spans)
                out.addAttribute(.paragraphStyle, value: item, range: NSRange(location: start, length: out.length - start))
            }
        default:
            add(b.spans)
        }
        // Code (an address, a name) is never broken with a hyphen.
        if b.spans.contains(where: \.code) || b.items.contains(where: { $0.spans.contains(where: \.code) }) {
            out.enumerateAttribute(.paragraphStyle, in: NSRange(location: 0, length: out.length)) { v, range, _ in
                guard let p = (v as? NSParagraphStyle)?.mutableCopy() as? NSMutableParagraphStyle else { return }
                p.hyphenationFactor = 0
                out.addAttribute(.paragraphStyle, value: p, range: range)
            }
        }
        return out
    }

    /// The block's text (as attributed draws it) as the core's pieces (reader.h's ReaderFlowPlace):
    /// each piece's start in the text, its length (UTF-16) and its index. A footnote's mark and a
    /// list's markers are drawn apart from them; a contents entry is two, its title and its number.
    static func pieces(_ b: FlowBlock) -> [(start: Int, length: Int, piece: Int)] {
        func count(_ s: String) -> Int { s.utf16.count }
        func count(_ spans: [FlowBlock.Span]) -> Int { spans.reduce(0) { $0 + $1.text.utf16.count } }
        switch b.kind {
        case .page, .figure, .table: return []
        case let .footnote(_, mark): return [(count(mark + " "), count(b.spans), 0)]
        case .code: return [(0, count(b.lines.joined(separator: "\n")), 0)]
        case let .list(ordered):
            var out: [(start: Int, length: Int, piece: Int)] = [], at = 0, piece = 0
            for (k, it) in b.items.enumerated() {
                if k > 0 { at += 1 }
                at += count((ordered ? (it.number ?? "\(k + 1).") : "•") + "\t")
                let title = it.spans.dropLast().map(\.text).joined()
                if it.spans.count > 1, it.spans.last?.page != nil, title.trimmingCharacters(in: .whitespaces).hasSuffix("…") {
                    out.append((at, count(title), piece))
                    out.append((at + count(title), count(it.spans.last!.text), piece + 1))
                    piece += 2
                } else {
                    out.append((at, count(it.spans), piece))
                    piece += 1
                }
                at += count(it.spans)
            }
            return out
        default: return [(0, count(b.spans), 0)]
        }
    }
}

extension NSAttributedString.Key {
    /// What VoiceOver says for a range in place of its characters (`TextCell.spoken`).
    static let spokenAs = NSAttributedString.Key("reader.spokenAs")
}

/// A reflowable book's text options (Aa): size, typeface, line spacing, margins, alignment,
/// hyphenation and keeping the book's own styles. Kept between launches under `book.*`; Reset shows
/// while anything differs from the defaults.
struct BookTextStyle: Equatable, Sendable {
    enum Face: String, CaseIterable, Sendable { case original, serif, sans, mono }
    enum Spacing: String, CaseIterable, Sendable { case compact, normal, relaxed }
    enum Margins: String, CaseIterable, Sendable { case narrow, normal, wide }
    enum Alignment: String, CaseIterable, Sendable {
        case original, start, justified

        /// Saved preferences from before the start alignment was named for the page's direction.
        init?(rawValue: String) {
            switch rawValue {
            case "left", "right": self = .start
            case "original": self = .original
            case "start": self = .start
            case "justified": self = .justified
            default: return nil
            }
        }
    }

    var face: Face = .original
    var fontSize: Double = 12
    var spacing: Spacing = .normal
    var margins: Margins = .normal
    var align: Alignment = .original
    var hyphenate = true
    var keepStyles = true

    static let range = 8.0...24.0
    static let keys = (
        face: "book.face",
        size: "book.font-size",
        spacing: "book.line-spacing",
        margins: "book.margins",
        align: "book.align",
        hyphenate: "book.hyphenate",
        keepStyles: "book.keep-styles"
    )

    static var saved: BookTextStyle {
        let d = UserDefaults.standard
        var s = BookTextStyle()
        if let raw = d.string(forKey: keys.face), let v = Face(rawValue: raw) { s.face = v }
        if d.object(forKey: keys.size) != nil {
            s.fontSize = min(max(d.double(forKey: keys.size), range.lowerBound), range.upperBound)
        }
        if let raw = d.string(forKey: keys.spacing), let v = Spacing(rawValue: raw) { s.spacing = v }
        if let raw = d.string(forKey: keys.margins), let v = Margins(rawValue: raw) { s.margins = v }
        if let raw = d.string(forKey: keys.align), let v = Alignment(rawValue: raw) { s.align = v }
        if d.object(forKey: keys.hyphenate) != nil { s.hyphenate = d.bool(forKey: keys.hyphenate) }
        if d.object(forKey: keys.keepStyles) != nil { s.keepStyles = d.bool(forKey: keys.keepStyles) }
        return s
    }

    func save() {
        let d = UserDefaults.standard
        d.set(face.rawValue, forKey: Self.keys.face)
        d.set(fontSize, forKey: Self.keys.size)
        d.set(spacing.rawValue, forKey: Self.keys.spacing)
        d.set(margins.rawValue, forKey: Self.keys.margins)
        d.set(align.rawValue, forKey: Self.keys.align)
        d.set(hyphenate, forKey: Self.keys.hyphenate)
        d.set(keepStyles, forKey: Self.keys.keepStyles)
    }

    var isDefault: Bool { self == BookTextStyle() }

    mutating func step(_ by: Int) {
        fontSize = min(max(fontSize + Double(by), Self.range.lowerBound), Self.range.upperBound)
    }

    /// The layout options this style asks for, keeping the document's page size, pagination and
    /// eager setting. Eager stays off: exact pagination comes from `settlePagination` in the
    /// background, after the first page is on screen.
    func options(from base: BookReflowOptions) -> BookReflowOptions {
        var o = base
        o.font = face.font
        o.fontSizePt = Float(fontSize)
        o.lineHeight = spacing.lineHeight
        o.marginHorizontalPt = margins.horizontal
        o.marginVerticalPt = margins.vertical
        o.align = align.reflow
        o.hyphenate = hyphenate
        o.publisherStyles = keepStyles
        o.eager = false
        return o
    }
}

extension BookTextStyle.Face {
    var font: BookReflowOptions.Font {
        switch self {
        case .original: .publisher
        case .serif: .serif
        case .sans: .sans
        case .mono: .mono
        }
    }

    var title: String {
        switch self {
        case .original: Strings.bookOriginal
        case .serif: Strings.readingSerif
        case .sans: Strings.readingSans
        case .mono: Strings.hfFontMono
        }
    }
}

extension BookTextStyle.Spacing {
    var lineHeight: Float {
        switch self {
        case .compact: 1.25
        case .normal: 1.45
        case .relaxed: 1.7
        }
    }

    var title: String {
        switch self {
        case .compact: Strings.bookSpacingCompact
        case .normal: Strings.bookSpacingNormal
        case .relaxed: Strings.bookSpacingRelaxed
        }
    }
}

extension BookTextStyle.Margins {
    var horizontal: Float {
        switch self {
        case .narrow: 24
        case .normal: 48
        case .wide: 72
        }
    }

    var vertical: Float {
        switch self {
        case .narrow: 24
        case .normal: 42
        case .wide: 60
        }
    }

    var title: String {
        switch self {
        case .narrow: Strings.bookMarginsNarrow
        case .normal: Strings.bookMarginsNormal
        case .wide: Strings.bookMarginsWide
        }
    }
}

extension BookTextStyle.Alignment {
    var reflow: BookReflowOptions.Align {
        switch self {
        case .original: .publisher
        // The core's explicit ragged alignment follows each paragraph's direction.
        case .start: .start
        case .justified: .justify
        }
    }

    func title(rtl: Bool) -> String {
        switch self {
        case .original: Strings.bookOriginal
        case .start: rtl ? Strings.bookAlignRight : Strings.bookAlignLeft
        case .justified: Strings.bookAlignJustified
        }
    }
}
