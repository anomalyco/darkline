import SwiftUI
import UIKit

/// The few colours the app draws itself; the rest is the system's. Highlights follow the paper,
/// independently of the app's appearance. On white they use the desktop theme's light scales:
/// search hits amber 9 at 40%, the current hit ember 9 at 45%, the selection the accent at 28%
/// (Black and white's light one, its ink).
/// The theme's own colours are the asset catalog's, made by scripts/mobile-theme.sh from Rune's.
enum Palette {
    /// What marks the selection and focus: the theme colour's accent in light's tone (it marks
    /// paper), or Black and white's, neutral: Rune's ink in light, in dark a graphite that holds
    /// on white paper (3.36:1) as on the chrome (3.38:1 or more). UIKit views read it when they draw
    /// and again on `ThemeColor.didChange`; SwiftUI views read it through `WithThemeColor`.
    static var accent: UIColor { accent(ThemeColor.chosen) }
    static func accent(_ c: ThemeColor?) -> UIColor { c.map { ThemeColor.rgb($0.accentLight) } ?? mono }
    private static let mono = UIColor { ThemeColor.rgb($0.userInterfaceStyle == .dark ? ThemeColor.monoAccentDark : ThemeColor.monoAccentLight) }
    /// The accent where light or dark can differ from the app's (reading mode's themes): the theme
    /// colour's light or dark accent, Black and white's ink or graphite.
    static var adaptiveAccent: UIColor { ThemeColor.chosen.map { c in UIColor { $0.userInterfaceStyle == .dark ? ThemeColor.rgb(c.accentDark) : ThemeColor.rgb(c.accentLight) } } ?? mono }
    /// The current page's ring: the app's tint (Rune's text), or the theme colour's accent.
    static var current: UIColor { ThemeColor.chosen.map { c in UIColor { $0.userInterfaceStyle == .dark ? ThemeColor.rgb(c.accentDark) : ThemeColor.rgb(c.accentLight) } } ?? .tintColor }
    /// The primary action's fill without a theme colour (Rune's contrast) and what's on it: views
    /// take `primaryTint()`, `onPrimaryInk()` and the like, the theme colour's when one is chosen.
    static let contrast = UIColor(named: "Contrast")!
    static let onContrast = UIColor(named: "OnContrast")!
    static let paper = UIColor.white
    /// The dark-page accent: the theme colour's dark accent, or the core's night ink.
    static var darkPageAccent: UIColor { ThemeColor.chosen.map { ThemeColor.rgb($0.accentDark) } ?? ThemeColor.rgb(PageTheme.darkInk) }
    /// Behind the pages: a ground for white paper in light, dim in dark.
    static let canvas = UIColor { $0.userInterfaceStyle == .dark ? UIColor(white: 0.07, alpha: 1) : UIColor(white: 0.93, alpha: 1) }
    static let hit = UIColor(red: 1.0, green: 0.773, blue: 0.239, alpha: 0.40)
    static let currentHit = UIColor(red: 0.969, green: 0.420, blue: 0.082, alpha: 0.45)
    static var selection: UIColor { (ThemeColor.chosen == nil ? ThemeColor.rgb(ThemeColor.monoAccentLight) : accent).withAlphaComponent(0.28) }
    /// Markup colours, the desktop's six (apps/desktop/src/edit/markup.rs, the theme's light scales:
    /// annotations sit on paper in both appearances): highlights and notes take a colour's step 9,
    /// highlights at 40% as search hits are; ink, shapes, lines and text its step 11, opaque.
    enum Markup: String, CaseIterable, Identifiable, Sendable {
        case yellow, green, blue, purple, red, black
        var id: String { rawValue }

        /// Step 9 (solaris, apple, blue, lilac, ember, ink).
        private var light: UInt32 {
            switch self {
            case .yellow: 0xFFDC17
            case .green: 0x12C905
            case .blue: 0x0091FF
            case .purple: 0xA753AE
            case .red: 0xFC533A
            case .black: 0x8B8E8E
            }
        }

        /// Step 11.
        private var deep: UInt32 {
            switch self {
            case .yellow: 0x917500
            case .green: 0x008600
            case .blue: 0x0069DB
            case .purple: 0x95429C
            case .red: 0xDA3319
            case .black: 0x636565
            }
        }

        private static func rgb(_ v: UInt32) -> (Float, Float, Float) {
            (Float(v >> 16 & 0xFF) / 255, Float(v >> 8 & 0xFF) / 255, Float(v & 0xFF) / 255)
        }

