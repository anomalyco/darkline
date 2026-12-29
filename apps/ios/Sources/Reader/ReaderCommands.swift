import SwiftUI

extension FocusedValues {
    /// The document in the focused window, for the menu bar's commands.
    @Entry var reader: ReaderSession?
}

/// The iPad's menu bar (and the list ⌘ shows): saving, undoing, turning and deleting pages (the
/// selected ones, else the page in view; the desktop's keys), finding and zooming in the focused
/// window's document, wherever the focus is in it. Arrows turn pages from the pages themselves
/// (`ReaderController.keyCommands`).
struct ReaderCommands: Commands {
    @FocusedValue(\.reader) private var session
    @FocusedValue(\.tabs) private var tabs
    @Environment(\.colorScheme) private var scheme

    private var appDark: Bool { PageThemePrefs.appDark(systemDark: scheme == .dark) }

    var body: some Commands {
        // Save, the only thing that writes the file (leaving keeps the edits in the journal).
        CommandGroup(replacing: .saveItem) {
            Button(Strings.save) { session?.saveNow() }
                .keyboardShortcut("s")
                .disabled(!(session?.editState.unsaved ?? false))
        }
        CommandGroup(replacing: .undoRedo) {
            Button(Strings.undo) { session?.undo() }
                .keyboardShortcut("z")
                .disabled(!(session?.editState.canUndo ?? false))
            Button(Strings.redo) { session?.redo() }
                .keyboardShortcut("z", modifiers: [.command, .shift])
                .disabled(!(session?.editState.canRedo ?? false))
        }
        CommandGroup(after: .undoRedo) {
            Section {
                Button(Strings.rotateLeft) { session.map { $0.rotatePages($0.targetPages, by: -90) } }
                    .keyboardShortcut("l")
                Button(Strings.rotateRight) { session.map { $0.rotatePages($0.targetPages, by: 90) } }
                    .keyboardShortcut("r")
                // The selected pages only (deletePages keeps a page).
                Button(Strings.deletePages) { if let s = session, !s.selectedPages.isEmpty { s.deletePages(s.targetPages) } }
                    .keyboardShortcut(.delete)
            }
            .disabled(session?.isEditable != true)
        }
        CommandGroup(after: .textEditing) {
            Section {
                Button(Strings.find) { session?.searchShown = true }
                    .keyboardShortcut("f")
                Button(Strings.findNext) { session?.step(1) }
                    .keyboardShortcut("g")
                Button(Strings.findPrevious) { session?.step(-1) }
                    .keyboardShortcut("g", modifiers: [.command, .shift])
                // The desktop's key; pressed again with the row open, it closes it.
                Button(Strings.replaceMenu) {
                    guard let s = session, s.isEditable else { return }
                    if s.searchShown, s.replaceShown { s.replaceShown = false } else { s.searchShown = true; s.replaceShown = true }
                }
                .keyboardShortcut("f", modifiers: [.command, .option])
            }
            .disabled(session == nil)
        }
        CommandGroup(before: .toolbar) {
            Section {
                // Reading mode, the desktop's key: ⌥⌘R (Esc goes back to the page: ReaderController).
                Toggle(Strings.readingMode, isOn: Binding(get: { session?.readingText ?? false }, set: { session?.setReadingText($0) }))
                    .keyboardShortcut("r", modifiers: [.command, .option])
                if let session, !session.readingText {
                    Toggle(Strings.pageAppearanceDark, isOn: session.darkBinding(appDark: appDark))
                        .keyboardShortcut("d", modifiers: [.command, .shift])
                    Menu(Strings.pageAppearance) {
                        Toggle(Strings.pageAppearanceUseDefault, isOn: session.pagePresetBinding(nil))
                        Divider()
                        ForEach(PagePreset.allCases) { preset in
                            Toggle(preset.name, isOn: session.pagePresetBinding(preset))
                        }
                        Divider()
                        Button(Strings.pageAppearanceChangeColours) { session.settingsShown = true }
                    }
                    Button(Strings.rotateViewRight) { session.rotateView(by: 90) }
                        .keyboardShortcut("r", modifiers: [.control, .command])
                    Button(Strings.rotateViewLeft) { session.rotateView(by: -90) }
                        .keyboardShortcut("l", modifiers: [.control, .command])
                    if session.viewRotation != 0 {
                        Button(Strings.resetViewRotation) { session.resetViewRotation() }
                    }
                }
                // While reading, the text's size (Aa's) a step; on the pages, the zoom.
                Button(Strings.zoomIn) { if let s = session, s.readingText { s.nudgeReadingSize(1) } else { session?.surface?.zoom(.zoomIn) } }
                    .keyboardShortcut("+")
                Button(Strings.zoomOut) { if let s = session, s.readingText { s.nudgeReadingSize(-1) } else { session?.surface?.zoom(.zoomOut) } }
                    .keyboardShortcut("-")
                Button(Strings.fitWidth) { session?.surface?.zoom(.fit) }
                    .keyboardShortcut("0")
            }
            .disabled(session == nil)
        }
        // The iPad's tabs, a group of the View menu (so ⌘'s list shows them), the desktop's keys;
        // ⌃Tab and ⌃⇧Tab are the pages' (ReaderController.keyCommands).
        CommandGroup(before: .toolbar) {
            if let tabs {
                Section {
                    Button(Strings.newTab) { tabs.pickDocument() }
                        .keyboardShortcut("t")
                    Button(Strings.closeTab) { tabs.closeActive() }
                        .keyboardShortcut("w")
                    if tabs.closedCount > 0 {
                        Button(Strings.reopenClosedTab) { tabs.reopen() }
                            .keyboardShortcut("t", modifiers: [.command, .shift])
                    }
                    Button(Strings.showNextTab) { tabs.step(1) }
                        .keyboardShortcut("]", modifiers: [.command, .shift])
                    Button(Strings.showPreviousTab) { tabs.step(-1) }
                        .keyboardShortcut("[", modifiers: [.command, .shift])
                }
                // ⌘1–8 a tab by its place, ⌘9 the last.
                Section {
                    ForEach(0..<min(tabs.count, 8), id: \.self) { i in
                        Button(Strings.showTabN((i + 1).formatted(.number.locale(Strings.locale)))) { tabs.nth(i) }
                            .keyboardShortcut(KeyEquivalent(Character(String(i + 1))))
                    }
                    Button(Strings.showLastTab) { tabs.nth(8) }
                        .keyboardShortcut("9")
                }
                Section {
                    Button(tabs.strip.layout.vertical ? TabText.switchHorizontalTabs : TabText.switchVerticalTabs) {
                        tabs.setLayout(vertical: !tabs.strip.layout.vertical)
                    }
                    Button(tabs.strip.layout.pinned ? TabText.collapseTabRail : TabText.expandTabRail) {
                        tabs.setLayout(pinned: !tabs.strip.layout.pinned)
                    }
                    Button(TabText.newTabGroup) {
                        if let id = tabs.strip.active ?? tabs.strip.tabs.first?.id { tabs.newGroup(id) }
                    }
                }
            }
        }
    }
}

