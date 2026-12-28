import UIKit
import XCTest

/// The critical paths, once: a document opens, its first page is drawn, and the pages scroll; its
/// edits are written only by Save, and kept until then, through a file changed or gone.
final class SmokeTests: XCTestCase {
    @MainActor
    func testOpenAndScroll() {
        let app = XCUIApplication()
        app.launchArguments = ["-ReaderSample"]
        app.launch()
        let first = app.descendants(matching: .any)["page-0"]
        XCTAssertTrue(first.waitForExistence(timeout: 10))
        // The tools: the phone's bar under the pages, the iPad's group in the top bar.
        let tools = app.windows.firstMatch.horizontalSizeClass == .regular ? "tool-highlight" : "tool-pages"
        XCTAssertTrue(app.descendants(matching: .any)[tools].waitForExistence(timeout: 5), tools)
        for _ in 0..<3 { app.swipeUp() }
        XCTAssertTrue(app.descendants(matching: .any)["page-2"].waitForExistence(timeout: 5))
    }

    /// Reduce file size, end to end: ⋯ ▸ Reduce file size… works out a smaller copy, says what it
    /// comes to, works out another level when one is picked, offers it to share or save only when it
    /// is smaller, and works out Target size's copy for its preset. READER_SHOTS=1 keeps a picture
    /// of each step for the review.
    @MainActor
    func testReduceFileSize() {
        let app = XCUIApplication()
        app.launchArguments = ["-ReaderSample"]
        app.launch()
        let any = app.descendants(matching: .any)
        XCTAssertTrue(any["page-0"].waitForExistence(timeout: 10))
        any["more"].firstMatch.tap()
        let open = any["reduce-open"].firstMatch
        XCTAssertTrue(open.waitForExistence(timeout: 5), "Reduce file size… isn't in the menu")
        open.tap()
        // The three levels and Target size, all of them reachable without scrolling (the segmented
        // control).
        let levels = app.segmentedControls["reduce-levels"].firstMatch
        XCTAssertTrue(levels.waitForExistence(timeout: 5), "no levels")
        XCTAssertEqual(levels.buttons.count, 4)
        for level in 0..<4 {
            XCTAssertTrue(levels.buttons.element(boundBy: level).isHittable, "level \(level) can't be tapped")
        }
        let outcome = any["reduce-size"].firstMatch
        XCTAssertTrue(outcome.waitForExistence(timeout: 5))
        let lossless = settled(outcome)
        shot(app, "1-lossless")
        // Another level: its own copy, and its own outcome.
        levels.buttons.element(boundBy: 1).tap()
        let balanced = settled(outcome, from: lossless)
        shot(app, "2-balanced")
        XCTAssertFalse(balanced.isEmpty)
        // A copy that is smaller is offered to save and to share; one that isn't, isn't.
        let save = any["reduce-save"].firstMatch
        let smaller = balanced.contains("→")
        XCTAssertEqual(save.exists, smaller, "Save copy… against “\(balanced)”")
        if smaller { XCTAssertTrue(any["reduce-share"].firstMatch.exists, "Share") }
        XCTAssertNotEqual(lossless, "", "no outcome for Lossless")
        // Target size: its presets, 2 MB's copy made at once, and what it comes to against it.
        levels.buttons.element(boundBy: 3).tap()
        XCTAssertTrue(any["reduce-target-2"].firstMatch.waitForExistence(timeout: 5), "no Target size presets")
        let fit = settled(outcome, from: balanced)
        shot(app, "3-target")
        XCTAssertFalse(fit.isEmpty, "no outcome for Target size")
    }

    // The file is written only when the person saves: leaving keeps the edits in the journal, back
    // as they were the next time the document opens; Back with edits asks (Save, Don't Save, Cancel).