        /// The colour as ink, shapes and text take it (and its swatch).
        var color: UIColor {
            let (r, g, b) = Self.rgb(deep)
            return UIColor(red: CGFloat(r), green: CGFloat(g), blue: CGFloat(b), alpha: 1)
        }

        var name: String {
            switch self {
            case .yellow: Strings.colourYellow
            case .green: Strings.colourGreen
            case .blue: Strings.colourBlue
            case .purple: Strings.colourPurple
            case .red: Strings.colourRed
            case .black: Strings.colourBlack
            }
        }

        /// A mark's look in this colour, as the desktop draws it.
        func style(_ kind: DocumentEdit.Kind, width: Float = 2) -> DocumentEdit.Style {
            let soft = kind == .highlight || kind == .note
            let (r, g, b) = Self.rgb(soft ? light : deep)
            return DocumentEdit.Style(red: r, green: g, blue: b, opacity: kind == .highlight ? 0.4 : 1, width: width)
        }
    }

    /// A form's fields to fill: a faint tint of the accent; the one typed in, outlined.
    static var field: UIColor { accent.withAlphaComponent(0.08) }
    static var fieldFocus: UIColor { accent }
    /// Paper with that tint over it: what covers a field's value while it's typed over.
    static var fieldPaper: UIColor {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        accent.getRed(&r, green: &g, blue: &b, alpha: &a)
        return UIColor(red: 0.92 + 0.08 * r, green: 0.92 + 0.08 * g, blue: 0.92 + 0.08 * b, alpha: 1)
    }

    /// The selection's handles: its colour, solid.
    static var handle: UIColor { accent }

    /// The neutral chrome colours, made higher contrast at Accessibility ▸ Increase Contrast as
    /// Rune's Kit does: muted and faint text and icons mix half toward primary text, and borders a
    /// third, while normal contrast keeps the asset catalog's colours unchanged.
    static let textMuted = UIColor { traits in
        let base = UIColor(resource: .textMuted).resolvedColor(with: traits)
        guard traits.accessibilityContrast == .high else { return base }
        return mix(base, UIColor.label.resolvedColor(with: traits), 0.5)
    }
    static let textFaint = UIColor { traits in
        let base = UIColor(resource: .textFaint).resolvedColor(with: traits)
        guard traits.accessibilityContrast == .high else { return base }
        return mix(base, UIColor.label.resolvedColor(with: traits), 0.5)
    }
    static let icon = UIColor { traits in
        let base = UIColor(resource: .icon).resolvedColor(with: traits)
        guard traits.accessibilityContrast == .high else { return base }
        return mix(base, UIColor.label.resolvedColor(with: traits), 0.5)
    }
    static let border = UIColor { traits in
        let base = UIColor(resource: .border).resolvedColor(with: traits)
        guard traits.accessibilityContrast == .high else { return base }
        return mix(base, UIColor.label.resolvedColor(with: traits), 1.0 / 3.0)
    }
    static let borderStrong = UIColor { traits in
        let base = UIColor(resource: .borderStrong).resolvedColor(with: traits)
        guard traits.accessibilityContrast == .high else { return base }
        return mix(base, UIColor.label.resolvedColor(with: traits), 1.0 / 3.0)
    }

    private static func mix(_ a: UIColor, _ b: UIColor, _ amount: CGFloat) -> UIColor {
        var ar: CGFloat = 0, ag: CGFloat = 0, ab: CGFloat = 0, aa: CGFloat = 0
        var br: CGFloat = 0, bg: CGFloat = 0, bb: CGFloat = 0, ba: CGFloat = 0
        guard a.getRed(&ar, green: &ag, blue: &ab, alpha: &aa), b.getRed(&br, green: &bg, blue: &bb, alpha: &ba) else { return a }
        return UIColor(red: ar + (br - ar) * amount, green: ag + (bg - ag) * amount, blue: ab + (bb - ab) * amount, alpha: aa + (ba - aa) * amount)
    }
}

/// The theme colour (Settings ▸ Theme colour, `theme-color`; Verdigris by default, none for Black and
/// white, as without one): its
/// primary fills the main actions and the switches (`primaryTint()`, `controlTint()`, white on it);
/// its accent marks the selection, focus and the current page (`Palette.accent`). Each window's root
/// reads the setting into the environment, so a change shows at once, in its sheets too.
extension ThemeColor {
    static let key = "theme-color"
    /// The setting's value for Black and white, no theme colour.
    static let blackAndWhite = "black-and-white"

