import SwiftUI
import UIKit

/// Settings (Home's gear; docs: first start, Home and Settings, direction A): the desktop's groups
/// in the platform's grouped list, switches in the main action's colour (the theme colour's when one
/// is chosen: `controlTint()`, on the switches alone). On iPad the groups on the left and
/// the one picked on the right. Each setting is the one the app already keeps (the reader's Dim
/// pages and Fit are the same values as its menu's).
struct SettingsView: View {
    enum Pane: Hashable, CaseIterable, Identifiable {
        case general, reading, sounds, signatures, stamps, troubleshooting, about

        var id: Self { self }

        var title: String {
            switch self {
            case .general: Strings.general
            case .reading: Strings.reading
            case .sounds: Strings.sounds
            case .signatures: Strings.signatures
            case .stamps: Strings.stampsSettings
            case .troubleshooting: Strings.troubleshooting
            case .about: Strings.about
            }
        }

        var symbol: String {
            switch self {
            case .general: "gearshape"
            case .reading: "book"
            case .sounds: "speaker.wave.2"
            case .signatures: "signature"
            case .stamps: "seal"
            case .troubleshooting: "stethoscope"
            case .about: "info.circle"
            }
        }
    }

    /// Opened by Change page colours…: show the custom colour editor without changing the default.
    var revealCustomColours = false
    var anyDocumentUsesCustom = false
    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.dismiss) private var dismiss
    @State private var picked: Pane?

    init(revealCustomColours: Bool = false, anyDocumentUsesCustom: Bool = false) {
        self.revealCustomColours = revealCustomColours
        self.anyDocumentUsesCustom = anyDocumentUsesCustom
        _picked = State(initialValue: revealCustomColours ? .reading : .general)
    }

    var body: some View {
        Group {
            if sizeClass == .regular {
                NavigationSplitView {
                    List(Pane.allCases, selection: $picked) { Label($0.title, systemImage: $0.symbol) }
                        .navigationTitle(Strings.settings)
                        .toolbar { done }
                } detail: {
                    NavigationStack {
                        Form {
                            PaneSection(pane: picked ?? .general, titled: false,
                                        revealCustomColours: revealCustomColours,
                                        anyDocumentUsesCustom: anyDocumentUsesCustom)
                        }
                            .navigationTitle((picked ?? .general).title)
                            .navigationBarTitleDisplayMode(.inline)
                    }
                }
            } else if revealCustomColours {
                // Opened by Change page colours…: show just the Reading pane, editor visible.
                NavigationStack {
                    Form {
                        PaneSection(pane: .reading,
                                    revealCustomColours: true,
                                    anyDocumentUsesCustom: anyDocumentUsesCustom)
                    }
                        .navigationTitle(Pane.reading.title)
                        .navigationBarTitleDisplayMode(.inline)
                        .toolbar { done }
                }
            } else {
                NavigationStack {
                    Form {
                        ForEach(Pane.allCases) {
                            PaneSection(pane: $0,
                                        revealCustomColours: revealCustomColours,
                                        anyDocumentUsesCustom: anyDocumentUsesCustom)
                        }
                    }
                        .navigationTitle(Strings.settings)
                        .navigationBarTitleDisplayMode(.inline)
                        .toolbar { done }
                }
            }
        }
        .tint(Color.accentColor)
    }

    private var done: some ToolbarContent {
        ToolbarItem(placement: .confirmationAction) { Button(Strings.done) { dismiss() } }
    }
}

