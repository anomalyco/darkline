import ReaderFFI
import SwiftUI
import UIKit

/// Export: the whole document as the reading flow reads it, written to a file of its own. ⋯ ▸
/// Export… opens the Export sheet (Android's: Word or Excel, or Convert to PDF… for a read-only
/// document, then Save to Files…); Share's Export to Word and Export to Excel offer the file in the
/// share sheet.
enum ExportFormat: Sendable {
    case pdf, word, excel

    var code: UInt32 {
        switch self {
        case .pdf: UInt32(READER_EXPORT_PDF)
        case .word: UInt32(READER_EXPORT_DOCX)
        case .excel: UInt32(READER_EXPORT_XLSX)
        }
    }

    var fileExtension: String {
        switch self {
        case .pdf: "pdf"
        case .word: "docx"
        case .excel: "xlsx"
        }
    }

    var title: String {
        switch self {
        case .pdf: "PDF"
        case .word: Strings.exportWord
        case .excel: Strings.exportExcel
        }
    }

    /// The PDF conversion has no separate description: the action's name says it.
    var about: String {
        switch self {
        case .pdf: ""
        case .word: Strings.exportWordAbout
        case .excel: Strings.exportExcelAbout
        }
    }

    var symbol: String {
        switch self {
        case .pdf: "doc"
        case .word: "doc.richtext"
        case .excel: "tablecells"
        }
    }
}

/// An export under way, for its progress and Cancel; `toFiles`: the Export sheet's (saved where the
/// reader picks), else Share's (offered in the share sheet).
struct ExportJob: Identifiable {
    let id = UUID()
    let format: ExportFormat
    let toFiles: Bool
    let cancel = Cancel()
}

/// A finished export: the file to save or share.
struct ExportedFile: Identifiable {
    let id = UUID()
    let url: URL
}

/// Why an export gave no file.
enum ExportProblem: Equatable {
    /// Excel: the document has no tables (the core's report counts none); no file is made.
    case noTables
    /// The file couldn't be written (a full disk, as a rule).
    case write
    /// The core couldn't make it; its words say why.
    case failed(String)

    var message: String {
        switch self {
        case .noTables: Strings.exportNoTables
        case .write: Strings.exportCantWrite
        case let .failed(why): Strings.exportFailed(why)
        }
    }
}

extension ReaderSession {
    /// Exports are written into a folder of their own, each job's in a folder of its own in it,
    /// which goes with its job (cancelled, failed, saved or shared).
    nonisolated private static var exportFolder: URL { URL.temporaryDirectory.appending(path: "Export", directoryHint: .isDirectory) }

    /// What a run of the app before left there (killed with a file being shared), once a launch,
    /// before its first export: never as each export begins, which took another window's job's
    /// file from under its share sheet or its save.
    nonisolated private static let sweptExports: Void = { try? FileManager.default.removeItem(at: exportFolder) }()

    func export(_ format: ExportFormat, toFiles: Bool) {
        guard exporting == nil, let doc = pagesDocument as? FfiDocument else { return }
        let job = ExportJob(format: format, toFiles: toFiles)
        exporting = job
        exportNote = nil
        let base = (name as NSString).pathExtension.lowercased() == "pdf" ? (name as NSString).deletingPathExtension : name
        let folder = Self.exportFolder
        let dir = folder.appending(path: job.id.uuidString, directoryHint: .isDirectory)
        let url = dir.appending(path: base + "." + format.fileExtension)
        let started = CACurrentMediaTime()
        DispatchQueue.global(qos: .userInitiated).async {
            Self.sweptExports
            try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
            let (status, tables, error) = doc.export(format: format.code, to: url, cancel: job.cancel)
            // Excel without tables: the core writes the text instead, and its report counts none.
            let noTables = format == .excel && status == READER_STATUS_OK && tables == 0
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    Perf.report("export \(format.fileExtension) ms=\(String(format: "%.0f", (CACurrentMediaTime() - started) * 1000)) status=\(status.rawValue) no-tables=\(noTables)")
                    // Cancelled (or another began): nothing to show.
                    guard self.exporting?.id == job.id, !job.cancel.isCancelled else {
                        try? FileManager.default.removeItem(at: dir)
                        return
                    }
                    self.exporting = nil
                    if status == READER_STATUS_OK, !noTables {
                        if toFiles { self.exportToSave = ExportedFile(url: url) } else { self.exported = ExportedFile(url: url) }
                        return
                    }
                    try? FileManager.default.removeItem(at: dir)
                    let problem: ExportProblem = noTables ? .noTables : status == READER_STATUS_IO ? .write : .failed(error)
                    if toFiles {
                        // Said in the Export sheet, under the choices.
                        self.exportNote = problem
                    } else if noTables {
                        // A choice: Word instead.
                        self.exportProblem = problem
                    } else {
                        self.fail(Strings.couldntExport, detail: problem.message) { [weak session = self] in session?.export(format, toFiles: false) }
                    }
                }
            }
        }
    }

    func cancelExport() {
        exporting?.cancel.cancel()
        exporting = nil
    }

    /// Opens the Export sheet: ⋯ ▸ Export… (PDF picked when the document can be converted, as
    /// Android's first choice) or Convert to PDF…, PDF picked.
    func showExport(_ format: ExportFormat? = nil) {
        exportProblem = nil
        exportNote = nil
        if let format {
            exportFormat = format
        } else if canConvertToPdf {
            exportFormat = .pdf
        }
        exportShown = true
    }

    /// Converts a read-only document to an editable PDF copy: the Export sheet, its PDF format picked.
    func convertToPdf() {
        guard canConvertToPdf else { return }
        showExport(.pdf)
    }

    /// The share sheet or the save closed: the file goes (anything that kept it has its own copy).
    func exportShared() {
        for f in [exported, exportToSave].compactMap({ $0 }) { try? FileManager.default.removeItem(at: f.url.deletingLastPathComponent()) }
        exported = nil
        exportToSave = nil
    }
}

