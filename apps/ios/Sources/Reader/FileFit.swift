import ReaderFFI
import SwiftUI

// The document's file is no longer the one its unsaved edits were made on: another app (Files,
// iCloud Drive, the desktop) changed it, or it was moved or deleted. The edits stay on the bytes
// they were made on (the core keeps them with the journal), so the document shows as the person
// left it. A changed file asks what's done with them, as it opens, as the app comes back to it, and
// when Save is refused; a gone one says so in a bar, and saving goes to a new file. Nothing goes
// into the changed file, and nothing is dropped, unless the person says.

/// The question for a changed file: Save a copy…, Save anyway, Discard changes or Cancel.
struct FileAsk: Identifiable {
    let id = UUID()
    /// A save waiting on the answer (Save, Back's Save): whether the edits went where it asked.
    let saving: (@MainActor (Bool) -> Void)?
}

extension DocumentEdit.Fit {
    /// Why a save was refused, when it's the file (READER_STATUS_CHANGED, _GONE): nil for any
    /// other failure.
    init?(refused error: Error) {
        guard let status = (error as? DocumentEdit.Failure)?.status else { return nil }
        if status == READER_STATUS_CHANGED { self = .changed } else if status == READER_STATUS_GONE { self = .missing } else { return nil }
    }
}

extension ReaderSession {
    /// The file the edits were made on isn't there as it was (`fit`): changed, asked; gone, said in
    /// the bar, and a save waiting (`saving`) goes to a new file. The same file asks nothing.
    func fitFound(_ fit: DocumentEdit.Fit, saving: (@MainActor (Bool) -> Void)? = nil) {
        switch fit {
        case .same:
            return
        case .changed:
            fileAsk?.saving?(false)
            fileAsk = FileAsk(saving: saving)
        case .missing:
            fileGone = true
            if saving != nil { saveEditsCopy(saving) }
        }
    }

    /// Back to the document (the app active again) with unsaved edits: whether its file changed
    /// or went meanwhile.
    func checkFit() {
        guard editState.unsaved, fileAsk == nil, !fileGone, let editing else { return }
        editing.run({ $0.fit }) { [weak self] r in if case let .success(fit) = r { self?.fitFound(fit) } }
    }

    /// Save anyway: the person's version written over the file that changed.
    func replaceFile(_ ask: FileAsk) {
        fileAsk = nil
        saveNow(over: true, done: ask.saving)
    }

    /// Discard changes: dropped, the document shown as its file is now.
    func discardEdits(_ ask: FileAsk) {
        fileAsk = nil
        edit({ try $0.discard() }) { r in
            if case .success = r { ask.saving?(true) } else { ask.saving?(false) }
        }
    }

    /// Cancel: the document stays open, its edits journaled, nothing saved.
    func cancelAsk(_ ask: FileAsk) {
        fileAsk = nil
        ask.saving?(false)
    }

    /// Save a copy… (a changed file's or a gone one's): the edits written to a new file in the
    /// app's own folder, which stays (Files: On My iPhone › the app) whether or not the person then
    /// puts it somewhere else; the window opens it where it ends up, in this one's place (its tab on
    /// the iPad). A save waiting (`saving`) hears that its file wasn't written: the reader or tab
    /// stays, for the copy to take its place.
    func saveEditsCopy(_ saving: (@MainActor (Bool) -> Void)? = nil) {
        fileAsk = nil
        let folder = URL.documentsDirectory
        var copy = folder.appending(path: "\(name).pdf"), n = 2
        while FileManager.default.fileExists(atPath: copy.path) {
            copy = folder.appending(path: "\(name) \(n).pdf")
            n += 1
        }
        saveCopy(kept: copy) { [weak self] ok in
            if !ok { self?.saveFailure = SaveFailure(readOnly: false) }
            saving?(false)
        }
    }
}

/// The question, the copy's placing, and the check as the app comes back.
struct FileFitLayer: ViewModifier {
    @Bindable var session: ReaderSession
    @Environment(\.scenePhase) private var phase

    func body(content: Content) -> some View {
        content
            .alert(Strings.fileChanged(session.name), isPresented: Binding(get: { session.fileAsk != nil }, set: { if !$0 { session.fileAsk = nil } })) {
                Button(Strings.saveCopy) { if let a = session.fileAsk { session.saveEditsCopy(a.saving) } }
                Button(Strings.saveAnyway) { if let a = session.fileAsk { session.replaceFile(a) } }
                Button(Strings.discardChanges, role: .destructive) { if let a = session.fileAsk { session.discardEdits(a) } }
                Button(Strings.cancel, role: .cancel) { if let a = session.fileAsk { session.cancelAsk(a) } }
            } message: {
                Text(Strings.fileChangedAbout)
            }
            // Put somewhere, it opens there; left where it was written (the app's own folder), it
            // opens from there.
            .fileMover(isPresented: Binding(get: { session.fitCopy != nil }, set: { if !$0 { session.fitCopy = nil } }), file: session.fitCopy) { result in
                if case let .success(placed) = result { session.onReopen?(placed) }
            } onCancellation: {
                if let copy = session.fitCopy { session.onReopen?(copy) }
            }
            .onChange(of: phase) { _, p in if p == .active { session.checkFit() } }
    }
}

/// Under the top bar, in their own room (the pages start under them, never covered): the file is
/// gone (its edits saved only to a new file, Save a copy…), and the unsaved edits couldn't be kept
/// in the journal (the device out of storage, its folder not writable: they'd go with a crash), till
/// a write succeeds. Editing goes on under both.
struct FileNotices: View {
    let session: ReaderSession

    var body: some View {
        let failed = session.editState.unsaved && !session.editState.journaled
        if session.fileGone || failed {
            VStack(alignment: .leading, spacing: 8) {
                if session.fileGone {
                    ViewThatFits(in: .horizontal) {
                        HStack(spacing: 12) {
                            gone
                            Spacer(minLength: 0)
                            save
                        }
                        VStack(alignment: .leading, spacing: 8) {
                            gone
                            save
                        }
                    }
                }
                if failed {
                    Label(Strings.journalFailed, systemImage: "exclamationmark.triangle")
                        .foregroundStyle(Color(.danger))
                        .accessibilityIdentifier("journal-failed")
                }
            }
            .font(.footnote)
            .fixedSize(horizontal: false, vertical: true)
            .dynamicTypeSize(...DynamicTypeSize.accessibility1)
            .padding(.horizontal, 16)
            .padding(.vertical, 10)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(.bar)
            .overlay(alignment: .bottom) { Divider() }
        }
    }

    private var gone: some View {
        Label(Strings.fileMissing(session.name), systemImage: "doc.questionmark")
            .accessibilityIdentifier("file-missing")
    }

    private var save: some View {
        Button(Strings.saveCopy) { session.saveEditsCopy() }
            .buttonStyle(.bordered)
            .accessibilityIdentifier("file-missing-save")
    }
}