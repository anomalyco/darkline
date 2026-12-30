import ReaderFFI
import SwiftUI
import UIKit

/// Reduce file size (⋯ ▸ Reduce file size…), the desktop's: a level picked, a smaller copy made in
/// the background (the core's, checked to open with every page, encrypted as the file is, unsaved
/// edits in it), its size against the file's, then saved beside the original (Files' picker opens
/// in its folder), shared, or put in the original's place. Each level's copy is kept while the
/// sheet is open, so going back to one shows it at once; the copies go with the sheet. Target size,
/// after the levels, makes the finest copy under a size; each size's copy is kept as a level's is.
@MainActor @Observable
final class ReduceModel: Identifiable {
    enum Outcome {
        /// The copy, and for Target size whether it fits under the size (when not, it's the
        /// smallest readable copy).
        case made(URL, DocumentEdit.Reduced, met: Bool = true)
        case failed(String)
    }

    /// What a copy is made for: a level, or `target` and the size to fit under (0 for the levels).
    struct Pick: Hashable {
        let level: Int
        let size: UInt64
    }

    /// The fourth choice after the levels: the finest copy under a size.
    static let target = 3
    /// Target size's presets, in binary megabytes as the core counts sizes (1 MB is 1,048,576
    /// bytes); 2 MB to start with.
    static let targets: [UInt64] = [1 << 20, 2 << 20, 5 << 20, 10 << 20]

    let id = UUID()
    /// The level picked: 0 Lossless, 1 Balanced, 2 Smallest (READER_REDUCE_*), 3 Target size.
    private(set) var level = 0
    /// Target size's size, in bytes.
    private(set) var targetSize = targets[1]
    private(set) var outcomes: [Pick: Outcome] = [:]
    /// The session's revision each copy was made at: Replace refuses one an edit has passed.
    @ObservationIgnored private var revisions: [Pick: UInt64] = [:]
    /// The pick whose copy is being made (one at a time: a big scan's copy takes memory).
    private(set) var running: Pick?
    /// The document is digitally signed: the copy, a rewrite, has none.
    private(set) var signed = false
    /// The copy on its way to the share sheet, or to Files.
    var sharing: URL?
    var saving: URL?
    /// Asking before the copy replaces the original.
    var confirmingReplace = false
    private(set) var replacing = false
    private(set) var closed = false

    @ObservationIgnored private weak var session: ReaderSession?
    @ObservationIgnored private let folder = URL.temporaryDirectory.appending(path: "Reduce", directoryHint: .isDirectory).appending(path: UUID().uuidString, directoryHint: .isDirectory)
    @ObservationIgnored private let fileName: String
    /// Time the system gives to finish the copy with the app in the background.
    @ObservationIgnored private var background: BackgroundTask?
    /// Stops the copy under way: another level picked, or the sheet closed.
    @ObservationIgnored private var cancel: Cancel?

    init(session: ReaderSession) {
        self.session = session
        let name = session.name
        fileName = Strings.reduceFileName((name as NSString).pathExtension.lowercased() == "pdf" ? (name as NSString).deletingPathExtension : name)
        session.editing?.signatures { [weak self] n in self?.signed = n > 0 }
        start()
    }

    var picked: Pick { Pick(level: level, size: level == Self.target ? targetSize : 0) }
    var outcome: Outcome? { outcomes[picked] }
    var documentName: String { session?.name ?? "" }
    /// The original can be written where it is.
    var replaceable: Bool { session?.editing?.readOnly == false }
    var unsaved: Bool { session?.editState.unsaved == true }

    func pick(_ l: Int) {
        guard l != level, !replacing else { return }
        // The copy for the level left behind is no longer wanted: stop it rather than let it run
        // (a big scan's costs battery and memory to its end).
        cancel?.cancel()
        level = l
        start()
    }

    /// Target size's size picked (a preset, or one typed and applied): its copy, as for a level.
    func pick(size: UInt64) {
        guard size > 0, !replacing, level != Self.target || size != targetSize else { return }
        cancel?.cancel()
        level = Self.target
        targetSize = size
        start()
    }

