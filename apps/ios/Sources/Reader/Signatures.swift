import PhotosUI
import SwiftUI
import UniformTypeIdentifiers

/// A signature kept on this device, to place again.
struct SavedSignature: Codable, Identifiable, Sendable {
    enum Kind: String, Codable, Sendable { case drawn, typed, image }

    var id = UUID()
    let kind: Kind
    /// Drawn: its strokes, in the pad's points.
    var strokes: [[CGPoint]] = []
    /// Typed: the name.
    var text = ""
    /// Its ink: 0 black, 1 blue (a picture keeps its own).
    var ink = 0
    /// Its width over its height, for its size on a page.
    var aspect: Double = 3
}

/// The signatures' inks, the desktop's (the theme's light scales: signatures sit on paper):
/// black at step 12 (`#1e2121`) and blue at step 11 (`#0069db`, as markup's pen uses).
enum SignatureInk {
    static let colours = [UIColor(red: 0x1e / 255.0, green: 0x21 / 255.0, blue: 0x21 / 255.0, alpha: 1),
                          UIColor(red: 0, green: 0x69 / 255.0, blue: 0xdb / 255.0, alpha: 1)]
    static var names: [String] { [Palette.Markup.black.name, Palette.Markup.blue.name] }
    /// A drawn line's width, in the pad's points (the desktop's).
    static let width: CGFloat = 2.5

    static func colour(_ i: Int) -> UIColor { colours[i % colours.count] }

    static func style(_ i: Int) -> DocumentEdit.Style {
        var r: CGFloat = 0, g: CGFloat = 0, b: CGFloat = 0, a: CGFloat = 0
        colour(i).getRed(&r, green: &g, blue: &b, alpha: &a)
        return DocumentEdit.Style(red: Float(r), green: Float(g), blue: Float(b), opacity: 1, width: Float(width))
    }

    /// Strokes' width over their height, their lines' width around them.
    static func aspect(_ strokes: [[CGPoint]]) -> Double {
        let pts = strokes.flatMap { $0 }
        guard let x0 = pts.map(\.x).min(), let x1 = pts.map(\.x).max(), let y0 = pts.map(\.y).min(), let y1 = pts.map(\.y).max() else { return 3 }
        return (x1 - x0 + width) / max(y1 - y0 + width, 1)
    }
}

/// Dancing Script (SIL Open Font License 1.1, DancingScript-OFL.txt), the desktop's: typed
/// signatures are set in it; only their outlines go into a document.
enum SignatureFont {
    static let data: Data = Bundle.main.url(forResource: "DancingScript", withExtension: "ttf").flatMap { try? Data(contentsOf: $0) } ?? Data()
    nonisolated(unsafe) private static let descriptor = CTFontManagerCreateFontDescriptorFromData(data as CFData)

    static func font(_ size: CGFloat) -> CTFont {
        descriptor.map { CTFontCreateWithFontDescriptor($0, size, nil) } ?? CTFontCreateWithName("Snell Roundhand" as CFString, size, nil)
    }

    /// `text`'s width over its height, set in it.
    static func aspect(_ text: String) -> Double {
        let s = (text as NSString).size(withAttributes: [.font: font(36) as UIFont])
        return max(0.2, s.width / max(s.height, 1))
    }
}

/// The signatures kept on this device: in the app's own folder, kept out of backups, newest first
/// (a picture's PNG beside the list).
@MainActor
@Observable
final class SignatureLibrary {
    static let shared = SignatureLibrary()

    private(set) var saved: [SavedSignature]
    @ObservationIgnored private let dir = URL.applicationSupportDirectory.appending(path: "Signatures", directoryHint: .isDirectory)
    @ObservationIgnored private var images: [UUID: UIImage] = [:]

    private init() {
        saved = (try? JSONDecoder().decode([SavedSignature].self, from: Data(contentsOf: dir.appending(path: "signatures.json")))) ?? []
    }

    func imageData(_ s: SavedSignature) -> Data? { try? Data(contentsOf: imageURL(s)) }

