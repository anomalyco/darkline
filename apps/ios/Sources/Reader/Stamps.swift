import PhotosUI
import ReaderFFI
import SwiftUI
import UniformTypeIdentifiers

extension ReaderSession {
    /// Add ▸ Stamp: the stamps sheet, for the page in view.
    func openStamps() {
        setReadingText(false)
        endTools()
        stampsOpen = true
    }

    /// Stamp `key` (a standard one, or one of the person's own) in the middle of the page in view,
    /// at about the desktop's size; then picked, to move, resize, turn or delete.
    func placeStamp(_ key: String, standard: StampLibrary.Standard?) {
        stampsOpen = false
        let library = StampLibrary.shared
        let page = currentPage
        let size = sizes.indices.contains(page) ? sizes[page] : CGSize(width: 612, height: 792)
        let aspect = library.aspect(key, standard: standard)
        let image = standard == nil && library.mine.first { $0.id == key }?.image == true
        // Words as tall as the desktop sets them (a title and a line); an image at most 140 wide.
        var width = min(image ? 140 : 200, (image ? 100 : 46) * aspect)
        width = min(width, size.width * 0.9, size.height * 0.9 * aspect)
        let w = Double(width)
        let center = CGPoint(x: size.width / 2, y: size.height / 2)
        let fill = library.fill(standard)
        let handle = library.handle
        edit({ try $0.placeStamp(handle, key: key, fill: fill, page: page, center: center, width: w) }) { [weak self] r in
            if case .success = r { self?.surface?.pickNewest(page: page, kind: .stamp) }
        }
    }
}

/// Where a new stamp comes from (the sheet's New menu).
private enum Source: Identifiable {
    case photos, camera, files, text
    var id: Self { self }
}

/// Add ▸ Stamp: the person's own stamps first (when there are any), then the standard ones, every
/// cell the same size and every stamp drawn at the same height; a tap places one. New, in the
/// header, makes one from Photos, the camera (the paper taken out), Files, the clipboard or words.
struct StampsSheet: View {
    let session: ReaderSession
    @State private var library = StampLibrary.shared
    @State private var photo: PhotosPickerItem?
    @State private var choosingPhoto = false
    @State private var importing = false
    @State private var camera = false
    @State private var writing = false
    @State private var problem: String?

