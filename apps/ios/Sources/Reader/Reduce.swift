import ReaderFFI
import SwiftUI
import UIKit

/// Reduce file size (⋯ ▸ Reduce file size…), the desktop's: a level picked, a smaller copy made in
/// the background (the core's, checked to open with every page, encrypted as the file is, unsaved
/// edits in it), its size against the file's, then saved beside the original (Files' picker opens
/// in its folder), shared, or put in the original's place. Each level's copy is kept while the
/// sheet is open, so going back to one shows it at once; the copies go with the sheet.
@MainActor @Observable
final class ReduceModel: Identifiable {
    enum Outcome {
        case made(URL, DocumentEdit.Reduced)
        case failed(String)
    }

    let id = UUID()
    /// The level picked: 0 Lossless, 1 Balanced, 2 Smallest (READER_REDUCE_*).
    private(set) var level = 0
    private(set) var outcomes: [Int: Outcome] = [:]
    /// The level whose copy is being made (one at a time: a big scan's copy takes memory).
    private(set) var running: Int?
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

    var outcome: Outcome? { outcomes[level] }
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

    /// Makes the copy for the level picked, unless it's made or another is under way (that one's
    /// end starts it).
    private func start() {
        guard !closed, running == nil, outcomes[level] == nil, let editing = session?.editing else {
            if running == nil { endBackground() }
            return
        }
        let l = level
        running = l
        let token = Cancel()
        cancel = token
        if background == nil { background = BackgroundTask() }
        let dir = folder.appending(path: "\(l)", directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let url = dir.appending(path: fileName)
        let started = CACurrentMediaTime()
        Perf.memory("reduce-start level=\(l)")
        editing.reduce(level: UInt32(l), to: url, cancel: token) { [weak self] r in
            Perf.report("reduce level=\(l) ms=\(String(format: "%.0f", (CACurrentMediaTime() - started) * 1000))" + ((try? r.get()).map { " before=\($0.before) after=\($0.after) images=\($0.images)" } ?? " failed"))
            Perf.memory("reduce-end level=\(l)")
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
            case let .success(made): self.outcomes[l] = .made(url, made)
            case let .failure(e): self.outcomes[l] = .failed(Strings.reduceCant((e as? DocumentEdit.Failure)?.detail ?? e.localizedDescription))
            }
            if l == self.level, let said = self.said { UIAccessibility.post(notification: .announcement, argument: said) }
            self.start()
        }
    }

    private func endBackground() {
        background?.end()
        background = nil
    }

    /// The copy made for the level picked, when it's smaller.
    var smaller: URL? {
        if case let .made(url, r) = outcome, r.smaller { return url }
        return nil
    }

    /// What the sheet says of the level picked: its size against the file's, or why there's none.
    var said: String? {
        switch outcome {
        case nil: nil
        case let .failed(why): why
        case let .made(_, r) where !r.smaller: Strings.reduceNoSmaller(Self.size(r.before))
        case let .made(_, r):
            Strings.reduceSmaller(Self.size(r.before), Self.size(r.after), NumberFormatter.localizedString(from: NSNumber(value: Int(r.percent.rounded())), number: .none))
        }
    }

    /// Sizes as Files shows them.
    static func size(_ bytes: Int64) -> String {
        ByteCountFormatter.string(fromByteCount: bytes, countStyle: .file)
    }

    /// The original replaced by the copy, then opened again from it.
    func replace() {
        guard replaceable, !replacing, let copy = smaller, let session, let editing = session.editing else { return }
        replacing = true
        editing.replace(with: copy) { [weak self, weak session] error in
            guard let self else { return }
            self.replacing = false
            if let error {
                self.outcomes[self.level] = .failed(Strings.reduceCant((error as NSError).localizedDescription))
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

    /// Each level's name and what it does, in the order the desktop offers them.
    private static let levels: [(String, String)] = [
        (Strings.reduceLossless, Strings.reduceLosslessAbout),
        (Strings.reduceBalanced, Strings.reduceBalancedAbout),
        (Strings.reduceSmallest, Strings.reduceSmallestAbout),
    ]

    var body: some View {
        NavigationStack {
            VStack(alignment: .leading, spacing: 14) {
                // The three levels at once (the desktop's segmented control): never scrolled for,
                // never under the actions.
                Picker(Strings.reduceCompression, selection: Binding(get: { model.level }, set: { model.pick($0) })) {
                    ForEach(0..<3, id: \.self) { Text(Self.levels[$0].0).tag($0) }
                }
                .pickerStyle(.segmented)
                .accessibilityIdentifier("reduce-levels")
                Text(Self.levels[model.level].1)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("reduce-about")
                Spacer(minLength: 0)
            }
            .padding(.horizontal, 20)
            .padding(.top, 8)
            .frame(maxWidth: .infinity, alignment: .leading)
            .navigationTitle(Strings.reduceTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(Strings.cancel) { dismiss() }
                }
            }
            // What it comes to, then what can be done with it: both always in view.
            .safeAreaInset(edge: .bottom) {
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
                .padding(.horizontal, 20)
                .padding(.top, 10)
                .padding(.bottom, 12)
                .frame(maxWidth: .infinity, alignment: .leading)
                .background(Color(.systemGroupedBackground))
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
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large])
        .presentationBackground(Color(.systemGroupedBackground))
        .onDisappear { model.close() }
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