    func image(_ s: SavedSignature) -> UIImage? {
        if let i = images[s.id] { return i }
        let i = UIImage(contentsOfFile: imageURL(s).path(percentEncoded: false))
        images[s.id] = i
        return i
    }

    func add(_ s: SavedSignature, image: Data?) {
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        var values = URLResourceValues()
        values.isExcludedFromBackup = true
        var d = dir
        try? d.setResourceValues(values)
        if let image { try? image.write(to: imageURL(s), options: .atomic) }
        saved.insert(s, at: 0)
        write()
    }

    func delete(_ s: SavedSignature) {
        try? FileManager.default.removeItem(at: imageURL(s))
        images[s.id] = nil
        saved.removeAll { $0.id == s.id }
        write()
    }

    private func imageURL(_ s: SavedSignature) -> URL { dir.appending(path: s.id.uuidString + ".png") }

    private func write() {
        try? JSONEncoder().encode(saved).write(to: dir.appending(path: "signatures.json"), options: .atomic)
    }
}

extension ReaderSession {
    /// Places `s` where the signing began: in the signature field's rectangle (as large as
    /// fits, its shape kept), or in the middle of the page at the desktop's size; then picks it, to
    /// move, resize or delete.
    func place(_ s: SavedSignature) {
        guard let t = signing else { return }
        signing = nil
        let page = t.page
        let size = sizes.indices.contains(page) ? sizes[page] : CGSize(width: 612, height: 792)
        var w = 36 * s.aspect, h = 36.0
        if w > 220 { (w, h) = (220, 220 / s.aspect) }
        let rect = t.rect ?? CGRect(x: (size.width - w) / 2, y: (size.height - h) / 2, width: w, height: h)
        let style = SignatureInk.style(s.ink)
        let change: @Sendable (DocumentEdit) throws -> DocumentEdit.Change
        switch s.kind {
        case .drawn:
            let strokes = s.strokes
            change = { try $0.addSignature(page: page, in: rect, strokes: strokes, style: style) }
        case .typed:
            let text = s.text, font = SignatureFont.data
            change = { try $0.addSignature(page: page, in: rect, text: text, font: font, style: style) }
        case .image:
            guard let data = SignatureLibrary.shared.imageData(s) else { return }
            change = { try $0.addSignature(page: page, in: rect, image: data) }
        }
        edit(change) { [weak self] r in
            if case .success = r { self?.surface?.pickNewest(page: page, kind: .signature) }
        }
    }
}

/// The signatures: those kept on this device (a tap places one; deleted from its menu or a swipe),
/// and a new one. With none kept yet, it opens on the new one.
struct SignSheet: View {
    let session: ReaderSession
    @State private var library = SignatureLibrary.shared
    @State private var startEmpty = SignatureLibrary.shared.saved.isEmpty
    @State private var making = false
    @State private var signatureCount = 0
    @State private var showingSignatures = false

    var body: some View {
        NavigationStack {
            Group {
                if startEmpty { NewSignature(session: session, library: library) } else { kept }
            }
            .navigationDestination(isPresented: $making) { NewSignature(session: session, library: library) }
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { session.signing = nil } }
                if signatureCount > 0 {
                    ToolbarItem(placement: .primaryAction) {
                        Button(Strings.sigView) { showingSignatures = true }
                            .accessibilityIdentifier("signature-details")
                    }
                }
            }
        }
        .presentationDetents([.large])
        // A drag on the pad draws; it doesn't close the sheet.
        .interactiveDismissDisabled(startEmpty || making)
        .sheet(isPresented: $showingSignatures) { SignatureDetailsSheet(session: session) }
        .task { session.editing?.signatures { n in signatureCount = n } }
    }

    private var kept: some View {
        List {
            Section {
                ForEach(Array(library.saved.enumerated()), id: \.element.id) { i, s in
                    Button { session.place(s) } label: {
                        SignatureThumb(signature: s, library: library)
                            .frame(maxWidth: .infinity, minHeight: 56, maxHeight: 56)
                            .padding(8)
                            .background(.white, in: .rect(cornerRadius: 10))
                            .contentShape(.rect)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(s.kind == .typed ? s.text : Strings.signatures)
                    .accessibilityIdentifier("signature-\(i)")
                    .contextMenu { delete(s) }
                    .swipeActions { delete(s) }
                }
            } footer: {
                Text(Strings.signKept)
            }
            Section {
                Button { making = true } label: { Label(Strings.signNew, systemImage: "plus").frame(minHeight: 44) }
            }
        }
        .navigationTitle(Strings.signatures)
        .navigationBarTitleDisplayMode(.inline)
    }

    private func delete(_ s: SavedSignature) -> some View {
        Button(role: .destructive) { withAnimation { library.delete(s) } } label: { Label(Strings.signDelete, systemImage: "trash") }
    }
}