    private let columns = [GridItem(.flexible(), spacing: 10), GridItem(.flexible(), spacing: 10)]

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 18) {
                    if let problem {
                        InlineError(problem).accessibilityIdentifier("stamps-problem")
                    }
                    if !library.mine.isEmpty {
                        section(Strings.stampsMine) {
                            ForEach(library.mine) { m in
                                cell(m.label, key: m.id, standard: nil, id: "stamp-mine-\(m.id)")
                                    .contextMenu { delete(m) }
                            }
                        }
                    }
                    section(Strings.stampsStandard) {
                        ForEach(StampLibrary.Standard.allCases, id: \.self) { s in
                            cell(s.word, key: s.rawValue, standard: s, id: "stamp-\(s.rawValue)")
                        }
                    }
                }
                .padding(16)
            }
            .navigationTitle(Strings.stampsTitle)
            .navigationBarTitleDisplayMode(.inline)
            .navigationDestination(isPresented: $writing) { NewTextStamp(session: session, library: library) }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { session.stampsOpen = false } }
                ToolbarItem(placement: .primaryAction) {
                    Menu {
                        Section(Strings.stampsNewFrom) {
                            Button(Strings.stampsPhotos, systemImage: "photo.on.rectangle") { choosingPhoto = true }
                            if UIImagePickerController.isSourceTypeAvailable(.camera) {
                                Button(Strings.stampsCamera, systemImage: "camera") { camera = true }
                            }
                            Button(Strings.stampsFiles, systemImage: "folder") { importing = true }
                            // The system's Paste: no "Allow Paste" prompt, which holds the app until answered.
                            PasteButton(supportedContentTypes: [.png, .jpeg, .image]) { paste($0) }
                            Button(Strings.stampsText, systemImage: "textformat") { writing = true }
                        }
                    } label: {
                        Label(Strings.stampsNew, systemImage: "plus")
                    }
                    .accessibilityIdentifier("stamps-new")
                }
            }
            .photosPicker(isPresented: $choosingPhoto, selection: $photo, matching: .images)
            .onChange(of: photo) { _, item in
                guard let item else { return }
                photo = nil
                Task {
                    if let data = try? await item.loadTransferable(type: Data.self) { take(data, label: "", paperOut: nil) }
                }
            }
            .fileImporter(isPresented: $importing, allowedContentTypes: [.png, .jpeg, .pdf, .data]) { r in
                guard case let .success(url) = r else { return }
                let scoped = url.startAccessingSecurityScopedResource()
                defer { if scoped { url.stopAccessingSecurityScopedResource() } }
                if let data = try? Data(contentsOf: url) { take(data, label: url.deletingPathExtension().lastPathComponent, paperOut: nil) }
            }
            .fullScreenCover(isPresented: $camera) {
                CameraPicker { data in
                    camera = false
                    if let data { take(data, label: "", paperOut: true) }
                }
                .ignoresSafeArea()
            }
        }
        .presentationDetents([.medium, .large])
    }

    private func section<Content: View>(_ title: String, @ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 8) {
            // In full: grey, small capitals fall short of the contrast text needs.
            Text(title).font(.footnote.weight(.semibold)).textCase(.uppercase)
            LazyVGrid(columns: columns, spacing: 10) { content() }
        }
    }

    private func cell(_ label: String, key: String, standard: StampLibrary.Standard?, id: String) -> some View {
        Button { session.placeStamp(key, standard: standard) } label: {
            Group {
                if let image = library.picture(key, standard: standard) {
                    Image(uiImage: image).resizable().scaledToFit().frame(maxHeight: 30)
                } else {
                    Text(label).font(.headline)
                }
            }
            .frame(maxWidth: .infinity, minHeight: 56, maxHeight: 56)
            .padding(.horizontal, 8)
            .background(.white, in: .rect(cornerRadius: 10))
            .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(Color(uiColor: .separator)))
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityIdentifier(id)
    }

    private func delete(_ m: StampLibrary.Mine) -> some View {
        Button(role: .destructive) { withAnimation { library.remove(m) } } label: { Label(Strings.stampsDelete, systemImage: "trash") }
    }

    private func paste(_ providers: [NSItemProvider]) {
        guard let p = providers.first, let type = [UTType.png, .jpeg, .image].first(where: { p.hasItemConformingToTypeIdentifier($0.identifier) }) else {
            problem = Strings.stampsNoImage
            return
        }
        p.loadDataRepresentation(forTypeIdentifier: type.identifier) { data, _ in
            Task { @MainActor in
                if let data { take(data, label: "", paperOut: nil) } else { problem = Strings.stampsNoImage }
            }
        }
    }

    /// An image made a stamp and placed: its paper taken out unless it has transparency of its own
    /// (a seal saved as a PNG on nothing), or `paperOut` says.
    private func take(_ data: Data, label: String, paperOut: Bool?) {
        let out = paperOut ?? !Self.transparent(data)
        do {
            // Called by its file's name, else "Image" in the app's language (what VoiceOver says).
            try library.addImage(data, label: label.isEmpty ? Strings.image : label, paperOut: out)
            if let m = library.mine.last { session.placeStamp(m.id, standard: nil) }
        } catch {
            problem = Strings.stampsCantUse((error as? DocumentEdit.Failure)?.detail ?? "")
        }
    }

    private static func transparent(_ data: Data) -> Bool {
        guard let src = CGImageSourceCreateWithData(data as CFData, nil), let img = CGImageSourceCreateImageAtIndex(src, 0, nil) else { return false }
        switch img.alphaInfo {
        case .none, .noneSkipFirst, .noneSkipLast: return false
        default: return true
        }
    }
}