/// A command, as the desktop's table has it (apps/desktop/src/menu.rs): its id, the same on every
/// platform and in every language, its name and symbol, and what it does. Search lists the ones
/// that can run now (none greyed).
struct ReaderCommand: Identifiable {
    let id: String
    let title: String
    let symbol: String
    let run: @MainActor () -> Void
}

extension ReaderSession {
    /// The shortcut: back to the default when its result already is the default.
    fileprivate func toggleDark(appDark: Bool) {
        let theme = PageThemePrefs.resolve(override: pageThemeOverride, appDark: appDark)
        let fallback = PageThemePrefs.defaultTheme(appDark: appDark)
        if theme.isDark {
            pageThemeOverride = fallback.isDark ? .original : nil
        } else {
            pageThemeOverride = fallback.isDark ? nil : .dark
        }
    }

    fileprivate func darkBinding(appDark: Bool) -> Binding<Bool> {
        Binding(
            get: { PageThemePrefs.resolve(override: self.pageThemeOverride, appDark: appDark).isDark },
            set: { _ in self.toggleDark(appDark: appDark) }
        )
    }

    /// A radio choice in the Page appearance submenu: picking always pins the preset; only
    /// Use default (nil) unpins.
    fileprivate func pagePresetBinding(_ preset: PagePreset?) -> Binding<Bool> {
        Binding(
            get: { self.pageThemeOverride == preset },
            set: { on in if on { self.pageThemeOverride = preset } }
        )
    }