/// One group's rows.
private struct PaneSection: View {
    let pane: SettingsView.Pane
    /// The pane's name over its group: the iPad's detail names it in its bar, so it leaves it out.
    var titled = true
    var revealCustomColours = false
    var anyDocumentUsesCustom = false
    @AppStorage(Appearance.key) private var appearance = 0
    @AppStorage(PageThemePrefs.keepImagesKey) private var keepImages = true
    @AppStorage("dim-pages") private var dim = false
    @AppStorage("fit-page") private var fitPage = false
    @AppStorage(ScreenOn.key) private var screenOn = false
    // Missing means on, but Play sounds (Feedback's).
    @AppStorage(Feedback.soundsKey) private var sounds = false
    @AppStorage(Feedback.pageAddedSoundKey) private var pageAddedSound = true
    @AppStorage(DocumentScripts.beepKey) private var scriptBeeps = true
    @AppStorage(DocumentScripts.key) private var scripts = true
    @AppStorage(MediaPlayback.enabledKey) private var media = true
    @AppStorage(Model3DDriver.enabledKey) private var models3D = true
    @AppStorage(Feedback.hapticsKey) private var haptics = true
    @AppStorage(DebugLog.key) private var debugLogs = false
    @State private var nothingLogged = false
    /// Format switches changed here: the registry is asked again on the next body.
    @State private var formatsTick = 0
    private let signatures = SignatureLibrary.shared

    /// The registered built-in formats and whether each is on now.
    private var builtinFormats: [Core.FormatInfo] {
        _ = formatsTick
        return Core.formats()?.formats ?? []
    }

    var body: some View {
        switch pane {
        case .general:
            section {
                Picker(Strings.appearance, selection: $appearance) {
                    Text(Strings.appearanceSystem).tag(0)
                    Text(Strings.appearanceLight).tag(1)
                    Text(Strings.appearanceDark).tag(2)
                }
                ThemeColorRow()
                // iOS keeps the app's language on its page in the system's Settings.
                Button {
                    if let url = URL(string: UIApplication.openSettingsURLString) { UIApplication.shared.open(url) }
                } label: {
                    LabeledContent(Strings.language) {
                        HStack(spacing: 6) {
                            Text(Self.language)
                            Image(systemName: "arrow.up.forward").font(.footnote.weight(.semibold)).accessibilityHidden(true)
                        }
                    }
                }
                .foregroundStyle(.primary)
            }
            Section(Strings.settingsActiveContent) {
                Toggle(isOn: $scripts) {
                    Text(Strings.scriptsSetting)
                    Text(Strings.scriptsSettingAbout)
                }
                .controlTint()
                .accessibilityIdentifier("scripts-switch")
                Toggle(isOn: $media) {
                    Text(Strings.settingsMedia)
                    Text(Strings.settingsMediaAbout)
                }
                .controlTint()
                .accessibilityIdentifier("media-switch")
                Toggle(isOn: $models3D) {
                    Text(Strings.settings3d)
                    Text(Strings.settings3dAbout)
                }
                .controlTint()
                .accessibilityIdentifier("models-3d-switch")
            }
            // The built-in read-only formats, each switched on or off (hidden when this build has none).
            let formats = builtinFormats
            if !formats.isEmpty {
                Section {
                    ForEach(formats) { f in
                        Toggle(isOn: Binding(get: { f.enabled }, set: { on in
                            Core.setFormatEnabled(code: f.code, enabled: on)
                            formatsTick &+= 1
                        })) {
                            Text(f.name)
                            Text(Strings.formatReadOnlyDesc(f.name))
                        }
                        .controlTint()
                        .accessibilityIdentifier("format-\(f.code)-switch")
                    }
                } header: {
                    Text(Strings.pluginsBuiltinFormats)
                }
            }
        case .reading:
            section {
                PageAppearanceEditor(revealCustomColours: revealCustomColours, anyDocumentUsesCustom: anyDocumentUsesCustom)
            }
            Section {
                Toggle(isOn: $keepImages) {
                    Text(Strings.keepImageColours)
                    Text(Strings.keepImageColoursAbout)
                }
                .controlTint()
                .accessibilityIdentifier("keep-image-colours-switch")
                Toggle(isOn: $dim) {
                    Text(Strings.dimPages)
                    Text(Strings.dimPagesAbout)
                }
                .controlTint()
                .accessibilityIdentifier("dim-pages-switch")
                Picker(Strings.fit, selection: $fitPage) {
                    Text(Strings.fitWidthChoice).tag(false)
                    Text(Strings.fitPageChoice).tag(true)
                }
                Toggle(Strings.keepScreenOn, isOn: $screenOn)
                    .controlTint()
                    .onChange(of: screenOn) { ScreenOn.update() }
            }
        case .sounds:
            section {
                Toggle(isOn: $sounds) {
                    Text(Strings.playSounds)
                    Text(Strings.playSoundsAbout)
                }
                .controlTint()
                // Only while sounds play; there at once, as the switch flips.
                if sounds {
                    Toggle(isOn: $pageAddedSound) {
                        Text(Strings.soundPageAdded)
                        Text(Strings.soundPageAddedAbout)
                    }
                    .controlTint()
                    Toggle(isOn: $scriptBeeps) {
                        Text(Strings.soundsBeep)
                        Text(Strings.soundsBeepAbout)
                    }
                    .controlTint()
                }
                Toggle(isOn: $haptics) {
                    Text(Strings.haptics)
                    Text(Strings.hapticsAbout)
                }
                .controlTint()
            }
            .transaction { $0.animation = nil }
        case .signatures:
            section {
                NavigationLink {
                    SavedSignatures(library: signatures)
                } label: {
                    VStack(alignment: .leading, spacing: 2) {
                        Text(Strings.savedSignatures)
                        Text(signatures.saved.isEmpty ? Strings.noSignatures : Strings.signaturesKept(signatures.saved.count))
                            .font(.footnote)
                            .foregroundStyle(.secondary)
                    }
                }
            }
        case .stamps:
            StampsSection(title: titled ? pane.title : nil)
        case .troubleshooting:
            section {
                Toggle(isOn: $debugLogs) {
                    Text(Strings.debugLogs)
                    Text(Strings.debugLogsAbout)
                }
                .controlTint()
                .onChange(of: debugLogs) { _, on in if on { DebugLog.started() } }
                if DebugLog.hasContent {
                    ShareLink(item: DebugLog.url) { Text(Strings.shareLog) }
                } else {
                    Button(Strings.shareLog) { nothingLogged = true }
                }
            }
            .alert(Strings.logEmpty, isPresented: $nothingLogged) { Button(Strings.ok) {} }
        case .about:
            section {
                LabeledContent(Strings.version) { Text(About.version).monospacedDigit().textSelection(.enabled) }
                NavigationLink(Strings.licences) { Licences() }
            }
        }
    }