    /// Makes the copy for the level picked, unless it's made or another is under way (that one's
    /// end starts it).
    private func start() {
        guard !closed, running == nil, outcomes[picked] == nil, let editing = session?.editing else {
            if running == nil { endBackground() }
            return
        }
        let p = picked
        running = p
        let token = Cancel()
        cancel = token
        if background == nil { background = BackgroundTask() }
        let dir = folder.appending(path: "\(p.level)-\(p.size)", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let url = dir.appending(path: fileName)
        let started = CACurrentMediaTime()
        Perf.memory("reduce-start level=\(p.level) target=\(p.size)")
        let made: @MainActor (Result<(DocumentEdit.Reduced, Bool, UInt64), Error>) -> Void = { [weak self] r in
            Perf.report("reduce level=\(p.level) target=\(p.size) ms=\(String(format: "%.0f", (CACurrentMediaTime() - started) * 1000))" + ((try? r.get()).map { " before=\($0.0.before) after=\($0.0.after) images=\($0.0.images) met=\($0.1)" } ?? " failed"))
            Perf.memory("reduce-end level=\(p.level)")
            guard let self else {
                try? FileManager.default.removeItem(at: dir)
                return
            }
            self.running = nil
            // Cancelled: the level it was for is left without an outcome, so going back to it
            // starts it again.
            if self.closed || token.isCancelled {
                try? FileManager.default.removeItem(at: dir)
                if self.closed { self.endBackground() }
                return self.start()
            }
            switch r {
            case let .success((made, met, revision)):
                self.outcomes[p] = .made(url, made, met: met)
                self.revisions[p] = revision
            case let .failure(e): self.outcomes[p] = .failed(Strings.reduceCant((e as? DocumentEdit.Failure)?.detail ?? e.localizedDescription))
            }
            if p == self.picked, let said = self.said { UIAccessibility.post(notification: .announcement, argument: said) }
            self.start()
        }
        if p.level == Self.target {
            editing.reduce(maxBytes: p.size, to: url, cancel: token) { made($0.map { ($0.0.reduced, $0.0.met, $0.1) }) }
        } else {
            editing.reduce(level: UInt32(p.level), to: url, cancel: token) { made($0.map { ($0.0, true, $0.1) }) }
        }
    }

    private func endBackground() {
        background?.end()
        background = nil
    }

    /// The copy made for the level picked, when it's smaller.
    /// (For Target size, even when it's still over the size: it's the nearest there is.)
    var smaller: URL? {
        if case let .made(url, r, _) = outcome, r.smaller { return url }
        return nil
    }

    /// What the sheet says of the level picked: its size against the file's (Target size's, whether
    /// it fits, said as it is), or why there's none.
    var said: String? {
        let percent = { (r: DocumentEdit.Reduced) in NumberFormatter.localizedString(from: NSNumber(value: Int(r.percent.rounded())), number: .none) }
        let target = Self.targetText(picked.size)
        return switch outcome {
        case nil: nil
        case let .failed(why): why
        case let .made(_, r, met) where picked.level == Self.target:
            if met && !r.smaller { Strings.reduceTargetAlready(Self.size(r.before), target) }
            else if met { Strings.reduceTargetMet(Self.size(r.before), Self.size(r.after), percent(r), target) }
            else { Strings.reduceTargetMissed(Self.size(r.after), target) }
        case let .made(_, r, _) where !r.smaller: Strings.reduceNoSmaller(Self.size(r.before))
        case let .made(_, r, _): Strings.reduceSmaller(Self.size(r.before), Self.size(r.after), percent(r))
        }
    }

    /// Sizes in binary units, as the core counts Target size's (so a copy said to fit under 2 MB
    /// never reads as more) and the desktop and Android show them, with the app's language's
    /// separator (not the device region's: "25,1 KB" in an English app).
    static func size(_ bytes: Int64) -> String {
        let number = NumberFormatter()
        number.locale = Strings.locale
        number.minimumFractionDigits = 1
        number.maximumFractionDigits = 1
        let mb = Double(bytes) / Double(1 << 20)
        return mb >= 1 ? Strings.reduceSizeMb(number.string(from: NSNumber(value: mb)) ?? "")
            : Strings.reduceSizeKb(number.string(from: NSNumber(value: Double(bytes) / 1024)) ?? "")
    }

    /// A size Target size was given, whole megabytes or kilobytes as such ("2 MB").
    static func targetText(_ bytes: UInt64) -> String {
        if bytes >= 1 << 20, bytes % (1 << 20) == 0 { return Strings.reduceSizeMb("\(bytes >> 20)") }
        if bytes >= 1 << 10, bytes < 1 << 20, bytes % (1 << 10) == 0 { return Strings.reduceSizeKb("\(bytes >> 10)") }
        return size(Int64(clamping: bytes))
    }

    /// What's typed in Target size's field, in bytes, or nil when it isn't a size. A number alone is
    /// in MB, as the presets are; a unit as the sheet shows sizes (Mo, МБ) counts as the core's
    /// (500K, 1.5 MB, 2MiB) does.
    static func typedSize(_ typed: String) -> UInt64? {
        var v = typed.trimmingCharacters(in: .whitespaces).replacingOccurrences(of: ",", with: ".").lowercased()
        for (shown, unit) in [(Strings.reduceSizeMb(""), "mb"), (Strings.reduceSizeKb(""), "kb")] {
            let shown = shown.trimmingCharacters(in: .whitespaces).lowercased()
            if !shown.isEmpty, v.hasSuffix(shown) { v = String(v.dropLast(shown.count)) + unit }
        }
        if let last = v.last, last.isASCII, last.isNumber || last == "." { v += "mb" }
        let split = v.firstIndex { !($0.isASCII && $0.isNumber) && $0 != "." } ?? v.endIndex
        let unit: Double
        switch v[split...].trimmingCharacters(in: .whitespaces) {
        case "", "b": unit = 1
        case "k", "kb", "kib": unit = 1024
        case "m", "mb", "mib": unit = 1_048_576
        case "g", "gb", "gib": unit = 1_073_741_824
        default: return nil
        }
        guard let n = Double(v[..<split]) else { return nil }
        let bytes = (n * unit).rounded()
        return bytes >= 1 && bytes < Double(UInt64.max) ? UInt64(bytes) : nil
    }

    /// The original replaced by the copy, then opened again from it.
    func replace() {
        guard replaceable, !replacing, let copy = smaller, let revision = revisions[picked], let session, let editing = session.editing else { return }
        replacing = true
        editing.replace(with: copy, revision: revision) { [weak self, weak session] error in
            guard let self else { return }
            self.replacing = false
            switch error as? Editing.ReplaceRefusal {
            // Edited since the copies were made: made again, with the edits.
            case .edited?:
                for (_, o) in self.outcomes { if case let .made(url, _, _) = o { try? FileManager.default.removeItem(at: url.deletingLastPathComponent()) } }
                self.outcomes = [:]
                self.revisions = [:]
                return self.start()
            // The file isn't the one the copies were made from: the sheet goes, and the edits are
            // asked about as any changed file's are (none: the file is shown as it is now).
            case .changed?:
                guard let session else { return }
                self.close()
                session.reducing = nil
                if session.editState.unsaved { session.fitFound(.changed) } else { session.onReopen?(session.url) }
                return
            case nil: break
            }
            if let error {
                self.outcomes[self.picked] = .failed(Strings.reduceCant((error as NSError).localizedDescription))
                return
            }
            guard let session else { return }
            self.close()
            session.reducing = nil
            session.onReopen?(session.url)
        }
    }

    /// The sheet went: its copies go (a share or a save made its own), and one under way when it ends.
    func close() {
        closed = true
        cancel?.cancel()
        sharing = nil
        saving = nil
        try? FileManager.default.removeItem(at: folder)
        if running == nil { endBackground() }
    }
}

extension ReaderSession {
    /// ⋯ ▸ Reduce file size…
    func beginReducing() {
        guard editing != nil, reducing == nil else { return }
        reducing = ReduceModel(session: self)
    }
}

/// The Reduce file size sheet: the levels (what each does), the size the one picked comes to, and
/// Share and Save copy… under them; Replace original… last, asking first. No copy that isn't
/// smaller is offered. As the Export sheet, and Android's.
struct ReduceSheet: View {
    @Bindable var model: ReduceModel
    let folder: URL?
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize
    @Environment(\.verticalSizeClass) private var heightClass
    /// Target size's field: a size other than the presets, and whether what's typed isn't one.
    @State private var other = ""
    @State private var otherBad = false
    /// The sheet's height: Target size's sizes, field and Apply take it to large (at the medium height
    /// they had a few points between the choices and the outcome, the field cut to a sliver).
    @State private var detent = PresentationDetent.medium