/// A new signature: drawn on the pad, typed (set in Dancing Script), or from a picture (Photos or
/// Files; the core takes the paper out). Save signature keeps it and places it; pressed with
/// nothing to keep, it says what's missing under the pad.
struct NewSignature: View {
    let session: ReaderSession
    let library: SignatureLibrary
    @State private var mode = 0
    @State private var strokes: [[CGPoint]] = []
    @State private var ink = 0
    @State private var name = ""
    @State private var png: Data?
    @State private var picture: UIImage?
    @State private var photo: PhotosPickerItem?
    @State private var importing = false
    @State private var note: String?

    var body: some View {
        // Scrolls under the keyboard (typing a name), not while drawing: a drag on the pad draws.
        ScrollView {
            VStack(alignment: .leading, spacing: 14) {
                Text(Strings.signNewAbout)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                Picker(Strings.signNew, selection: $mode) {
                    Text(Strings.signDraw).tag(0)
                    Text(Strings.signType).tag(1)
                    Text(Strings.signImage).tag(2)
                }
                .pickerStyle(.segmented)
                .controlSize(.large)
                switch mode {
                case 0: SignaturePad(strokes: $strokes, colour: Color(SignatureInk.colour(ink)))
                case 1: typed
                default: pictured
                }
                if mode != 2 { inks }
                if let note { InlineError(note) }
            }
            .padding(16)
        }
        .scrollDisabled(mode == 0)
        .scrollBounceBehavior(.basedOnSize)
        .safeAreaInset(edge: .bottom) {
            Button(action: save) {
                Text(Strings.signSave).fontWeight(.semibold).onPrimaryInk().frame(maxWidth: .infinity, minHeight: 44)
            }
            .buttonStyle(.glassProminent)
            .primaryTint()
            .padding(.horizontal, 16)
            .padding(.bottom, 8)
        }
        .navigationTitle(Strings.signNew)
        .navigationBarTitleDisplayMode(.inline)
        .onChange(of: mode) { note = nil }
        .onChange(of: strokes.count) { note = nil }
        .onChange(of: name) { note = nil }
        .onChange(of: photo) { _, item in
            Task {
                guard let data = try? await item?.loadTransferable(type: Data.self) else { return }
                await take(data)
            }
        }
        .fileImporter(isPresented: $importing, allowedContentTypes: [.image]) { r in
            guard case let .success(url) = r else { return }
            let scoped = url.startAccessingSecurityScopedResource()
            let data = try? Data(contentsOf: url)
            if scoped { url.stopAccessingSecurityScopedResource() }
            if let data { Task { await take(data) } }
        }
    }

    private var typed: some View {
        VStack(spacing: 10) {
            TextField(Strings.signYourName, text: $name)
                .textContentType(.name)
                .submitLabel(.done)
                .onSubmit(save)
                .padding(.horizontal, 12)
                .frame(minHeight: 44)
                .background(.fill.tertiary, in: .rect(cornerRadius: 12))
            SignPaper(empty: name.isEmpty) {
                Text(name)
                    .font(Font(SignatureFont.font(44)))
                    .foregroundStyle(Color(SignatureInk.colour(ink)))
                    .lineLimit(1)
                    .minimumScaleFactor(0.3)
                    .padding(.horizontal, 20)
            }
        }
    }