    /// A group under the pane's name, or without it (`titled`).
    private func section<Content: View>(@ViewBuilder _ content: () -> Content) -> some View {
        Section { content() } header: { if titled { Text(pane.title) } }
    }

    /// The app's language, in itself (as the system's Settings names it).
    private static var language: String {
        let code = Bundle.main.preferredLocalizations.first ?? "en"
        return Locale(identifier: code).localizedString(forIdentifier: code).map { $0.prefix(1).uppercased() + $0.dropFirst() } ?? code
    }
}

/// Page appearance and the Custom colours editor, in Settings ▸ Reading. The grid is the global
/// default; Change page colours… reveals the editor without changing that default.
private struct PageAppearanceEditor: View {
    let revealCustomColours: Bool
    let anyDocumentUsesCustom: Bool

    @Environment(\.dynamicTypeSize) private var dynamicTypeSize
    @AppStorage(PageThemePrefs.themeKey) private var themeRaw = ""
    @AppStorage(PageThemePrefs.legacyDarkKey) private var legacyDark = false
    @State private var paperRGB: UInt32
    @State private var inkRGB: UInt32
    @State private var paperDraft: String
    @State private var inkDraft: String
    @State private var paperError = false
    @State private var inkError = false

    init(revealCustomColours: Bool, anyDocumentUsesCustom: Bool) {
        self.revealCustomColours = revealCustomColours
        self.anyDocumentUsesCustom = anyDocumentUsesCustom
        let paper = PageThemePrefs.customPaper
        let ink = PageThemePrefs.customInk
        _paperRGB = State(initialValue: paper)
        _inkRGB = State(initialValue: ink)
        _paperDraft = State(initialValue: PageTheme.formatHex(paper))
        _inkDraft = State(initialValue: PageTheme.formatHex(ink))
    }

    private var appearance: PageAppearance {
        PageAppearance.parse(themeRaw) ?? (legacyDark ? .dark : .original)
    }

    private var showCustom: Bool {
        appearance == .custom || anyDocumentUsesCustom || revealCustomColours
    }