    /// The colour chosen, read now.
    static var chosen: ThemeColor? { from(UserDefaults.standard.string(forKey: key)) }

    /// The colour a setting's value means: Verdigris for none (a fresh install) or one this version
    /// doesn't know, no colour for Black and white.
    static func from(_ id: String?) -> ThemeColor? { id == blackAndWhite ? nil : id.flatMap(ThemeColor.init(rawValue:)) ?? .verdigris }

    /// Posted on the main thread when the colour chosen changes, so the UIKit views that drew with
    /// its accent recolour on the next frame (without an implicit fade).
    static let didChange = Notification.Name("ThemeColorDidChange")
    @MainActor private static var last = chosen

    /// Watches the setting, once, at launch: Settings writes it through `@AppStorage`.
    @MainActor static func watch() {
        NotificationCenter.default.addObserver(forName: UserDefaults.didChangeNotification, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated {
                guard chosen != last else { return }
                last = chosen
                NotificationCenter.default.post(name: didChange, object: nil)
            }
        }
    }

    /// Runs `recolour` now and again whenever the colour changes, with layer animations off.
    @MainActor static func observe(_ owner: AnyObject, _ recolour: @escaping @MainActor () -> Void) {
        recolour()
        // Removed with its owner (the associated Observer), so it never outlives it.
        let token = NotificationCenter.default.addObserver(forName: didChange, object: nil, queue: .main) { _ in
            MainActor.assumeIsolated {
                CATransaction.begin()
                CATransaction.setDisableActions(true)
                recolour()
                CATransaction.commit()
            }
        }
        objc_setAssociatedObject(owner, &observerKey, Observer(token), .OBJC_ASSOCIATION_RETAIN)
    }

    static func rgb(_ v: UInt32) -> UIColor {
        UIColor(red: CGFloat(v >> 16 & 0xFF) / 255, green: CGFloat(v >> 8 & 0xFF) / 255, blue: CGFloat(v & 0xFF) / 255, alpha: 1)
    }

    /// Its primary, light or dark as the view is.
    var fill: UIColor { UIColor { $0.userInterfaceStyle == .dark ? Self.rgb(dark) : Self.rgb(light) } }
    var onFill: UIColor { Self.rgb(ink) }
}

extension EnvironmentValues {
    @Entry var themeColor: ThemeColor?
}

/// Removes its observer when its owner goes.
private final class Observer {
    let token: NSObjectProtocol
    init(_ token: NSObjectProtocol) { self.token = token }
    deinit { NotificationCenter.default.removeObserver(token) }
}

nonisolated(unsafe) private var observerKey: UInt8 = 0

extension Palette {
    /// The main action's fill: the theme colour, else Rune's contrast; and what's on it.
    static func primary(_ c: ThemeColor?) -> Color { Color(c?.fill ?? contrast) }
    static func onPrimary(_ c: ThemeColor?) -> Color { Color(c?.onFill ?? onContrast) }
    /// Switches: the theme colour, else Black and white's neutral fill (`#242424` in light,
    /// `#8C8C8C` graphite in dark so the system's white knob stays legible at 3.36:1 instead of
    /// white-on-white over `contrast`'s near-white dark fill).
    static func control(_ c: ThemeColor?) -> Color { Color(c?.fill ?? mono) }
}

/// `content` built with the theme colour read through `@Environment`, so it follows a change at
/// once: a custom ShapeStyle reading the same value isn't resolved again when only it changes.
struct WithThemeColor<Content: View>: View {
    @Environment(\.themeColor) private var colour
    let content: (ThemeColor?) -> Content

    var body: some View { content(colour) }
}

extension View {
    func primaryTint() -> some View { WithThemeColor { self.tint(Palette.primary($0)) } }
    func onPrimaryTint() -> some View { WithThemeColor { self.tint(Palette.onPrimary($0)) } }
    func onPrimaryInk() -> some View { WithThemeColor { self.foregroundStyle(Palette.onPrimary($0)) } }
    func primaryBackground(in shape: some Shape) -> some View { WithThemeColor { self.background(Palette.primary($0), in: shape) } }
    func controlTint() -> some View { WithThemeColor { self.tint(Palette.control($0)) } }
    /// The accent as ink on the chrome: a theme colour's in the appearance's tone (its light accent,
    /// made for paper, is under 3:1 on the dark sheets), Black and white's ink or graphite.
    func accentInk() -> some View { WithThemeColor { _ in self.foregroundStyle(Color(Palette.adaptiveAccent)) } }
}