    /// An edit, then Back: Cancel stays (and the edge swipe doesn't leave either), Don't Save
    /// leaves the file as it was and drops the edit.
    @MainActor
    func testBackAsksAndDontSaveKeepsTheFile() throws {
        let file = try document()
        let before = try Data(contentsOf: file)
        let app = open(file)
        let any = app.descendants(matching: .any)
        edit(app)
        back(app, "close-cancel")
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.005, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.9, dy: 0.5)))
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 5), "left the edited document without asking")
        back(app, "close-dont-save")
        XCTAssertTrue(any["page-0"].waitForNonExistence(timeout: 10), "Don't Save stayed")
        XCTAssertEqual(try Data(contentsOf: file), before, "Don't Save wrote the file")
        app.terminate()
        app.launch()
        XCTAssertTrue(any["title"].waitForExistence(timeout: 10), "Don't Save kept the edit")
    }

    /// An edit, then the app killed: it opens again with the edit back, edited, the file untouched.
    @MainActor
    func testKilledEditComesBack() throws {
        let file = try document()
        let before = try Data(contentsOf: file)
        let app = open(file)
        edit(app)
        app.terminate()
        XCTAssertEqual(try Data(contentsOf: file), before, "the file was written without Save")
        app.launch()
        XCTAssertTrue(app.descendants(matching: .any)["title-edited"].waitForExistence(timeout: 10), "the edit isn't back")
        XCTAssertEqual(try Data(contentsOf: file), before, "the file was written without Save")
        back(app, "close-dont-save")
    }

    /// An edit, Back, Save: the file has it.
    @MainActor
    func testBackSaveWritesTheFile() throws {
        let file = try document()
        let before = try Data(contentsOf: file)
        let app = open(file)
        edit(app)
        back(app, "close-save")
        XCTAssertTrue(app.descendants(matching: .any)["page-0"].waitForNonExistence(timeout: 10), "Save stayed")
        XCTAssertNotEqual(try Data(contentsOf: file), before, "Save didn't write the file")
    }


    /// A script password prompt with a demoted title keeps its question label fully visible and
    /// unclipped above the answer field, even when the keyboard shrinks the safe area on iPhone.
    @MainActor
    func testScriptPasswordPromptShowsQuestionUnclipped() throws {
        let file = try passwordPromptDocument()
        let app = open(file)
        let any = app.descendants(matching: .any)
        let dialog = any["script-dialog"].firstMatch
        let subtitle = any["script-subtitle"].firstMatch
        let message = any["script-message"].firstMatch
        let answer = any["script-answer"].firstMatch
        let hint = any["script-password-hint"].firstMatch

        XCTAssertTrue(dialog.waitForExistence(timeout: 10), "script dialog did not appear")
        XCTAssertTrue(subtitle.waitForExistence(timeout: 5), "demoted subtitle missing")
        XCTAssertTrue(message.waitForExistence(timeout: 5), "question message missing")
        XCTAssertTrue(answer.waitForExistence(timeout: 5), "password field missing")
        XCTAssertTrue(hint.waitForExistence(timeout: 5), "password hint missing")
        XCTAssertTrue(message.isHittable, "question label is not visible")

        let df = dialog.frame
        let sf = subtitle.frame
        let mf = message.frame
        let af = answer.frame
        XCTAssertGreaterThanOrEqual(mf.height, 19, "question label height clipped: \(mf)")
        XCTAssertGreaterThanOrEqual(mf.height, sf.height, "question label (\(mf.height)) squeezed shorter than footnote subtitle (\(sf.height))")
        XCTAssertGreaterThanOrEqual(mf.minY, df.minY, "question label clipped above dialog")
        XCTAssertLessThanOrEqual(mf.maxY, af.minY + 1, "question label clipped into answer field (\(mf) vs \(af))")
        XCTAssertLessThanOrEqual(mf.maxY, df.maxY, "question label clipped below dialog")

        let cancel = any["script-cancel"].firstMatch
        XCTAssertTrue(cancel.waitForExistence(timeout: 5), "Cancel button missing")
        cancel.tap()
        XCTAssertTrue(dialog.waitForNonExistence(timeout: 5), "Cancel did not close script dialog")
    }

    /// A minimal one-page PDF whose OpenAction asks for a password with a script-supplied title.
    private func passwordPromptDocument() throws -> URL {
        let js = #"app.response({ cQuestion: "Enter your account password:", cTitle: "Account Security", bPassword: true });"#
        let escaped = js.replacingOccurrences(of: "\\", with: "\\\\")
            .replacingOccurrences(of: "(", with: "\\(")
            .replacingOccurrences(of: ")", with: "\\)")
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R /OpenAction 4 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /S /JavaScript /JS (\(escaped)) >>",
        ]
        var out = "%PDF-1.7\n"
        var offsets = [0]
        for (idx, body) in objs.enumerated() {
            offsets.append(out.utf8.count)
            out += "\(idx + 1) 0 obj\n\(body)\nendobj\n"
        }
        let xref = out.utf8.count
        out += "xref\n0 \(objs.count + 1)\n0000000000 65535 f \n"
        for off in offsets.dropFirst() {
            out += String(format: "%010d 00000 n \n", off)
        }
        out += "trailer\n<< /Size \(objs.count + 1) /Root 1 0 R >>\nstartxref\n\(xref)\n%%EOF\n"
        let url = FileManager.default.temporaryDirectory.appending(path: "prompt-\(UUID().uuidString.prefix(8)).pdf")
        try Data(out.utf8).write(to: url)
        return url
    }

    // The file changed or went under unsaved edits: they stay, on the bytes they were made on, and
    // the person says what's done with them.

    /// An edit, the app killed, another app changing the file: it opens as left, edited, and asks.
    /// Save as Copy leaves the changed file as it is; Replace writes the person's version over it.
    @MainActor
    func testChangedFileAsks() throws {
        let file = try document()
        let app = open(file)
        edit(app)
        app.terminate()
        let changed = try document(at: file, text: "Changed by another app.")
        app.launch()
        let any = app.descendants(matching: .any)
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 10), "the edit isn't back")
        answer(app, .cancel)
        XCTAssertEqual(try Data(contentsOf: file), changed, "Cancel wrote the file")
        // Save asks the same, and Replace writes it.
        back(app, "close-save")
        answer(app, .replace)
        XCTAssertTrue(any["page-0"].waitForNonExistence(timeout: 10), "Replace didn't leave")
        XCTAssertNotEqual(try Data(contentsOf: file), changed, "Replace didn't write the file")
        app.terminate()

        let other = try document()
        let copying = open(other)
        edit(copying)
        copying.terminate()
        let changedToo = try document(at: other, text: "Changed by another app.")
        copying.launch()
        answer(copying, .copy)
        XCTAssertEqual(try Data(contentsOf: other), changedToo, "Save as Copy wrote the changed file")
    }

    /// An edit, the app killed, the file deleted: it opens from what the app kept, edited, and saving
    /// goes to a new file.
    @MainActor
    func testDeletedFileKeepsTheEdits() throws {
        let file = try document()
        let app = open(file)
        edit(app)
        app.terminate()
        try FileManager.default.removeItem(at: file)
        app.launch()
        let any = app.descendants(matching: .any)
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 10), "the edits didn't open")
        XCTAssertTrue(any["file-missing"].exists, "the file's gone without a word")
        // Save writes the edits to a new file (then offered to put somewhere), not where it was.
        back(app, "close-save")
        XCTAssertTrue(any["title"].waitForExistence(timeout: 10), "Save didn't write the edits to a new file")
        XCTAssertFalse(FileManager.default.fileExists(atPath: file.path), "saved where the file was")
    }

    /// Fit width / Fit page in ⋯ share the row equally, stay mutually exclusive on repeat taps,
    /// and keep a full-cell selection pill across opens instead of collapsing to an icon square.
    @MainActor
    func testMoreMenuFitSelectionPillSpansCell() {
        continueAfterFailure = false
        let app = XCUIApplication()
        app.launchArguments = ["-ReaderSample"]
        app.launch()
        let any = app.descendants(matching: .any)
        XCTAssertTrue(any["page-0"].waitForExistence(timeout: 10))

        let more = any["more"].firstMatch
        let fitWidth = any["fit-width"].firstMatch
        let fitPage = any["fit-page"].firstMatch
        let widthCell = app.cells.containing(.any, identifier: "fit-width").firstMatch
        let pageCell = app.cells.containing(.any, identifier: "fit-page").firstMatch

        func openMore() {
            XCTAssertTrue(more.waitForExistence(timeout: 5), "⋯ button missing")
            more.tap()
            XCTAssertTrue(fitWidth.waitForExistence(timeout: 5), "fit-width not in ⋯ menu")
            XCTAssertTrue(fitPage.waitForExistence(timeout: 5), "fit-page not in ⋯ menu")
            XCTAssertTrue(widthCell.waitForExistence(timeout: 5), "fit-width cell missing")
            XCTAssertTrue(pageCell.waitForExistence(timeout: 5), "fit-page cell missing")
        }

        func assertPill(selected: XCUIElement, unselected: XCUIElement, context: String) {
            let sf = selected.frame
            let uf = unselected.frame
            XCTAssertLessThanOrEqual(abs(sf.width - uf.width), 2, "\(context): fit cells unequal (\(sf) vs \(uf))")
            XCTAssertGreaterThanOrEqual(sf.width, 90, "\(context): fit cell unexpectedly narrow (\(sf))")
            XCTAssertTrue(selected.isSelected, "\(context): active fit cell not selected")
            XCTAssertFalse(unselected.isSelected, "\(context): inactive fit cell still selected")
            let pill = selected.children(matching: .other).firstMatch
            XCTAssertTrue(pill.waitForExistence(timeout: 2), "\(context): selected pill backdrop missing")
            let pf = pill.frame
            XCTAssertGreaterThanOrEqual(pf.width, sf.width - 12, "\(context): selected pill collapsed (\(pf) inside \(sf))")
            XCTAssertGreaterThanOrEqual(pf.height, 36, "\(context): selected pill height collapsed (\(pf))")
            XCTAssertGreaterThan(pf.width, pf.height, "\(context): selected pill collapsed to square (\(pf))")
        }

        func tapAndReopen(_ button: XCUIElement, context: String) {
            button.tap()
            XCTAssertTrue(button.waitForNonExistence(timeout: 5), "\(context): ⋯ menu did not dismiss after tap")
            openMore()
        }

        // Normalize to Fit width first in case a previous run left Fit page active.
        openMore()
        if !widthCell.isSelected {
            tapAndReopen(fitWidth, context: "normalize to Fit width")
        }
        assertPill(selected: widthCell, unselected: pageCell, context: "initial Fit width")

        // Switch to Fit page and verify full-cell pill on reopen.
        tapAndReopen(fitPage, context: "select Fit page")
        assertPill(selected: pageCell, unselected: widthCell, context: "after selecting Fit page")

        // Tapping the already-selected option must keep it selected.
        tapAndReopen(fitPage, context: "re-tap Fit page")
        assertPill(selected: pageCell, unselected: widthCell, context: "after re-tapping Fit page")

        // Switch back to Fit width (restoring default) and verify full-cell pill.
        tapAndReopen(fitWidth, context: "restore Fit width")
        assertPill(selected: widthCell, unselected: pageCell, context: "after restoring Fit width")
    }

    /// The file-changed question's answers, in its order (its buttons carry no identifiers).
    enum Fit: Int { case copy, replace, discard, cancel }

    /// `fit` to the file-changed question, once it shows.
    @MainActor
    private func answer(_ app: XCUIApplication, _ fit: Fit) {
        let alert = app.alerts.firstMatch
        XCTAssertTrue(alert.waitForExistence(timeout: 10), "no question for the changed file")
        XCTAssertEqual(alert.buttons.count, 4)
        alert.buttons.element(boundBy: fit.rawValue).tap()
    }
    /// A one-page PDF of the test's own, for the reader to edit.
    private func document() throws -> URL {
        let url = FileManager.default.temporaryDirectory.appending(path: "edit-\(UUID().uuidString.prefix(8)).pdf")
        _ = try document(at: url, text: "A page to draw on.")
        return url
    }

    /// A one-page PDF saying `text` written at `url` (another app's write, for one already there).
    @discardableResult
    private func document(at url: URL, text: String) throws -> Data {
        let data = UIGraphicsPDFRenderer(bounds: CGRect(x: 0, y: 0, width: 612, height: 792)).pdfData { c in
            c.beginPage()
            (text as NSString).draw(at: CGPoint(x: 72, y: 72), withAttributes: [.font: UIFont.systemFont(ofSize: 24)])
        }
        try data.write(to: url)
        return data
    }

    @MainActor
    private func open(_ file: URL) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = ["-ReaderOpen", file.path]
        app.launch()
        XCTAssertTrue(app.descendants(matching: .any)["page-0"].waitForExistence(timeout: 10))
        return app
    }

    /// A pen stroke on the first page: the document edited.
    @MainActor
    private func edit(_ app: XCUIApplication) {
        let any = app.descendants(matching: .any)
        any["tool-draw"].firstMatch.tap()
        let page = any["page-0"].firstMatch
        page.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.25)).press(forDuration: 0.05, thenDragTo: page.coordinate(withNormalizedOffset: CGVector(dx: 0.6, dy: 0.4)))
        any["draw-done"].firstMatch.tap()
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 5), "the stroke isn't an edit")
    }

    /// Back, and `answer` to its question.
    @MainActor
    private func back(_ app: XCUIApplication, _ answer: String) {
        app.descendants(matching: .any)["reader-back"].firstMatch.tap()
        let button = app.alerts.buttons[answer].firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: 5), answer)
        button.tap()
    }
    /// The outcome once it stops saying it's working (the copy is made off the main thread);
    /// `from`: the line before, so a level's own outcome isn't read as the one before it.
    @MainActor
    private func settled(_ outcome: XCUIElement, from: String = "") -> String {
        let changed = Date().addingTimeInterval(30)
        while Date() < changed, outcome.label == from, !from.isEmpty {
            Thread.sleep(forTimeInterval: 0.25)
        }
        let deadline = Date().addingTimeInterval(60)
        var label = outcome.label
        while Date() < deadline, label.isEmpty || label.hasSuffix("…") {
            Thread.sleep(forTimeInterval: 0.25)
            label = outcome.label
        }
        return label
    }

    /// A picture of the step, for the review (READER_SHOTS=1), named so the order reads.
    @MainActor
    private func shot(_ app: XCUIApplication, _ name: String) {
        guard ProcessInfo.processInfo.environment["READER_SHOTS"] == "1" else { return }
        let shot = XCTAttachment(screenshot: app.windows.firstMatch.screenshot())
        shot.name = name
        shot.lifetime = .keepAlways
        add(shot)
    }
}
