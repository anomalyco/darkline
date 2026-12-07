import XCTest

/// The critical path, once: a document opens, its first page is drawn, and the pages scroll.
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