    private var columns: [GridItem] {
        let count = dynamicTypeSize.isAccessibilitySize ? 2 : 3
        return Array(repeating: GridItem(.flexible(), spacing: 10, alignment: .top), count: count)
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(Strings.pageAppearance)
            LazyVGrid(columns: columns, alignment: .leading, spacing: 12) {
                ForEach(PageAppearance.allCases) { choice in
                    PageAppearanceCard(
                        choice: choice,
                        theme: choice.preset(appDark: false).resolve(paper: paperRGB, ink: inkRGB, keepImages: true),
                        on: appearance == choice
                    ) { choose(choice) }
                }
            }
            .accessibilityElement(children: .contain)
            Text(Strings.pageAppearanceAbout)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if showCustom {
                Divider()
                customColours
            }
        }
        .padding(.vertical, 4)
        .onChange(of: paperDraft) { _, v in paperChanged(v) }
        .onChange(of: inkDraft) { _, v in inkChanged(v) }
    }

    @ViewBuilder
    private var customColours: some View {
        VStack(alignment: .leading, spacing: 12) {
            Text(Strings.pageColours)
                .font(.headline)
            LazyVGrid(columns: Array(repeating: GridItem(.fixed(44), spacing: 4, alignment: .center), count: 6), alignment: .leading, spacing: 8) {
                ForEach(PageTheme.customSwatches) { swatchButton($0) }
            }
            .accessibilityElement(children: .contain)
            HexColourRow(title: Strings.pageColoursPaper,
                         draft: $paperDraft,
                         color: paperColorBinding,
                         error: paperError,
                         onCommit: commitPaper,
                         onRevert: revertPaper)
            HexColourRow(title: Strings.pageColoursText,
                         draft: $inkDraft,
                         color: inkColorBinding,
                         error: inkError,
                         onCommit: commitInk,
                         onRevert: revertInk)
            if let ratio = lowContrastRatio {
                VStack(alignment: .leading, spacing: 6) {
                    Label(Strings.pageColoursLowContrast(PageTheme.formatContrastFloor(ratio)), systemImage: "exclamationmark.circle")
                        .font(.footnote)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                    Button(Strings.pageColoursImprove) { improve() }
                        .font(.footnote.weight(.semibold))
                        .accessibilityIdentifier("page-colours-improve")
                }
            }
        }
    }

    private func swatchButton(_ swatch: PageTheme.Swatch) -> some View {
        let on = paperRGB == swatch.paper && inkRGB == swatch.ink
        return Button { chooseSwatch(swatch) } label: {
            ZStack {
                Circle().fill(Color(uiColor: ThemeColor.rgb(swatch.paper)))
                Circle().fill(Color(uiColor: ThemeColor.rgb(swatch.ink))).frame(width: 12, height: 12)
            }
            .frame(width: 32, height: 32)
            .overlay(Circle().strokeBorder(Color(uiColor: Palette.borderStrong), lineWidth: 1))
            .padding(4)
            .overlay(Circle().strokeBorder(on ? Color.primary : Color.clear, lineWidth: 2))
            .frame(width: 44, height: 44)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(swatch.name)
        .accessibilityAddTraits(on ? [.isButton, .isSelected] : .isButton)
    }

    private var contrastPair: (paper: UInt32, ink: UInt32)? {
        guard !paperError, !inkError,
              let p = PageTheme.parseHexExact(paperDraft),
              let i = PageTheme.parseHexExact(inkDraft) else { return nil }
        return (p, i)
    }

    /// The contrast ratio only while both fields are valid and it is below the floor.
    private var lowContrastRatio: Float? {
        guard let pair = contrastPair else { return nil }
        let ratio = PageTheme.contrast(paper: pair.paper, ink: pair.ink)
        return ratio < PageTheme.minContrast ? ratio : nil
    }

    private var paperColorBinding: Binding<Color> {
        Binding(
            get: { Color(uiColor: ThemeColor.rgb(paperRGB)) },
            set: { c in if let rgb = Self.rgb(c) { setPaper(rgb) } }
        )
    }

    private var inkColorBinding: Binding<Color> {
        Binding(
            get: { Color(uiColor: ThemeColor.rgb(inkRGB)) },
            set: { c in if let rgb = Self.rgb(c) { setInk(rgb) } }
        )
    }

    private func choose(_ choice: PageAppearance) {
        themeRaw = choice == .original ? "" : choice.rawValue
        legacyDark = false
        PageThemePrefs.saveAppearance(choice)
    }

    private func chooseSwatch(_ swatch: PageTheme.Swatch) {
        setPair(paper: swatch.paper, ink: swatch.ink)
    }

    private func setPair(paper: UInt32, ink: UInt32) {
        paperRGB = paper
        inkRGB = ink
        paperDraft = PageTheme.formatHex(paper)
        inkDraft = PageTheme.formatHex(ink)
        paperError = false
        inkError = false
        save()
    }

    private func setPaper(_ rgb: UInt32) {
        paperRGB = rgb
        paperDraft = PageTheme.formatHex(rgb)
        paperError = false
        save()
    }

    private func setInk(_ rgb: UInt32) {
        inkRGB = rgb
        inkDraft = PageTheme.formatHex(rgb)
        inkError = false
        save()
    }

    private func paperChanged(_ value: String) {
        guard PageTheme.isHexDraftValid(value) else {
            paperError = true
            return
        }
        paperError = false
        if let rgb = PageTheme.parseHexExact(value), rgb != paperRGB {
            paperRGB = rgb
            save()
        }
    }

    private func inkChanged(_ value: String) {
        guard PageTheme.isHexDraftValid(value) else {
            inkError = true
            return
        }
        inkError = false
        if let rgb = PageTheme.parseHexExact(value), rgb != inkRGB {
            inkRGB = rgb
            save()
        }
    }

    private func commitPaper() {
        guard let rgb = PageTheme.parseHex(paperDraft) else {
            paperError = true
            return
        }
        paperError = false
        if rgb != paperRGB { paperRGB = rgb; save() }
        let hex = PageTheme.formatHex(rgb)
        if paperDraft != hex { paperDraft = hex }
    }

    private func commitInk() {
        guard let rgb = PageTheme.parseHex(inkDraft) else {
            inkError = true
            return
        }
        inkError = false
        if rgb != inkRGB { inkRGB = rgb; save() }
        let hex = PageTheme.formatHex(rgb)
        if inkDraft != hex { inkDraft = hex }
    }

    private func revertPaper() {
        paperDraft = PageTheme.formatHex(paperRGB)
        paperError = false
    }

    private func revertInk() {
        inkDraft = PageTheme.formatHex(inkRGB)
        inkError = false
    }

    private func improve() {
        guard let pair = contrastPair else { return }
        let improved = PageTheme.improveInk(paper: pair.paper, ink: pair.ink)
        paperRGB = pair.paper
        inkRGB = improved
        paperDraft = PageTheme.formatHex(pair.paper)
        inkDraft = PageTheme.formatHex(improved)
        paperError = false
        inkError = false
        save()
    }

    private func save() {
        PageThemePrefs.saveCustom(paper: paperRGB, ink: inkRGB)
    }

    private static func rgb(_ color: Color) -> UInt32? {
        let ui = UIColor(color)
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        guard ui.getRed(&r, green: &g, blue: &b, alpha: &a) else { return nil }
        func byte(_ v: CGFloat) -> UInt32 { UInt32(min(max(v * 255, 0), 255).rounded()) }
        return (byte(r) << 16) | (byte(g) << 8) | byte(b)
    }
}