/// A stamp of words: its fields (the date, the name, the page) filled in when placed, a colour,
/// a frame; Save stamp keeps it and places it.
struct NewTextStamp: View {
    let session: ReaderSession
    let library: StampLibrary
    @State private var words = ""
    @State private var label = ""
    @State private var colour = 0
    @State private var border = UInt32(READER_STAMP_BORDER_BOX)
    @State private var problem: String?
    @FocusState private var focused: Bool

    /// The desktop's colours.
    static let colours: [(Float, Float, Float, String)] = [(0.18, 0.54, 0.24, Strings.colourGreen), (0.75, 0.22, 0.17, Strings.colourRed), (0.18, 0.39, 0.77, Strings.colourBlue), (0.48, 0.25, 0.65, Strings.colourPurple), (0.2, 0.2, 0.2, Strings.colourBlack)]

    var body: some View {
        Form {
            Section {
                TextField(Strings.stampsWordsEmpty, text: $words, axis: .vertical)
                    .lineLimit(1...4)
                    .focused($focused)
                    .accessibilityLabel(Strings.stampsWords)
                    .accessibilityIdentifier("stamp-words")
                // With large text the buttons go under the label (and, if three don't fit, one a
                // line) rather than wrapping their words mid-word in a squeezed pill ("Da / te").
                ViewThatFits(in: .horizontal) {
                    HStack {
                        Text(Strings.stampsAdd).foregroundStyle(.secondary)
                        Spacer()
                        fieldsRow
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        Text(Strings.stampsAdd).foregroundStyle(.secondary)
                        ViewThatFits(in: .horizontal) {
                            fieldsRow
                            fieldsColumn
                        }
                    }
                }
            } header: { Text(Strings.stampsWords) } footer: {
                if let problem { InlineError(problem).accessibilityIdentifier("stamp-problem") }
            }
            Section {
                HStack(spacing: 14) {
                    ForEach(Self.colours.indices, id: \.self) { i in
                        let c = Self.colours[i]
                        Button { colour = i } label: {
                            Circle().fill(Color(red: Double(c.0), green: Double(c.1), blue: Double(c.2)))
                                .frame(width: 28, height: 28)
                                .overlay(Circle().strokeBorder(colour == i ? Color.primary : .clear, lineWidth: 2.5).padding(-4))
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(c.3)
                        .accessibilityAddTraits(colour == i ? .isSelected : [])
                    }
                }
                .padding(.vertical, 4)
                Picker(Strings.stampsBorder, selection: $border) {
                    Text(Strings.stampsBorderNone).tag(UInt32(READER_STAMP_BORDER_NONE))
                    Text(Strings.stampsBorderBox).tag(UInt32(READER_STAMP_BORDER_BOX))
                    Text(Strings.stampsBorderDouble).tag(UInt32(READER_STAMP_BORDER_DOUBLE))
                }
                .pickerStyle(.segmented)
            } header: { Text(Strings.colour) }
            Section { preview.frame(maxWidth: .infinity, minHeight: 72).listRowBackground(Color.white) }
            Section(Strings.stampsName) {
                TextField(words.split(separator: "\n").first.map(String.init) ?? Strings.stampsName, text: $label)
                    .accessibilityIdentifier("stamp-label")
            }
        }
        .navigationTitle(Strings.stampsNewTitle)
        .navigationBarTitleDisplayMode(.inline)
        .toolbar {
            ToolbarItem(placement: .confirmationAction) { Button(Strings.stampsSave, action: save).accessibilityIdentifier("stamp-save") }
        }
        .onAppear { focused = true }
    }

    @ViewBuilder private var fieldsRow: some View {
        HStack(spacing: 8) {
            field(Strings.stampsFieldDate, "date")
            field(Strings.stampsFieldName, "name")
            field(Strings.stampsFieldPage, "page")
        }
    }

    @ViewBuilder private var fieldsColumn: some View {
        VStack(alignment: .leading, spacing: 8) {
            field(Strings.stampsFieldDate, "date")
            field(Strings.stampsFieldName, "name")
            field(Strings.stampsFieldPage, "page")
        }
    }

    private func field(_ title: String, _ key: String) -> some View {
        Button {
            let gap = words.isEmpty || words.hasSuffix(" ") || words.hasSuffix("\n") ? "" : " "
            words += gap + "{\(key)}"
        } label: {
            Text(title).lineLimit(1)
        }
        .buttonStyle(.bordered)
        .controlSize(.small)
        .fixedSize()
    }

    /// As it'll look, near enough: its words filled in, in its colour and frame.
    private var preview: some View {
        let c = Self.colours[colour]
        let tint = Color(red: Double(c.0), green: Double(c.1), blue: Double(c.2))
        let lines = filled.split(separator: "\n").map(String.init)
        return VStack(spacing: 1) {
            ForEach(lines.indices, id: \.self) { i in
                Text(lines[i]).font(i == 0 ? .system(size: 22, weight: .bold) : .system(size: 9, weight: .bold)).foregroundStyle(tint)
            }
        }
        .padding(.horizontal, 10).padding(.vertical, 5)
        .overlay {
            if border != UInt32(READER_STAMP_BORDER_NONE) {
                RoundedRectangle(cornerRadius: 5).strokeBorder(tint, lineWidth: border == UInt32(READER_STAMP_BORDER_DOUBLE) ? 1.8 : 2.4)
                if border == UInt32(READER_STAMP_BORDER_DOUBLE) { RoundedRectangle(cornerRadius: 3.5).strokeBorder(tint, lineWidth: 1).padding(3.8) }
            }
        }
        .opacity(words.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? 0.35 : 1)
    }

    private var filled: String {
        let w = words.trimmingCharacters(in: .whitespacesAndNewlines)
        return (w.isEmpty ? Strings.stampsWordsEmpty : w).replacingOccurrences(of: "{date}", with: StampLibrary.today).replacingOccurrences(of: "{name}", with: library.name).replacingOccurrences(of: "{page}", with: "1").replacingOccurrences(of: "{pages}", with: "1")
    }

    private func save() {
        let w = words.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !w.isEmpty else { problem = Strings.stampsNeedWords; return }
        let c = Self.colours[colour]
        do {
            try library.addWords(StampLibrary.Words(text: w, color: (c.0, c.1, c.2), border: border), label: label.trimmingCharacters(in: .whitespaces))
            if let m = library.mine.last { session.placeStamp(m.id, standard: nil) }
        } catch {
            problem = Strings.stampsCantUse((error as? DocumentEdit.Failure)?.detail ?? "")
        }
    }
}

/// The camera, for a photo of a seal or stamp on paper (its paper is taken out).
struct CameraPicker: UIViewControllerRepresentable {
    let done: (Data?) -> Void

    func makeUIViewController(context: Context) -> UIImagePickerController {
        let c = UIImagePickerController()
        c.sourceType = .camera
        c.delegate = context.coordinator
        return c
    }

    func updateUIViewController(_ c: UIImagePickerController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(done: done) }

    final class Coordinator: NSObject, UIImagePickerControllerDelegate, UINavigationControllerDelegate {
        let done: (Data?) -> Void
        init(done: @escaping (Data?) -> Void) { self.done = done }

        func imagePickerController(_ picker: UIImagePickerController, didFinishPickingMediaWithInfo info: [UIImagePickerController.InfoKey: Any]) {
            done((info[.originalImage] as? UIImage)?.jpegData(compressionQuality: 0.9))
        }

        func imagePickerControllerDidCancel(_ picker: UIImagePickerController) { done(nil) }
    }
}
