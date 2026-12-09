import UIKit
import XCTest

/// The iPad's tabs, end to end where the core's tear suite can't reach: the strip and its ×, the
/// close question, dragging a tab, the keyboard, a background tab's sound, and a window's tabs back
/// after the app is killed. The phone has no tabs: these skip there.
final class TabTests: XCTestCase {
    override func setUp() async throws {
        let pad = await MainActor.run { UIDevice.current.userInterfaceIdiom == .pad }
        try XCTSkipUnless(pad, "tabs are the iPad's")
        continueAfterFailure = false
    }

    /// Each document opened gets a tab (the strip from two on, All tabs only when they don't fit); a
    /// tap switches; × closes the active tab and its right neighbour shows; ⌘W closes one, and with
    /// one tab left the strip goes; ⇧⌘T brings it back.
    @MainActor
    func testOpenSwitchClose() throws {
        let files = try (0..<3).map { try document("switch\($0)") }
        let app = launch(files)
        let any = app.descendants(matching: .any)
        waitForTabs(app, 3)
        XCTAssertTrue(tab(app, files[2]).isSelected, "the document opened last isn't the one shown")
        XCTAssertFalse(any["tab-all"].exists, "All tabs while every tab fits")
        activeWhole(app)
        // The keys: ⌘1 the first tab, ⌘9 the last, ⇧⌘[ the one before.
        app.typeKey("1", modifierFlags: .command)
        XCTAssertTrue(selected(tab(app, files[0])), "⌘1 didn't show the first tab")
        app.typeKey("9", modifierFlags: .command)
        XCTAssertTrue(selected(tab(app, files[2])), "⌘9 didn't show the last tab")
        app.typeKey("[", modifierFlags: [.command, .shift])
        XCTAssertTrue(selected(tab(app, files[1])), "⇧⌘[ didn't show the tab before")
        tab(app, files[0]).tap()
        XCTAssertTrue(selected(tab(app, files[0])), "a tap didn't switch")
        activeWhole(app)
        tapClose(tab(app, files[0]))
        waitForTabs(app, 2)
        XCTAssertTrue(selected(tab(app, files[1])), "closing the active tab didn't show its right neighbour")
        app.typeKey("w", modifierFlags: .command)
        XCTAssertTrue(any["tab-strip"].waitForNonExistence(timeout: 5), "the strip stayed with one tab")
        app.typeKey("t", modifierFlags: [.command, .shift])
        waitForTabs(app, 2)
        XCTAssertTrue(selected(tab(app, files[1])), "⇧⌘T didn't reopen the tab closed last")
    }

    /// Closing an edited tab asks: Cancel keeps it; Don't Save closes it, the file as it was.
    @MainActor
    func testCloseEditedAsks() throws {
        let files = try (0..<2).map { try document("ask\($0)") }
        let before = try Data(contentsOf: files[1])
        let app = launch(files)
        waitForTabs(app, 2)
        edit(app)
        XCTAssertTrue(tab(app, files[1]).identifier.contains("edited"), "the edited tab has no dot")
        app.typeKey("w", modifierFlags: .command)
        answer(app, "close-cancel")
        XCTAssertEqual(tabs(app).count, 2, "Cancel closed the tab")
        tapClose(tab(app, files[1]))
        answer(app, "close-dont-save")
        XCTAssertTrue(app.descendants(matching: .any)["tab-strip"].waitForNonExistence(timeout: 5), "Don't Save didn't close the tab")
        XCTAssertEqual(try Data(contentsOf: files[1]), before, "Don't Save wrote the file")
    }

    /// Close other tabs closes the clean ones at once and asks once for each edited one, in turn:
    /// Don't Save leaves its file as it was, Save writes it.
    @MainActor
    func testCloseOthersAsksForEachEdited() throws {
        let files = try (0..<3).map { try document("others\($0)") }
        let before = try files.map { try Data(contentsOf: $0) }
        let app = launch(files)
        waitForTabs(app, 3)
        edit(app)
        tab(app, files[0]).tap()
        XCTAssertTrue(selected(tab(app, files[0])))
        edit(app)
        tab(app, files[1]).tap()
        XCTAssertTrue(selected(tab(app, files[1])))
        menu(app, files[1], "tab-menu-close-others")
        answer(app, "close-dont-save")
        answer(app, "close-save")
        XCTAssertTrue(app.descendants(matching: .any)["tab-strip"].waitForNonExistence(timeout: 10), "the other tabs stayed")
        XCTAssertEqual(try Data(contentsOf: files[0]), before[0], "Don't Save wrote the file")
        XCTAssertNotEqual(try Data(contentsOf: files[2]), before[2], "Save didn't write the file")
    }