/// One page appearance choice: an inset Aa preview with a reserved 2pt selection ring and its name
/// below (never truncated), a radio button to VoiceOver.
private struct PageAppearanceCard: View {
    let choice: PageAppearance
    let theme: PageTheme
    let on: Bool
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            VStack(spacing: 6) {
                preview
                Text(choice.name)
                    .font(.footnote)
                    .foregroundStyle(.primary)
                    .multilineTextAlignment(.center)
                    .fixedSize(horizontal: false, vertical: true)
                    .frame(maxWidth: .infinity, minHeight: 32, alignment: .top)
            }
            .frame(maxWidth: .infinity, alignment: .top)
            .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(choice.name)
        .accessibilityAddTraits(on ? [.isButton, .isSelected] : .isButton)
        .accessibilityIdentifier("page-appearance-\(choice.rawValue)")
    }

    private var preview: some View {
        let sample = Strings.pageThemeSample
        let chars = Array(sample)
        let left = chars.count >= 2 ? String(chars[0]) : sample
        let right = chars.count >= 2 ? String(chars[1]) : sample
        return ZStack {
            if choice == .followApp {
                HStack(spacing: 0) {
                    Rectangle().fill(Color(uiColor: ThemeColor.rgb(0xFFFFFF)))
                    Rectangle().fill(Color(uiColor: ThemeColor.rgb(0x18181A)))
                }
                HStack(spacing: 0) {
                    Text(left)
                        .foregroundStyle(Color(uiColor: ThemeColor.rgb(0x000000)))
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                    Text(right)
                        .foregroundStyle(Color(uiColor: ThemeColor.rgb(0xD8D8DA)))
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                }
            } else {
                Color(uiColor: theme.paperColor)
                Text(Strings.pageThemeSample)
                    .foregroundStyle(Color(uiColor: theme.inkColor))
            }
        }
        .font(.system(size: 17, weight: .semibold))
        .frame(maxWidth: .infinity)
        .frame(height: 52)
        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
        .padding(4)
        .overlay(
            RoundedRectangle(cornerRadius: 12, style: .continuous)
                .strokeBorder(on ? Color.primary : Color.clear, lineWidth: 2)
        )
        .accessibilityHidden(true)
    }
}