    private var pictured: some View {
        VStack(alignment: .leading, spacing: 10) {
            SignPaper(empty: false, lined: false) {
                if let picture { Image(uiImage: picture).resizable().scaledToFit().padding(12) }
            }
            HStack {
                PhotosPicker(selection: $photo, matching: .images) {
                    Label(Strings.signFromPhotos, systemImage: "photo").frame(minHeight: 44)
                }
                Spacer()
                Button { importing = true } label: {
                    Label(Strings.signFromFiles, systemImage: "folder").frame(minHeight: 44)
                }
            }
            Text(Strings.signImageNote)
                .font(.footnote)
                .foregroundStyle(.secondary)
        }
    }

    /// Black or blue, and Clear once something's drawn.
    private var inks: some View {
        HStack(spacing: 0) {
            Text(Strings.signInk)
                .font(.subheadline)
                .foregroundStyle(.secondary)
                .padding(.trailing, 6)
            ForEach(0..<SignatureInk.colours.count, id: \.self) { i in
                Button { ink = i } label: {
                    Circle()
                        .fill(Color(SignatureInk.colour(i)))
                        .overlay(Circle().strokeBorder(.primary.opacity(0.25), lineWidth: 1))
                        .frame(width: 22, height: 22)
                        .padding(3)
                        .overlay(Circle().strokeBorder(ink == i ? Color.accentColor : .clear, lineWidth: 2))
                        .frame(width: 44, height: 44)
                        .contentShape(.circle)
                }
                .accessibilityLabel(SignatureInk.names[i])
                .accessibilityAddTraits(ink == i ? .isSelected : [])
            }
            Spacer()
            if mode == 0, !strokes.isEmpty {
                Button(Strings.clear) { strokes = [] }
                    .frame(minWidth: 44, minHeight: 44)
            }
        }
    }

    /// A picture taken in, as a PNG at most 1200 pixels long (the core takes PNG or JPEG; a photo
    /// may be HEIC), made off the main thread.
    private func take(_ data: Data) async {
        let small = await Task.detached(priority: .userInitiated) { () -> Data? in
            guard let image = UIImage(data: data) else { return nil }
            let k = min(1, 1200 / max(image.size.width, image.size.height, 1))
            let size = CGSize(width: (image.size.width * k).rounded(), height: (image.size.height * k).rounded())
            let format = UIGraphicsImageRendererFormat()
            format.scale = 1
            return UIGraphicsImageRenderer(size: size, format: format).image { _ in image.draw(in: CGRect(origin: .zero, size: size)) }.pngData()
        }.value
        guard let small, let image = UIImage(data: small) else { return }
        png = small
        picture = image
        note = nil
    }

    private func save() {
        let s: SavedSignature
        var image: Data?
        switch mode {
        case 0:
            guard !strokes.isEmpty else { note = Strings.signNeedDrawing; return }
            s = SavedSignature(kind: .drawn, strokes: strokes, ink: ink, aspect: SignatureInk.aspect(strokes))
        case 1:
            let t = name.trimmingCharacters(in: .whitespacesAndNewlines)
            guard !t.isEmpty else { note = Strings.signNeedName; return }
            s = SavedSignature(kind: .typed, text: t, ink: ink, aspect: SignatureFont.aspect(t))
        default:
            guard let png, let picture else { note = Strings.signNeedImage; return }
            s = SavedSignature(kind: .image, aspect: picture.size.width / max(picture.size.height, 1))
            image = png
        }
        library.add(s, image: image)
        session.place(s)
    }
}

/// A pad's paper: white in light and dark (a signature sits on paper), its line, and "Sign here"
/// on the line while it's empty.
struct SignPaper<Content: View>: View {
    let empty: Bool
    var lined = true
    @ViewBuilder let content: Content