/// ⋯ ▸ Export…: Word or Excel, what each holds, and Save to Files… (the spinner in it while the file
/// is written); no tables said under Excel, a failure under the choices. As Android's sheet.
struct ExportSheet: View {
    @Bindable var session: ReaderSession
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        let busy = session.exporting?.toFiles == true
        NavigationStack {
            List {
                Section {
                    if session.canConvertToPdf { choice(.pdf) }
                    choice(.word)
                    choice(.excel)
                } footer: {
                    if let note = session.exportNote, note != .noTables { InlineError(note.message) }
                }
            }
            .scrollEdgeEffectStyle(.soft, for: .vertical)
            .navigationTitle(Strings.export)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(Strings.cancel) {
                        session.cancelExport()
                        dismiss()
                    }
                }
            }
            .safeAreaInset(edge: .bottom) {
                Button { session.export(session.exportFormat, toFiles: true) } label: {
                    Group {
                        if busy { ProgressView().onPrimaryTint().accessibilityLabel(Strings.exporting) } else { Text(Strings.saveToFiles) }
                    }
                    .onPrimaryInk()
                    .frame(maxWidth: .infinity, minHeight: 44)
                }
                .buttonStyle(.glassProminent)
                .primaryTint()
                .padding(.horizontal, 20)
                .padding(.bottom, 12)
            }
            .fileMover(isPresented: Binding(get: { session.exportToSave != nil }, set: { if !$0 { session.exportShared() } }), file: session.exportToSave?.url) { result in
                if case .success = result { dismiss() }
            }
        }
        // Whole height at the accessibility sizes: half a screen clipped the choices and the button.
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large])
        // Opaque: the page's text showing through cost its words their contrast (the accessibility
        // audit's), and read as text there.
        .presentationBackground(Color(.systemGroupedBackground))
        .onDisappear {
            session.cancelExport()
            session.exportNote = nil
        }
    }

    private func choice(_ f: ExportFormat) -> some View {
        Button {
            session.exportFormat = f
            session.exportNote = nil
        } label: {
            HStack(alignment: .firstTextBaseline, spacing: 12) {
                // Its symbol only where there's room (at the accessibility sizes the words need it).
                if !typeSize.isAccessibilitySize { Image(systemName: f.symbol).frame(width: 28).accessibilityHidden(true) }
                VStack(alignment: .leading, spacing: 3) {
                    Text(f.title).foregroundStyle(.primary)
                    if !f.about.isEmpty { Text(f.about).font(.subheadline).foregroundStyle(.secondary) }
                    if f == .excel, session.exportNote == .noTables {
                        InlineError(Strings.exportNoTables)
                    }
                }
                Spacer()
                if session.exportFormat == f { Image(systemName: "checkmark").accentInk().accessibilityHidden(true) }
            }
            .frame(minHeight: 44)
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityAddTraits(session.exportFormat == f ? .isSelected : [])
    }
}

/// While Share's export runs: what it's doing, and Cancel; the reader waits behind it.
struct ExportProgress: View {
    let job: ExportJob
    let cancel: () -> Void

    var body: some View {
        ZStack {
            Color.black.opacity(0.15).ignoresSafeArea()
            VStack(spacing: 14) {
                ProgressView()
                Text(Strings.exporting)
                    .font(.headline)
                    .multilineTextAlignment(.center)
                Button(Strings.cancel, role: .cancel, action: cancel)
                    .buttonStyle(.bordered)
                    .frame(minHeight: 44)
            }
            .padding(24)
            .frame(minWidth: 240)
            .surface(in: .rect(cornerRadius: 16))
            .accessibilityElement(children: .contain)
            .accessibilityAddTraits(.isModal)
        }
        .onAppear { UIAccessibility.post(notification: .announcement, argument: Strings.exporting) }
    }
}

/// The system share sheet for a file, with `activities` of the app's own in it.
struct ShareFile: UIViewControllerRepresentable {
    let url: URL
    var activities: [UIActivity] = []
    let done: () -> Void

    func makeUIViewController(context: Context) -> UIActivityViewController {
        let vc = UIActivityViewController(activityItems: [url], applicationActivities: activities.isEmpty ? nil : activities)
        vc.completionWithItemsHandler = { _, _, _, _ in done() }
        return vc
    }

    func updateUIViewController(_ vc: UIActivityViewController, context: Context) {}
}
