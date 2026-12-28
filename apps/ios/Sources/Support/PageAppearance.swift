import Foundation
import ReaderFFI
import UIKit

/// A page's colours on screen, never the file's: the core's PageTheme::to_bits as a UInt64. Every
/// value comes from the core, through ReaderFFI, so the app and the renderer agree on paper, ink,
/// darkness and contrast.
struct PageTheme: Hashable, Sendable {
    let bits: UInt64

    static let sepiaPaper: UInt32 = 0xF6EEDB
    static let sepiaInk: UInt32 = 0x3C2F1D
    static let sagePaper: UInt32 = 0xE3ECE3
    static let sageInk: UInt32 = 0x1F2E24
    static let darkPaper: UInt32 = 0x18181A
    static let darkInk: UInt32 = 0xD8D8DA
    static let defaultCustomPaper: UInt32 = 0xFAF4E8
    static let defaultCustomInk: UInt32 = 0x3B3026
    static let minContrast: Float = 4.5

    /// A curated paper and ink pair for the Custom colour editor, in UI order.
    struct Swatch: Identifiable, Sendable {
        let id: String
        let paper: UInt32
        let ink: UInt32

        var name: String {
            switch id {
            case "cream": Strings.pageColoursCream
            case "soft-green": Strings.pageColoursSoftGreen
            case "pale-blue": Strings.pageColoursPaleBlue
            case "warm-dark": Strings.pageColoursWarmDark
            case "dark-slate": Strings.pageColoursDarkSlate
            case "black": Strings.pageColoursBlack
            default: ""
            }
        }
    }

    /// Cream, Soft green, Pale blue, Warm dark, Dark slate, Black.
    static let customSwatches: [Swatch] = [
        Swatch(id: "cream", paper: 0xFAF4E8, ink: 0x3B3026),
        Swatch(id: "soft-green", paper: 0xCFE6D2, ink: 0x1C2B20),
        Swatch(id: "pale-blue", paper: 0xE8EEF4, ink: 0x1F2933),
        Swatch(id: "warm-dark", paper: 0x1F1C18, ink: 0xE6DFD3),
        Swatch(id: "dark-slate", paper: 0x1E222A, ink: 0xDCE2EC),
        Swatch(id: "black", paper: 0x000000, ink: 0xD0D0D2),
    ]

    static let original = PageTheme(bits: 0)
    static let sepia = PageTheme(bits: UInt64(READER_PAGE_THEME_SEPIA))
    static let sage = PageTheme(bits: UInt64(READER_PAGE_THEME_SAGE))

    static func dark(keepImages: Bool) -> PageTheme {
        var bits = UInt64(READER_PAGE_THEME_DARK)
        if !keepImages { bits |= UInt64(READER_PAGE_THEME_INVERT_IMAGES) }
        return PageTheme(bits: bits)
    }

    static func custom(paper: UInt32, ink: UInt32, keepImages: Bool) -> PageTheme {
        var bits = UInt64(READER_PAGE_THEME_CUSTOM)
            | (UInt64(paper & 0xFFFFFF) << 8)
            | (UInt64(ink & 0xFFFFFF) << 32)
        if !keepImages { bits |= UInt64(READER_PAGE_THEME_INVERT_IMAGES) }
        // A light (or equal-luminance) pair has no images to invert: normalize so toggling the
        // image switch doesn't re-render or duplicate cache entries.
        if reader_page_theme_is_dark(bits) == 0 {
            bits &= ~UInt64(READER_PAGE_THEME_INVERT_IMAGES)
        }
        return PageTheme(bits: bits)
    }

    var isOriginal: Bool { (bits & 7) == 0 }
    var isDark: Bool { reader_page_theme_is_dark(bits) != 0 }
    var paperRGB: UInt32 { reader_page_theme_paper(bits) }
    var inkRGB: UInt32 { reader_page_theme_ink(bits) }

    var paperColor: UIColor { Self.color(paperRGB) }
    var inkColor: UIColor { Self.color(inkRGB) }

    private static func color(_ rgb: UInt32) -> UIColor {
        UIColor(red: CGFloat(rgb >> 16 & 0xFF) / 255,
                green: CGFloat(rgb >> 8 & 0xFF) / 255,
                blue: CGFloat(rgb & 0xFF) / 255,
                alpha: 1)
    }