/// A Paper or Text colour row: the native colour picker and a hex field applied live at six digits,
/// #RGB expanded on Return or blur, impossible drafts flagged at once.
private struct HexColourRow: View {
    let title: String
    @Binding var draft: String
    @Binding var color: Color
    let error: Bool
    let onCommit: () -> Void
    let onRevert: () -> Void
    @FocusState private var focused: Bool

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 10) {
                Text(title)
                Spacer(minLength: 8)
                ColorPicker("", selection: $color, supportsOpacity: false)
                    .labelsHidden()
                    .accessibilityLabel(title)
                TextField("#F6EEDB", text: $draft)
                    .keyboardType(.asciiCapable)
                    .textInputAutocapitalization(.characters)
                    .autocorrectionDisabled()
                    .environment(\.layoutDirection, .leftToRight)
                    .font(.body.monospaced())
                    .frame(width: 112)
                    .focused($focused)
                    .submitLabel(.done)
                    .onSubmit { onCommit() }
                    .onChange(of: focused) { _, now in if !now { onCommit() } }
                    .onKeyPress(.escape) { onRevert(); return .handled }
                    .accessibilityLabel(title)
            }
            if error {
                Label(Strings.pageColoursInvalid, systemImage: "exclamationmark.circle")
                    .font(.footnote)
                    .foregroundStyle(Color(.danger))
                    .fixedSize(horizontal: false, vertical: true)
            }
        }
    }
}

/// The theme colour: Black and white (the main button's colour without one), then Verdigris and msg-bot's palette, a 44 pt
/// swatch each, the one chosen ringed in the text colour. It applies at once, through the window's root.
private struct ThemeColorRow: View {
    @AppStorage(ThemeColor.key) private var chosen: String?

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            Text(Strings.themeColour)
            // Ten, five to a row: an adaptive grid fitted nine on the iPad and left the tenth alone.
            LazyVGrid(columns: Array(repeating: GridItem(.fixed(44), spacing: 0), count: 5), alignment: .leading, spacing: 0) {
                swatch(nil)
                ForEach(ThemeColor.allCases) { swatch($0) }
            }
            .padding(.leading, -6)
            .accessibilityElement(children: .contain)
            .accessibilityLabel(Strings.themeColour)
        }
        .padding(.vertical, 4)
    }

    private func swatch(_ c: ThemeColor?) -> some View {
        let on = c == ThemeColor.from(chosen)
        return Button {
            chosen = c?.rawValue ?? ThemeColor.blackAndWhite
        } label: {
            Circle()
                .fill(Color(c?.fill ?? Palette.contrast))
                .overlay(Circle().strokeBorder(.separator, lineWidth: 1))
                .frame(width: 26, height: 26)
                .padding(4)
                .overlay(Circle().strokeBorder(on ? Color.primary : .clear, lineWidth: 2))
                .frame(width: 44, height: 44)
                .contentShape(Rectangle())
        }
        .buttonStyle(.plain)
        .accessibilityLabel(c?.name ?? Strings.themeColourBlackAndWhite)
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}

