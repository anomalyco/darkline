// Made by scripts/mobile-theme.sh from Verdigris and msg-bot's palette: edit the script, not this.

/// The theme colours: each one's id (the setting's value), its name, its primary in light and dark
/// (sRGB), what's on it, and its accent in light and dark.
enum ThemeColor: String, CaseIterable, Identifiable, Sendable {
    case verdigris, harbor, lagoon, sage, lavender, rose, clay, slate, heather

    var id: String { rawValue }

    var name: String {
        switch self {
        case .verdigris: Strings.themeColourVerdigris
        case .harbor: Strings.themeColourHarbor
        case .lagoon: Strings.themeColourLagoon
        case .sage: Strings.themeColourSage
        case .lavender: Strings.themeColourLavender
        case .rose: Strings.themeColourRose
        case .clay: Strings.themeColourClay
        case .slate: Strings.themeColourSlate
        case .heather: Strings.themeColourHeather
        }
    }

    var light: UInt32 {
        switch self {
        case .verdigris: 0x218467
        case .harbor: 0x4075AA
        case .lagoon: 0x208085
        case .sage: 0x4C7F5E
        case .lavender: 0x7167A8
        case .rose: 0x995C74
        case .clay: 0x9B6049
        case .slate: 0x627389
        case .heather: 0x82668A
        }
    }

    var dark: UInt32 {
        switch self {
        case .verdigris: 0x006F53
        case .harbor: 0x2C6194
        case .lagoon: 0x006C70
        case .sage: 0x386A4B
        case .lavender: 0x5D5292
        case .rose: 0x834860
        case .clay: 0x864C36
        case .slate: 0x4F5F74
        case .heather: 0x6D5276
        }
    }

    var accentLight: UInt32 {
        switch self {
        case .verdigris: 0x0A7659
        case .harbor: 0x32669A
        case .lagoon: 0x007176
        case .sage: 0x3E7050
        case .lavender: 0x635898
        case .rose: 0x894E66
        case .clay: 0x8C523B
        case .slate: 0x54657A
        case .heather: 0x73577B
        }
    }

    var accentDark: UInt32 {
        switch self {
        case .verdigris: 0x3FCFA4
        case .harbor: 0x8CC3FC
        case .lagoon: 0x77CFD3
        case .sage: 0x97CDA9
        case .lavender: 0xBCB3FA
        case .rose: 0xEAA7C0
        case .clay: 0xEDAC93
        case .slate: 0xADC0D8
        case .heather: 0xD0B1D9
        }
    }

    var ink: UInt32 { 0xFFFFFF }

    /// Black and white's accent in light and dark: Rune's ink, and a graphite that holds on white paper.
    static let monoAccentLight: UInt32 = 0x242424
    static let monoAccentDark: UInt32 = 0x8C8C8C
}