    static func contrast(paper: UInt32, ink: UInt32) -> Float {
        reader_page_theme_contrast(paper & 0xFFFFFF, ink & 0xFFFFFF)
    }

    /// Rounds a contrast ratio down to one decimal place so it never overstates contrast.
    static func formatContrastFloor(_ ratio: Float) -> String {
        let tenths = max(UInt32((ratio * 10).rounded(.down)), 10)
        return "\(tenths / 10).\(tenths % 10)"
    }

    static func improveInk(paper: UInt32, ink: UInt32) -> UInt32 {
        reader_page_theme_improve_ink(paper & 0xFFFFFF, ink & 0xFFFFFF)
    }

    // MARK: Hex colours

    private static func hexBody(_ s: String) -> String {
        let trimmed = s.trimmingCharacters(in: CharacterSet(charactersIn: " \t\n\r\u{0B}\u{0C}"))
        return trimmed.hasPrefix("#") ? String(trimmed.dropFirst()) : trimmed
    }

    private static func nibble(_ b: UInt8) -> UInt32? {
        switch b {
        case 48...57: return UInt32(b - 48)
        case 65...70: return UInt32(b - 55)
        case 97...102: return UInt32(b - 87)
        default: return nil
        }
    }

    /// Six hex digits only (optional single leading #, trimmed): live typing doesn't expand #RGB.
    static func parseHexExact(_ s: String) -> UInt32? {
        let bytes = Array(hexBody(s).utf8)
        guard bytes.count == 6 else { return nil }
        var out: UInt32 = 0
        for b in bytes {
            guard let n = nibble(b) else { return nil }
            out = (out << 4) | n
        }
        return out
    }

    /// Six hex digits, or three expanded RGB: for commit, blur and stored values.
    static func parseHex(_ s: String) -> UInt32? {
        let bytes = Array(hexBody(s).utf8)
        if bytes.count == 6 {
            var out: UInt32 = 0
            for b in bytes {
                guard let n = nibble(b) else { return nil }
                out = (out << 4) | n
            }
            return out
        }
        if bytes.count == 3 {
            guard let r = nibble(bytes[0]), let g = nibble(bytes[1]), let bl = nibble(bytes[2]) else { return nil }
            return ((r * 17) << 16) | ((g * 17) << 8) | (bl * 17)
        }
        return nil
    }

    /// At most six ASCII hex digits after trim and one optional # (an empty draft is valid: too
    /// short is deferred until Return or blur).
    static func isHexDraftValid(_ s: String) -> Bool {
        let bytes = Array(hexBody(s).utf8)
        return bytes.count <= 6 && bytes.allSatisfy { nibble($0) != nil }
    }

    static func formatHex(_ rgb: UInt32) -> String {
        let v = rgb & 0xFFFFFF
        return String(format: "#%02X%02X%02X", (v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF)
    }
}

/// A per-tab override choice, the five concrete presets.
enum PagePreset: String, CaseIterable, Identifiable, Sendable {
    case original, sepia, sage, dark, custom

    var id: String { rawValue }

    var name: String {
        switch self {
        case .original: Strings.pageAppearanceOriginal
        case .sepia: Strings.pageAppearanceSepia
        case .sage: Strings.pageAppearanceSage
        case .dark: Strings.pageAppearanceDark
        case .custom: Strings.pageAppearanceCustom
        }
    }

    func resolve(paper: UInt32, ink: UInt32, keepImages: Bool) -> PageTheme {
        switch self {
        case .original: .original
        case .sepia: .sepia
        case .sage: .sage
        case .dark: .dark(keepImages: keepImages)
        case .custom: .custom(paper: paper, ink: ink, keepImages: keepImages)
        }
    }
}

/// The global default page appearance, six choices.
enum PageAppearance: String, CaseIterable, Identifiable, Sendable {
    case followApp = "follow-app"
    case original, sepia, sage, dark, custom

    var id: String { rawValue }