/// The signatures kept on this device: each as it's placed, deleted with a swipe.
/// The name standard stamps carry, and the stamps one has made in one file (to share, or to
/// bring another device's in).
private struct StampsSection: View {
    let title: String?
    @State private var library = StampLibrary.shared
    @State private var name = StampLibrary.shared.name
    @State private var file: URL?
    @State private var importing = false
    /// What Import did, and whether it failed (said as an error).
    @State private var note: String?
    @State private var noteFailed = false

    var body: some View {
        Section {
            TextField(Strings.yourName, text: $name)
                .textContentType(.name)
                .onSubmit { library.setName(name) }
                .onChange(of: name) { _, n in library.setName(n) }
                .accessibilityIdentifier("stamps-name")
        } header: { if let title { Text(title) } } footer: { Text(Strings.stampsYourNameAbout) }
        Section {
            if let file {
                ShareLink(item: file) { Label(Strings.stampsExport, systemImage: "square.and.arrow.up") }
            }
            Button { importing = true } label: { Label(Strings.stampsImport, systemImage: "square.and.arrow.down") }
                .fileImporter(isPresented: $importing, allowedContentTypes: [.json]) { r in
                    guard case let .success(url) = r else { return }
                    let scoped = url.startAccessingSecurityScopedResource()
                    defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                    do {
                        note = Strings.stampsImported(try library.importFile(url))
                        noteFailed = false
                    } catch {
                        note = Strings.stampsCantFile((error as? DocumentEdit.Failure)?.detail ?? "")
                        noteFailed = true
                    }
                    file = try? library.export()
                }
        } footer: {
            if let note { if noteFailed { InlineError(note) } else { Text(note) } }
        }
        .onAppear { file = try? library.export() }
    }
}

private struct SavedSignatures: View {
    let library: SignatureLibrary

    var body: some View {
        List {
            ForEach(Array(library.saved.enumerated()), id: \.element.id) { i, s in
                SignatureThumb(signature: s, library: library)
                    .frame(height: 56)
                    .frame(maxWidth: 240, alignment: .leading)
                    .accessibilityElement()
                    .accessibilityLabel(Strings.signatureN((i + 1).formatted(.number.locale(Strings.locale))))
                    .swipeActions {
                        Button(Strings.delete, role: .destructive) { library.delete(s) }
                    }
                    .contextMenu {
                        Button(Strings.delete, systemImage: "trash", role: .destructive) { library.delete(s) }
                    }
            }
        }
        .overlay {
            if library.saved.isEmpty {
                Text(Strings.noSignatures).foregroundStyle(.secondary).multilineTextAlignment(.center).padding(32)
            }
        }
        .navigationTitle(Strings.savedSignatures)
        .navigationBarTitleDisplayMode(.inline)
    }
}

/// The app's licence and every open-source crate it's built with, each with its own.
private struct Licences: View {
    @State private var crates: [About.Crate] = []

    var body: some View {
        List {
            Section { Text(Strings.licenceText(About.name)) }
            Section {
                ForEach(crates, id: \.self) { c in
                    VStack(alignment: .leading, spacing: 2) {
                        Text("\(c.name) \(c.version)").monospacedDigit()
                        Text(c.licence).font(.footnote).foregroundStyle(.secondary)
                    }
                    .accessibilityElement(children: .combine)
                }
            } header: {
                if !crates.isEmpty { Text(Strings.crates(crates.count)).textCase(nil) }
            }
        }
        .navigationTitle(Strings.licences)
        .navigationBarTitleDisplayMode(.inline)
        .task { crates = await Task.detached(priority: .userInitiated) { About.crates() }.value }
    }
}
