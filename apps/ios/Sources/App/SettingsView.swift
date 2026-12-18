import SwiftUI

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

    @Environment(\.horizontalSizeClass) private var sizeClass
    @Environment(\.dismiss) private var dismiss
    @State private var picked: Pane? = .general

    var body: some View {
        Group {
            if sizeClass == .regular {
                NavigationSplitView {
                    List(Pane.allCases, selection: $picked) { Label($0.title, systemImage: $0.symbol) }
                        .navigationTitle(Strings.settings)
                        .toolbar { done }
                } detail: {
                    NavigationStack {
                        Form { PaneSection(pane: picked ?? .general, titled: false) }
                            .navigationTitle((picked ?? .general).title)
                            .navigationBarTitleDisplayMode(.inline)
                    }
                }
            } else {
                NavigationStack {
                    Form { ForEach(Pane.allCases) { PaneSection(pane: $0) } }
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
    @AppStorage(Appearance.key) private var appearance = 0
    @AppStorage(Tiles.darkPagesKey) private var darkPages = false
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
    private let signatures = SignatureLibrary.shared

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
        case .reading:
            section {
                Toggle(isOn: $darkPages) {
                    Text(Strings.darkPages)
                    Text(Strings.darkPagesAbout)
                }
                .controlTint()
                .accessibilityIdentifier("dark-pages-switch")
                Toggle(isOn: $dim) {
                    Text(Strings.dimPages)
                    Text(Strings.dimPagesAbout)
                }
                .controlTint()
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