    /// Back with two or more tabs goes Home without asking and writes nothing; opening a document
    /// there brings the reader back with every tab, the edited one still edited.
    @MainActor
    func testBackKeepsTheTabs() throws {
        let files = try (0..<2).map { try document("back\($0)") }
        let before = try Data(contentsOf: files[1])
        let app = launch(files)
        waitForTabs(app, 2)
        edit(app)
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.005, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.9, dy: 0.5)))
        XCTAssertTrue(app.descendants(matching: .any)["tab-strip"].waitForNonExistence(timeout: 5), "Back didn't go Home")
        XCTAssertFalse(app.alerts.firstMatch.exists, "Back with tabs asked")
        XCTAssertEqual(try Data(contentsOf: files[1]), before, "leaving wrote the file")
        app.buttons.matching(NSPredicate(format: "label CONTAINS %@", name(files[0]))).firstMatch.tap()
        waitForTabs(app, 2)
        XCTAssertTrue(selected(tab(app, files[0])))
        XCTAssertTrue(tab(app, files[1]).identifier.contains("edited"), "the tab kept isn't edited")
    }

    /// Touch, hold and drag moves a tab.
    @MainActor
    func testDragReorders() throws {
        let files = try (0..<3).map { try document("drag\($0)") }
        let app = launch(files)
        waitForTabs(app, 3)
        tab(app, files[0]).press(forDuration: 1.2, thenDragTo: tab(app, files[2]))
        let first = tabs(app).element(boundBy: 0)
        XCTAssertTrue(first.waitForExistence(timeout: 5))
        XCTAssertFalse(first.label.hasPrefix(name(files[0])), "the dragged tab didn't move")
        activeWhole(app)
    }

    /// Tabs that don't fit: All tabs lists them all, and picking one shows it. The active tab is
    /// whole in the strip whatever brought it there: the strip scrolled to it from either end, ⌃Tab
    /// wrapping round, and Home and back.
    @MainActor
    func testOverflowListsAllTabs() throws {
        let files = try (0..<14).map { try document("many\($0)") }
        let app = launch(files)
        waitForTabs(app, files.count)
        let all = app.descendants(matching: .any)["tab-all"].firstMatch
        XCTAssertTrue(all.waitForExistence(timeout: 5), "no All tabs with more tabs than fit")
        activeWhole(app)
        for file in [files[0], files[files.count - 1]] {
            all.tap()
            let row = app.buttons.matching(NSPredicate(format: "label BEGINSWITH %@", name(file))).firstMatch
            XCTAssertTrue(row.waitForExistence(timeout: 5), "All tabs doesn't list every tab")
            row.tap()
            XCTAssertTrue(selected(tab(app, file)), "picking a tab in All tabs didn't show it")
            activeWhole(app)
        }
        app.typeKey("\t", modifierFlags: .control)
        XCTAssertTrue(selected(tab(app, files[0])), "⌃Tab on the last tab didn't wrap round to the first")
        activeWhole(app)
        app.coordinate(withNormalizedOffset: CGVector(dx: 0.005, dy: 0.5)).press(forDuration: 0.05, thenDragTo: app.coordinate(withNormalizedOffset: CGVector(dx: 0.9, dy: 0.5)))
        XCTAssertTrue(app.descendants(matching: .any)["tab-strip"].waitForNonExistence(timeout: 5), "Back didn't go Home")
        app.buttons.matching(NSPredicate(format: "label CONTAINS %@", name(files[9]))).firstMatch.tap()
        waitForTabs(app, files.count)
        XCTAssertTrue(selected(tab(app, files[9])), "the document opened from Home isn't its tab")
        activeWhole(app)
    }

    /// Killed in the background, the app comes back with the window's tabs: the active one at its
    /// page and zoom, an edited one marked before it's even loaded, its edit back once it is.
    @MainActor
    func testTabsComeBackAfterKill() throws {
        let files = [try document("kill0", pages: 12), try document("kill1"), try document("kill2")]
        let app = launch(files)
        let any = app.descendants(matching: .any)
        waitForTabs(app, 3)
        edit(app)
        tab(app, files[0]).tap()
        XCTAssertTrue(any["page-0"].waitForExistence(timeout: 10))
        for _ in 0..<6 { app.swipeUp() }
        let shown = any.matching(NSPredicate(format: "identifier BEGINSWITH 'page-'")).allElementsBoundByIndex.first { $0.isHittable }
        let page = try XCTUnwrap(shown, "no page in view")
        let fit = page.frame.width
        page.pinch(withScale: 3, velocity: 1)
        let zoomed = page.frame.width
        XCTAssertGreaterThan(zoomed, fit * 1.05, "the pinch didn't zoom")
        // Killed in the background, as the system's memory pressure would: once it's there (its
        // window's state, its tabs, with the system), before it's suspended (ending a suspended app
        // is a force quit, which drops its windows' state).
        XCUIDevice.shared.press(.home)
        XCTAssertTrue(app.wait(for: .runningBackground, timeout: 10), "the app didn't go to the background")
        app.terminate()
        app.launchArguments = []
        app.launch()
        waitForTabs(app, 3)
        XCTAssertTrue(selected(tab(app, files[0])), "the active tab isn't the one shown")
        activeWhole(app)
        XCTAssertTrue(tab(app, files[2]).identifier.contains("edited"), "the edited tab lost its dot")
        XCTAssertFalse(any["page-0"].waitForExistence(timeout: 3), "the tab opened at its first page")
        let back = any.matching(NSPredicate(format: "identifier BEGINSWITH 'page-'")).firstMatch
        XCTAssertTrue(back.waitForExistence(timeout: 10))
        XCTAssertGreaterThan(back.frame.width, (fit + zoomed) / 2, "the tab lost its zoom")
        tab(app, files[2]).tap()
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 10), "the edit isn't back")
    }

    /// A background tab whose file another app changed under its unsaved edits (the app killed
    /// meanwhile): it asks what's done with them only once it's shown (the phone's question).
    @MainActor
    func testChangedBackgroundTabAsks() throws {
        let files = [try document("still"), try document("changed")]
        let app = launch(files)
        waitForTabs(app, 2)
        edit(app)
        app.terminate()
        let changed = UIGraphicsPDFRenderer(bounds: CGRect(x: 0, y: 0, width: 612, height: 792)).pdfData { c in
            c.beginPage()
            ("Changed by another app." as NSString).draw(at: CGPoint(x: 72, y: 72), withAttributes: [.font: UIFont.systemFont(ofSize: 24)])
        }
        try changed.write(to: files[1])
        // Both opened again, the changed one first: it loads in the background, the other shown.
        // (Not the window's own restore, which testTabsComeBackAfterKill covers: which window a bare
        // relaunch brings back depends on the ones earlier tests left.)
        app.launchArguments = ["-ReaderOpen", files[1].path, "-ReaderOpen", files[0].path]
        app.launch()
        waitForTabs(app, 2)
        XCTAssertTrue(selected(tab(app, files[0])), "the document opened last isn't the one shown")
        XCTAssertFalse(app.alerts.firstMatch.waitForExistence(timeout: 3), "asked before the tab showed")
        tab(app, files[1]).tap()
        // Its four answers (Save a copy, Replace, Discard, Cancel): the system reads it as a sheet.
        let alert = app.alerts.firstMatch
        XCTAssertTrue(alert.waitForExistence(timeout: 10), "no question for the changed file")
        XCTAssertEqual(alert.buttons.count, 4)
        alert.buttons.element(boundBy: 3).tap()
        XCTAssertEqual(try Data(contentsOf: files[1]), changed, "Cancel wrote the file")
        XCTAssertTrue(tab(app, files[1]).identifier.contains("edited"), "the edits went")
    }

    /// A tab's sound plays on behind another tab, whose speaker mutes it from there.
    @MainActor
    func testBackgroundTabMutedFromAnother() throws {
        let files = [try soundDocument("sound"), try document("quiet")]
        let app = launch(files)
        let any = app.descendants(matching: .any)
        waitForTabs(app, 2)
        tab(app, files[0]).tap()
        let badge = any["page-0"].descendants(matching: .any)["media-badge-0"].firstMatch
        XCTAssertTrue(badge.waitForExistence(timeout: 10))
        badge.coordinate(withNormalizedOffset: CGVector(dx: 0.5, dy: 0.5)).tap()
        XCTAssertTrue(state(tab(app, files[0]), "playing"), "the tab doesn't say it plays")
        tab(app, files[1]).tap()
        XCTAssertTrue(selected(tab(app, files[1])))
        XCTAssertTrue(tab(app, files[0]).identifier.contains("playing"), "its sound stopped when another tab showed")
        let speaker = tab(app, files[0])
        speaker.coordinate(withNormalizedOffset: CGVector(dx: 22 / max(speaker.frame.width, 44), dy: 0.5)).tap()
        XCTAssertTrue(state(tab(app, files[0]), "muted"), "the background tab isn't muted")
        XCTAssertTrue(selected(tab(app, files[1])), "muting it switched tabs")
    }

    // MARK: Helpers

    @MainActor
    private func launch(_ files: [URL]) -> XCUIApplication {
        let app = XCUIApplication()
        app.launchArguments = files.flatMap { ["-ReaderOpen", $0.path] }
        app.launch()
        return app
    }

    private func name(_ file: URL) -> String { file.deletingPathExtension().lastPathComponent }

    @MainActor
    private func tabs(_ app: XCUIApplication) -> XCUIElementQuery {
        app.descendants(matching: .any).matching(NSPredicate(format: "identifier == 'tab' OR identifier BEGINSWITH 'tab:'"))
    }

    @MainActor
    private func tab(_ app: XCUIApplication, _ file: URL) -> XCUIElement {
        tabs(app).matching(NSPredicate(format: "label BEGINSWITH %@", name(file))).firstMatch
    }

    @MainActor
    private func waitForTabs(_ app: XCUIApplication, _ n: Int) {
        let e = XCTNSPredicateExpectation(predicate: NSPredicate(format: "count == %d", n), object: tabs(app))
        XCTAssertEqual(XCTWaiter().wait(for: [e], timeout: 30), .completed, "not \(n) tabs: \(tabs(app).count)")
    }

    @MainActor
    private func selected(_ e: XCUIElement) -> Bool {
        let x = XCTNSPredicateExpectation(predicate: NSPredicate(format: "selected == true"), object: e)
        return XCTWaiter().wait(for: [x], timeout: 10) == .completed
    }

    @MainActor
    private func state(_ e: XCUIElement, _ s: String) -> Bool {
        let x = XCTNSPredicateExpectation(predicate: NSPredicate(format: "identifier CONTAINS %@", s), object: e)
        return XCTWaiter().wait(for: [x], timeout: 10) == .completed
    }

    /// The active tab can be tapped and is whole in the strip: not under its edge, All tabs or +.
    @MainActor
    private func activeWhole(_ app: XCUIApplication, file: StaticString = #filePath, line: UInt = #line) {
        let any = app.descendants(matching: .any)
        let active = tabs(app).matching(NSPredicate(format: "selected == true")).firstMatch
        XCTAssertTrue(active.waitForExistence(timeout: 5), "no active tab", file: file, line: line)
        XCTAssertTrue(active.isHittable, "the active tab can't be tapped", file: file, line: line)
        let strip = any["tab-strip"].firstMatch.frame, tab = active.frame
        let end = [any["tab-all"].firstMatch, any["tab-new"].firstMatch].filter(\.exists).map(\.frame.minX).min() ?? strip.maxX
        XCTAssertTrue(tab.minX >= strip.minX - 0.5 && tab.maxX <= end + 0.5, "the active tab is cut: \(tab) in \(strip), before \(end)", file: file, line: line)
    }

    /// The × at the active tab's trailing end (one element with its tab for VoiceOver).
    @MainActor
    private func tapClose(_ tab: XCUIElement) {
        tab.coordinate(withNormalizedOffset: CGVector(dx: 1 - 22 / max(tab.frame.width, 44), dy: 0.5)).tap()
    }

    /// The tab's menu (touch and hold), and its item `id`.
    @MainActor
    private func menu(_ app: XCUIApplication, _ file: URL, _ id: String) {
        tab(app, file).press(forDuration: 1)
        let item = app.descendants(matching: .any)[id].firstMatch
        XCTAssertTrue(item.waitForExistence(timeout: 5), id)
        item.tap()
    }

    /// The close question, answered.
    @MainActor
    private func answer(_ app: XCUIApplication, _ id: String) {
        let button = app.alerts.buttons[id].firstMatch
        XCTAssertTrue(button.waitForExistence(timeout: 5), id)
        button.tap()
    }

    /// A pen stroke on the shown tab's first page: its document edited.
    @MainActor
    private func edit(_ app: XCUIApplication) {
        let any = app.descendants(matching: .any)
        let page = any["page-0"].firstMatch
        XCTAssertTrue(page.waitForExistence(timeout: 10))
        any["tool-draw"].firstMatch.tap()
        page.coordinate(withNormalizedOffset: CGVector(dx: 0.3, dy: 0.25)).press(forDuration: 0.05, thenDragTo: page.coordinate(withNormalizedOffset: CGVector(dx: 0.6, dy: 0.4)))
        any["draw-done"].firstMatch.tap()
        XCTAssertTrue(any["title-edited"].waitForExistence(timeout: 5), "the stroke isn't an edit")
    }

    /// A PDF of the test's own, named for it (a tab's title), in a folder of its own.
    private func document(_ label: String, pages: Int = 1) throws -> URL {
        let url = try folder().appending(path: "\(label)-\(UUID().uuidString.prefix(6)).pdf")
        let data = UIGraphicsPDFRenderer(bounds: CGRect(x: 0, y: 0, width: 612, height: 792)).pdfData { c in
            for p in 0..<pages {
                c.beginPage()
                ("\(label), page \(p + 1)" as NSString).draw(at: CGPoint(x: 72, y: 72), withAttributes: [.font: UIFont.systemFont(ofSize: 24)])
            }
        }
        try data.write(to: url)
        return url
    }

    /// A one-page PDF whose page has a sound (30 s of a quiet tone, 8 kHz), long enough to play on
    /// while the test runs.
    private func soundDocument(_ label: String) throws -> URL {
        let url = try folder().appending(path: "\(label)-\(UUID().uuidString.prefix(6)).pdf")
        let pcm = Data((0..<240_000).map { UInt8(bitPattern: Int8(24 * sin(Double($0) * 2 * .pi * 440 / 8000))) })
        let objects: [Data] = [
            Data("<< /Type /Catalog /Pages 2 0 R >>".utf8),
            Data("<< /Type /Pages /Kids [3 0 R] /Count 1 >>".utf8),
            Data("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [4 0 R] >>".utf8),
            Data("<< /Type /Annot /Subtype /Sound /Rect [72 600 232 700] /T (Tone) /Sound 5 0 R >>".utf8),
            Data("<< /Type /Sound /R 8000 /C 1 /B 8 /E /Signed /Length \(pcm.count) >>\nstream\n".utf8) + pcm + Data("\nendstream".utf8),
        ]
        var pdf = Data("%PDF-1.7\n".utf8), offsets: [Int] = []
        for (i, o) in objects.enumerated() {
            offsets.append(pdf.count)
            pdf += Data("\(i + 1) 0 obj\n".utf8) + o + Data("\nendobj\n".utf8)
        }
        let xref = pdf.count
        pdf += Data("xref\n0 \(objects.count + 1)\n0000000000 65535 f \n".utf8)
        for o in offsets { pdf += Data(String(format: "%010d 00000 n \n", o).utf8) }
        pdf += Data("trailer\n<< /Size \(objects.count + 1) /Root 1 0 R >>\nstartxref\n\(xref)\n%%EOF\n".utf8)
        try pdf.write(to: url)
        return url
    }

    private func folder() throws -> URL {
        let dir = FileManager.default.temporaryDirectory.appending(path: "tabs", directoryHint: .isDirectory)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir
    }
}