    /// The commands that can run now, the desktop's order.
    func commands(appDark: Bool) -> [ReaderCommand] {
        let selected = surface?.hasSelection ?? false
        var all: [ReaderCommand] = []
        func add(_ id: String, _ title: String, _ symbol: String, _ run: @escaping @MainActor () -> Void) {
            all.append(ReaderCommand(id: id, title: title, symbol: symbol, run: run))
        }
        if isEditable {
            if editState.canUndo { add("undo", Strings.undo, "arrow.uturn.backward") { self.undo() } }
            if editState.canRedo { add("redo", Strings.redo, "arrow.uturn.forward") { self.redo() } }
            add("highlight", Strings.highlight, "highlighter") { self.toggleHighlight() }
            if selected {
                add("underline", Strings.underline, "underline") { _ = self.surface?.markSelection(.underline) }
                add("strike-through", Strings.strike, "strikethrough") { _ = self.surface?.markSelection(.strike) }
                add("edit-text", Strings.editText, "character.cursor.ibeam") { _ = self.surface?.editSelectedText() }
            }
            add("note", Strings.addNote, "note.text") { self.place(.note) }
            add("draw", Strings.draw, "pencil.tip.crop.circle") { self.draw(true) }
            add("text-box", Strings.addTextBox, "character.textbox") { self.place(.textBox) }
            add("sign", Strings.sign, "signature") { self.sign() }
            add("image", Strings.addImage, "photo") { self.imagePicking = true }
            add("stamps", Strings.stamps, "seal") { self.openStamps() }
            add("stamp", Strings.watermark, "drop") { self.stamping = StampEntry() }
            add("scan", Strings.scanPages, "doc.viewfinder") { self.onScan?() }
            add("rotate-left", Strings.rotateLeft, "rotate.left") { self.rotatePages(self.targetPages, by: -90) }
            add("rotate-right", Strings.rotateRight, "rotate.right") { self.rotatePages(self.targetPages, by: 90) }
            add("insert-blank-page", Strings.insertBlankPage, "doc.badge.plus") { self.insertBlankPage() }
            add("extract", Strings.extractPages, "doc.badge.arrow.up") { self.extractPages(self.targetPages) }
            if !selectedPages.isEmpty {
                add("duplicate-pages", Strings.duplicatePages, "plus.square.on.square") { self.duplicatePages(self.targetPages) }
                add("delete-pages", Strings.deletePages, "trash") { self.deletePages(self.targetPages) }
            }
        }
        if !readingText {
            add("dark-pages", Strings.pageAppearanceDark, "moon") { self.toggleDark(appDark: appDark) }
            add("rotate-view-right", Strings.rotateViewRight, "rotate.right") { self.rotateView(by: 90) }
            add("rotate-view-left", Strings.rotateViewLeft, "rotate.left") { self.rotateView(by: -90) }
            if viewRotation != 0 { add("reset-view-rotation", Strings.resetViewRotation, "arrow.counterclockwise") { self.resetViewRotation() } }
        }
        add("go-to-page", Strings.goToPage, "arrow.turn.down.right") { self.goToShown = true }
        add("copy-page-text", Strings.copyPageText, "doc.on.doc") { self.copyPageText() }
        if canConvertToPdf { add("convert-to-pdf", Strings.convertToPdf, "doc.badge.arrow.up") { self.convertToPdf() } }
        if isPdf || canConvertToPdf { add("print", Strings.printDialog, "printer") { self.print() } }
        if isEditable { add("reduce", Strings.reduceFileSize, "arrow.down.right.and.arrow.up.left") { self.beginReducing() } }
        return all
    }

    /// The commands whose names have words starting with what's typed (each word typed, in any
    /// order), those starting with it first; a page number typed offers going there.
    func commands(matching query: String, appDark: Bool) -> [ReaderCommand] {
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        guard !q.isEmpty else { return [] }
        var found: [ReaderCommand] = []
        if let n = Int(q), (1...document.pageCount).contains(n) {
            found.append(ReaderCommand(id: "go-to-page", title: Strings.goToPageNumber(n), symbol: "arrow.turn.down.right") { self.go(to: .page(n - 1, nil)) })
        }
        let typed = q.split(separator: " ")
        let matches = commands(appDark: appDark).filter { c in
            let words = c.title.lowercased().split { !$0.isLetter && !$0.isNumber }
            return typed.allSatisfy { t in words.contains { $0.hasPrefix(t) } }
        }
        found += matches.filter { $0.title.lowercased().hasPrefix(q) } + matches.filter { !$0.title.lowercased().hasPrefix(q) }
        return Array(found.prefix(6))
    }
}