    var body: some View {
        ZStack {
            Color.white
            if lined {
                GeometryReader { g in
                    let y = g.size.height * 124 / 160
                    Path { p in
                        p.move(to: CGPoint(x: 24, y: y))
                        p.addLine(to: CGPoint(x: g.size.width - 24, y: y))
                    }
                    .stroke(Color.black.opacity(0.18), lineWidth: 1)
                    if empty {
                        Text(Strings.signHere)
                            .font(.footnote)
                            .foregroundStyle(Color.black.opacity(0.56))
                            // Large Dynamic Type can exceed the 30 points below the line.
                            .padding(.horizontal, 24)
                            .frame(maxWidth: .infinity, alignment: .leading)
                            .frame(height: y - 6, alignment: .bottom)
                    }
                }
                .accessibilityHidden(true)
            }
            content
        }
        .frame(maxWidth: 448)
        .frame(height: 160)
        .clipShape(.rect(cornerRadius: 12))
        .overlay(RoundedRectangle(cornerRadius: 12).strokeBorder(.separator))
        .frame(maxWidth: .infinity)
    }
}

/// The drawing pad: a finger or the Pencil draws, each stroke smooth; only the strokes' shape is
/// kept, in the pad's points.
struct SignaturePad: View {
    @Binding var strokes: [[CGPoint]]
    let colour: Color
    @State private var current: [CGPoint] = []

    var body: some View {
        SignPaper(empty: strokes.isEmpty && current.isEmpty) {
            Canvas { ctx, _ in
                for s in strokes + [current] where !s.isEmpty {
                    ctx.stroke(Self.path(s), with: .color(colour), style: StrokeStyle(lineWidth: SignatureInk.width, lineCap: .round, lineJoin: .round))
                }
            }
            .contentShape(.rect)
            .gesture(DragGesture(minimumDistance: 0)
                .onChanged { current.append($0.location) }
                .onEnded { _ in
                    if let p = current.first { strokes.append(current.count > 1 ? current : [p, p]) }
                    current = []
                })
        }
        .accessibilityElement()
        .accessibilityLabel(Strings.signPad)
        .accessibilityIdentifier("sign-pad")
    }

    /// Through the points, smooth: curves between their midpoints.
    static func path(_ s: [CGPoint]) -> Path {
        Path { p in
            p.move(to: s[0])
            guard s.count > 2 else { return s.dropFirst().forEach { p.addLine(to: $0) } }
            for i in 1..<s.count - 1 {
                p.addQuadCurve(to: CGPoint(x: (s[i].x + s[i + 1].x) / 2, y: (s[i].y + s[i + 1].y) / 2), control: s[i])
            }
            p.addLine(to: s[s.count - 1])
        }
    }
}

/// A kept signature, drawn to fit.
struct SignatureThumb: View {
    let signature: SavedSignature
    let library: SignatureLibrary

    var body: some View {
        let colour = Color(SignatureInk.colour(signature.ink))
        switch signature.kind {
        case .drawn:
            Canvas { ctx, size in
                let pts = signature.strokes.flatMap { $0 }, w0 = SignatureInk.width
                guard let x0 = pts.map(\.x).min(), let x1 = pts.map(\.x).max(), let y0 = pts.map(\.y).min(), let y1 = pts.map(\.y).max() else { return }
                let w = x1 - x0 + w0, h = y1 - y0 + w0
                let k = min(size.width / w, size.height / h)
                let t = CGAffineTransform(translationX: (size.width - w * k) / 2, y: (size.height - h * k) / 2)
                    .scaledBy(x: k, y: k).translatedBy(x: w0 / 2 - x0, y: w0 / 2 - y0)
                for s in signature.strokes where !s.isEmpty {
                    ctx.stroke(SignaturePad.path(s).applying(t), with: .color(colour), style: StrokeStyle(lineWidth: w0 * k, lineCap: .round, lineJoin: .round))
                }
            }
        case .typed:
            Text(signature.text)
                .font(Font(SignatureFont.font(36)))
                .foregroundStyle(colour)
                .lineLimit(1)
                .minimumScaleFactor(0.3)
        case .image:
            if let i = library.image(signature) { Image(uiImage: i).resizable().scaledToFit() }
        }
    }
}