    /// Each level's name and what it does, in the order the desktop offers them, then Target size.
    private static let levels: [(String, String)] = [
        (Strings.reduceLossless, Strings.reduceLosslessAbout),
        (Strings.reduceBalanced, Strings.reduceBalancedAbout),
        (Strings.reduceSmallest, Strings.reduceSmallestAbout),
        (Strings.reduceTarget, Strings.reduceTargetAbout),
    ]

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 14) {
                // The four choices at once (the desktop's segmented control): never scrolled for,
                // never under the actions.
                Picker(Strings.reduceCompression, selection: Binding(get: { model.level }, set: { model.pick($0) })) {
                    ForEach(0..<Self.levels.count, id: \.self) { Text(Self.levels[$0].0).tag($0) }
                }
                .pickerStyle(.segmented)
                .accessibilityIdentifier("reduce-levels")
                .padding(.horizontal, 20)
                // Target size's sizes, then what the choice does: scrolled when the sheet is too
                // short for them (at its medium height, with the keyboard up), rather than pushing
                // the choices under the title or the outcome off its lines; the sizes first, so
                // they're in view at its medium height. Faded at the scroll edge, not cut.
                ScrollView {
                    VStack(alignment: .leading, spacing: 14) {
                        if model.level == ReduceModel.target { targetSizes }
                        Text(Self.levels[model.level].1)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .fixedSize(horizontal: false, vertical: true)
                            .accessibilityIdentifier("reduce-about")
                        if short { footer.padding(.top, 4) }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    // Inside the scroll view, the sheet's whole width: Apply's glass isn't cut at its edge.
                    .padding(.horizontal, 20)
                    .padding(.top, 2)
                    .padding(.bottom, 8)
                }
                .scrollBounceBehavior(.basedOnSize)
                .scrollEdgeEffectStyle(.soft, for: .vertical)
            }
            .padding(.top, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .navigationTitle(Strings.reduceTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(Strings.cancel) { dismiss() }
                }
            }
            // What it comes to, then what can be done with it: both always in view, under what
            // scrolls (on a phone held sideways, too short for both, they scroll with the rest).
            .safeAreaInset(edge: .bottom) {
                if !short {
                    footer
                        .padding(.horizontal, 20)
                        .padding(.top, 10)
                        .padding(.bottom, 12)
                        .background(Color(.systemGroupedBackground))
                }
            }
            .confirmationDialog(Strings.reduceReplaceQuestion(model.documentName), isPresented: $model.confirmingReplace, titleVisibility: .visible) {
                Button(Strings.reduceReplaceButton(model.documentName), role: .destructive) { model.replace() }
                Button(Strings.cancel, role: .cancel) {}
            }
            .sheet(isPresented: Binding(get: { model.sharing != nil }, set: { if !$0 { model.sharing = nil } })) {
                if let url = model.sharing { ShareFile(url: url) { model.sharing = nil } }
            }
            .sheet(isPresented: Binding(get: { model.saving != nil }, set: { if !$0 { model.saving = nil } })) {
                if let url = model.saving {
                    SaveBeside(url: url, folder: folder) { saved in
                        model.saving = nil
                        if saved { dismiss() }
                    }
                    .ignoresSafeArea()
                }
            }
        }
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large], selection: $detent)
        .onChange(of: model.level, initial: true) { if model.level == ReduceModel.target { detent = .large } }
        .presentationBackground(Color(.systemGroupedBackground))
        .onDisappear { model.close() }
    }

    /// A phone held sideways: the outcome and actions scroll with the choices.
    private var short: Bool { heightClass == .compact }

    private var footer: some View {
        VStack(alignment: .leading, spacing: 10) {
            outcome
            actions
            if model.smaller != nil, model.replaceable {
                Divider()
                Button(Strings.reduceReplace, role: .destructive) { model.confirmingReplace = true }
                    .frame(maxWidth: .infinity, minHeight: 44)
                    .accessibilityIdentifier("reduce-replace")
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    /// Target size's sizes: the presets, ringed in the accent when picked (a tap makes its copy at
    /// once), then a field for another with Apply; what's typed is checked as it's typed and said
    /// under the field until it's a size (each try is several copies, so never on a keystroke).
    private var targetSizes: some View {
        VStack(alignment: .leading, spacing: 8) {
            // At the accessibility text sizes two columns: four across cut every preset to "2…".
            Group {
                if typeSize.isAccessibilitySize {
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: 8), count: 2), spacing: 8) {
                        ForEach(ReduceModel.targets, id: \.self) { targetButton($0) }
                    }
                } else {
                    HStack(spacing: 8) {
                        ForEach(ReduceModel.targets, id: \.self) { targetButton($0) }
                    }
                }
            }
            .accessibilityElement(children: .contain)
            .accessibilityLabel(Strings.reduceTargetSizes)
            HStack(spacing: 8) {
                TextField(Strings.reduceTargetOther, text: $other)
                    .keyboardType(.numbersAndPunctuation)
                    .textInputAutocapitalization(.never)
                    .autocorrectionDisabled()
                    .submitLabel(.done)
                    .monospacedDigit()
                    .onSubmit(applyOther)
                    .onChange(of: other) {
                        let typed = other.trimmingCharacters(in: .whitespaces)
                        otherBad = !typed.isEmpty && ReduceModel.typedSize(typed) == nil
                    }
                    .padding(.horizontal, 12)
                    .frame(minHeight: 44)
                    .background(RoundedRectangle(cornerRadius: 10).fill(Color(.secondarySystemGroupedBackground)))
                    .overlay(RoundedRectangle(cornerRadius: 10).strokeBorder(otherBad ? Color(.danger) : Color(.separator), lineWidth: 1))
                    .accessibilityIdentifier("reduce-other")
                Button(action: applyOther) {
                    Text(Strings.apply).frame(minWidth: 44, minHeight: 44)
                }
                .buttonStyle(.glass)
                .accessibilityIdentifier("reduce-other-apply")
            }
            if otherBad {
                InlineError(Strings.reduceTargetInvalid).accessibilityIdentifier("reduce-other-error")
            }
        }
    }

    private func targetButton(_ size: UInt64) -> some View {
        let picked = model.targetSize == size
        return Button {
            other = ""
            otherBad = false
            model.pick(size: size)
        } label: {
            Text(ReduceModel.targetText(size))
                .monospacedDigit()
                .lineLimit(1)
                .foregroundStyle(.primary)
                .frame(maxWidth: .infinity, minHeight: 44)
                .background(RoundedRectangle(cornerRadius: 10).fill(Color(.secondarySystemGroupedBackground)))
                .overlay(WithThemeColor { _ in RoundedRectangle(cornerRadius: 10).strokeBorder(picked ? Color(Palette.adaptiveAccent) : Color(.separator), lineWidth: picked ? 2 : 1) })
                .contentShape(RoundedRectangle(cornerRadius: 10))
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(picked ? .isSelected : [])
        .accessibilityIdentifier("reduce-target-\(size >> 20)")
    }

    /// Apply (or Done on the keyboard) in Target size's field: the copy for the size typed, or why
    /// it isn't one.
    private func applyOther() {
        guard let size = ReduceModel.typedSize(other) else {
            otherBad = true
            return
        }
        otherBad = false
        model.pick(size: size)
    }

    /// The size, said in the sizes' figures (they change), or what's happening.
    @ViewBuilder private var outcome: some View {
        VStack(alignment: .leading, spacing: 6) {
            if let said = model.said {
                let failed = if case .failed = model.outcome { true } else { false }
                Group {
                    if failed { InlineError(said) } else { Text(said).foregroundStyle(.primary) }
                }
                .font(.body.weight(.medium).monospacedDigit())
                .accessibilityIdentifier("reduce-size")
            } else {
                HStack(spacing: 8) {
                    ProgressView().accessibilityHidden(true)
                    Text(Strings.reduceWorking).foregroundStyle(.secondary)
                }
                .accessibilityElement(children: .combine)
                .accessibilityIdentifier("reduce-size")
            }
            // A signed file's copy keeps no signature (it's a rewrite): said here, not as another
            // sheet, since Save copy… leaves the signed file as it is.
            if model.signed {
                Text(Strings.reduceSigned)
                    .foregroundStyle(Color(.systemOrange))
                    .accessibilityIdentifier("reduce-signed")
            }
            if model.unsaved { Text(Strings.reduceUnsavedKept).foregroundStyle(.secondary) }
        }
        .fixedSize(horizontal: false, vertical: true)
        .font(.subheadline)
        .frame(maxWidth: .infinity, alignment: .leading)
        .textCase(nil)
    }

    /// Share and Save copy…, once there's a smaller copy; while it's made, Save copy… spins in its
    /// own width. Nothing when there's nothing worth saving.
    @ViewBuilder private var actions: some View {
        let working = model.outcome == nil
        if working || model.smaller != nil {
            HStack(spacing: 12) {
                Button { model.sharing = model.smaller } label: {
                    Label(Strings.share, systemImage: "square.and.arrow.up")
                        .frame(maxWidth: .infinity, minHeight: 44)
                }
                .buttonStyle(.glass)
                .disabled(working)
                .accessibilityIdentifier("reduce-share")
                Button { model.saving = model.smaller } label: {
                    Group {
                        if working { ProgressView().onPrimaryTint().accessibilityLabel(Strings.reduceWorking) } else { Text(Strings.reduceSaveCopy) }
                    }
                    .onPrimaryInk()
                    .frame(maxWidth: .infinity, minHeight: 44)
                }
                .buttonStyle(.glassProminent)
                .primaryTint()
                .disabled(working)
                .accessibilityIdentifier("reduce-save")
            }
        }
    }
}

/// Files' picker for saving a copy of `url`, opened in `folder` (the original's, where it can be
/// shown); `done` says whether it was saved.
struct SaveBeside: UIViewControllerRepresentable {
    let url: URL
    let folder: URL?
    let done: (Bool) -> Void

    func makeUIViewController(context: Context) -> UIDocumentPickerViewController {
        let picker = UIDocumentPickerViewController(forExporting: [url], asCopy: true)
        picker.directoryURL = folder
        picker.delegate = context.coordinator
        return picker
    }

    func updateUIViewController(_ vc: UIDocumentPickerViewController, context: Context) {}

    func makeCoordinator() -> Coordinator { Coordinator(done: done) }

    final class Coordinator: NSObject, UIDocumentPickerDelegate {
        let done: (Bool) -> Void
        init(done: @escaping (Bool) -> Void) { self.done = done }
        func documentPicker(_ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]) { done(true) }
        func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) { done(false) }
    }
}