    static func parse(_ raw: String?) -> PageAppearance? {
        guard let raw else { return nil }
        switch raw.trimmingCharacters(in: .whitespacesAndNewlines).lowercased() {
        case "follow-app", "system": return .followApp
        case "original", "light": return .original
        case "sepia": return .sepia
        case "sage": return .sage
        case "dark", "night": return .dark
        case "custom": return .custom
        default: return nil
        }
    }

    var name: String {
        switch self {
        case .followApp: Strings.pageAppearanceFollowApp
        case .original: Strings.pageAppearanceOriginal
        case .sepia: Strings.pageAppearanceSepia
        case .sage: Strings.pageAppearanceSage
        case .dark: Strings.pageAppearanceDark
        case .custom: Strings.pageAppearanceCustom
        }
    }

    func preset(appDark: Bool) -> PagePreset {
        switch self {
        case .followApp: appDark ? .dark : .original
        case .original: .original
        case .sepia: .sepia
        case .sage: .sage
        case .dark: .dark
        case .custom: .custom
        }
    }

    func resolve(appDark: Bool, paper: UInt32, ink: UInt32, keepImages: Bool) -> PageTheme {
        preset(appDark: appDark).resolve(paper: paper, ink: ink, keepImages: keepImages)
    }
}

/// The page appearance preferences in UserDefaults: the same keys as the desktop's config.
enum PageThemePrefs {
    static let themeKey = "page-theme"
    static let legacyDarkKey = "dark-pages"
    static let paperKey = "page-paper"
    static let inkKey = "page-ink"
    static let keepImagesKey = "preserve-images"
    /// Posted on the main thread when this app saves the appearance or custom colours, so views
    /// reading the defaults update in the same frame.
    static let didChange = Notification.Name("PageThemePrefsDidChange")

    static var appearance: PageAppearance {
        let d = UserDefaults.standard
        if let raw = d.string(forKey: themeKey), let a = PageAppearance.parse(raw) { return a }
        return d.bool(forKey: legacyDarkKey) ? .dark : .original
    }

    /// Writes page-theme (removed for Original) and clears the legacy dark-pages switch in one save.
    static func saveAppearance(_ a: PageAppearance) {
        let d = UserDefaults.standard
        if a == .original {
            d.removeObject(forKey: themeKey)
        } else {
            d.set(a.rawValue, forKey: themeKey)
        }
        d.removeObject(forKey: legacyDarkKey)
        NotificationCenter.default.post(name: didChange, object: nil)
    }

    static var customPaper: UInt32 {
        UserDefaults.standard.string(forKey: paperKey).flatMap(PageTheme.parseHex) ?? PageTheme.defaultCustomPaper
    }

    static var customInk: UInt32 {
        UserDefaults.standard.string(forKey: inkKey).flatMap(PageTheme.parseHex) ?? PageTheme.defaultCustomInk
    }

    /// Saves the custom pair, omitting values equal to the default pair.
    static func saveCustom(paper: UInt32, ink: UInt32) {
        let d = UserDefaults.standard
        if paper == PageTheme.defaultCustomPaper {
            d.removeObject(forKey: paperKey)
        } else {
            d.set(PageTheme.formatHex(paper), forKey: paperKey)
        }
        if ink == PageTheme.defaultCustomInk {
            d.removeObject(forKey: inkKey)
        } else {
            d.set(PageTheme.formatHex(ink), forKey: inkKey)
        }
        NotificationCenter.default.post(name: didChange, object: nil)
    }

    /// Keep image colours on dark pages: absent means on.
    static var keepImages: Bool {
        UserDefaults.standard.object(forKey: keepImagesKey) as? Bool ?? true
    }

    /// The app's effective dark appearance from its Appearance setting (0 System, 1 Light, 2 Dark).
    static func appDark(systemDark: Bool) -> Bool {
        switch UserDefaults.standard.integer(forKey: Appearance.key) {
        case 1: return false
        case 2: return true
        default: return systemDark
        }
    }

    static func defaultTheme(appDark: Bool) -> PageTheme {
        appearance.resolve(appDark: appDark, paper: customPaper, ink: customInk, keepImages: keepImages)
    }

    static func resolve(override: PagePreset?, appDark: Bool) -> PageTheme {
        if let override {
            return override.resolve(paper: customPaper, ink: customInk, keepImages: keepImages)
        }
        return defaultTheme(appDark: appDark)
    }
}
