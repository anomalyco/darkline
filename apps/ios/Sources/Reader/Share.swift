import SwiftUI
import UIKit

/// Share: the system's sheet at once, with the document as it is now, and the app's own actions in
/// it (the open/share design's): Share pages…, Export to Word, Export to Excel. An action runs once
/// the sheet has gone.
extension ReaderSession {
    var shareActivities: [UIActivity] {
        var all: [UIActivity] = []
        // Pages are cut out by the editing session (a read-only document has none).
        if editing != nil {
            all.append(AppActivity("pages", title: Strings.sharePages, symbol: "rectangle.portrait.on.rectangle.portrait") { [weak self] in
                self?.afterShare = { self?.beginSharingPages() }
            })
        }
        all.append(AppActivity("word", title: Strings.exportToWord, symbol: "doc.richtext") { [weak self] in
            self?.afterShare = { self?.export(.word, toFiles: false) }
        })
        all.append(AppActivity("excel", title: Strings.exportToExcel, symbol: "tablecells") { [weak self] in
            self?.afterShare = { self?.export(.excel, toFiles: false) }
        })
        return all
    }

    /// The share sheet went: an action picked in it runs now (its own sheet can show).
    func shareClosed() {
        // After the sheet's way out (the action picked is set by then).
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.35) { [weak self] in
            guard let self, let run = self.afterShare else { return }
            self.afterShare = nil
            run()
        }
    }

    /// Share pages…: the pages, to pick those to share.
    func beginSharingPages() {
        selectedPages = []
        selectingPages = true
        sharePagesShown = true
    }

    /// The picked pages as a new PDF, named as Extract names it, for the share sheet.
    func sharePages(_ pages: [Int]) {
        guard let editing, !pages.isEmpty else { return }
        let base = (name as NSString).pathExtension.lowercased() == "pdf" ? (name as NSString).deletingPathExtension : name
        let dir = URL.temporaryDirectory.appending(path: "Share", directoryHint: .isDirectory).appending(path: UUID().uuidString, directoryHint: .isDirectory)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        let url = dir.appending(path: Strings.extractedName(pages.count, base, Self.pageRuns(pages)) + ".pdf")
        editing.run({ try $0.extract(pages: pages, to: url) }) { [weak self] r in
            switch r {
            case .success: self?.sharedPages = ExportedFile(url: url)
            case let .failure(e): self?.fail(Strings.couldntSharePages, error: e) { [weak self] in self?.sharePages(pages) }
            }
        }
    }

    /// The pages' share sheet went: their file goes, and the pages with it.
    func pagesShared() {
        if let f = sharedPages { try? FileManager.default.removeItem(at: f.url.deletingLastPathComponent()) }
        sharedPages = nil
        sharePagesShown = false
    }
}

/// One of the app's own actions in the system's share sheet.
final class AppActivity: UIActivity {
    private let type: UIActivity.ActivityType
    private let title: String
    private let image: UIImage?
    private let run: @MainActor @Sendable () -> Void

    init(_ id: String, title: String, symbol: String, run: @escaping @MainActor @Sendable () -> Void) {
        type = UIActivity.ActivityType((Bundle.main.bundleIdentifier ?? "reader") + "." + id)
        self.title = title
        image = UIImage(systemName: symbol)
        self.run = run
        super.init()
    }

    override class var activityCategory: UIActivity.Category { .action }
    override var activityType: UIActivity.ActivityType? { type }
    override var activityTitle: String? { title }
    override var activityImage: UIImage? { image }
    override func canPerform(withActivityItems activityItems: [Any]) -> Bool { true }

    override func perform() {
        let run = self.run
        Task { @MainActor in run() }
        activityDidFinish(true)
    }
}

/// Share pages…: Share for the pages picked.
struct SharePagesBar: View {
    @Bindable var session: ReaderSession

    var body: some View {
        Button { session.sharePages(session.selectedPages.sorted()) } label: {
            Label(Strings.share, systemImage: "square.and.arrow.up")
                .onPrimaryInk()
                .frame(maxWidth: .infinity, minHeight: 44)
        }
        // Home's Open a PDF: the app's contrast colour, legible light or dark.
        .buttonStyle(.glassProminent)
        .primaryTint()
        .padding(.horizontal, 16)
        .accessibilityIdentifier("share-pages")
    }
}
