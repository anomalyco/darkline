// The mobile apps' words, from crates/i18n/locales (en.ftl's mobile-* and shared messages and
// their translations), made by scripts/mobile-strings.sh with Localizable.xcstrings; don't edit.

import Foundation

enum Strings {
    /// The language the app shows (its per-app setting, else the system's): plurals and numbers
    /// follow it, not the region's locale. Its digits: the numbering system the person chose
    /// (Language & Region ▸ Numbers, the current locale's own numbers keyword), else CLDR's default
    /// for each of the apps' languages, Latin (Arabic's too, since CLDR 46, as the desktop and
    /// Android write them; Apple's data still gives Arabic Arabic-Indic digits).
    static let locale = Locale(identifier: (Bundle.main.preferredLocalizations.first ?? "en") + "@numbers=" + (Locale.Components(locale: .current).numberingSystem?.identifier ?? "latn"))

    /// All apps, a dialog's button that closes it doing nothing.
    static var cancel: String { NSLocalizedString("cancel", comment: "") }
    /// All apps, saves the changes into the file: the desktop's File menu item; the phones' More menu item (iOS: also ⌘S); and the button of the question on closing a document with unsaved changes.
    static var save: String { NSLocalizedString("save", comment: "") }
    /// All apps: back to the default choices.
    static var resetToDefault: String { NSLocalizedString("reset-to-default", comment: "") }
    /// All apps, the trash button for a sticky note.
    static var markupDeleteNote: String { NSLocalizedString("markup-delete-note", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupRemoveHighlight: String { NSLocalizedString("markup-remove-highlight", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupRemoveUnderline: String { NSLocalizedString("markup-remove-underline", comment: "") }
    /// Both apps, a strike-through or a wavy underline (one kind on phones).
    static var markupRemoveTextMark: String { NSLocalizedString("markup-remove-text-mark", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupDeleteDrawing: String { NSLocalizedString("markup-delete-drawing", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupDeleteShape: String { NSLocalizedString("markup-delete-shape", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupDeleteTextBox: String { NSLocalizedString("markup-delete-text-box", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupDeleteAnnotation: String { NSLocalizedString("markup-delete-annotation", comment: "") }
    /// All apps, the selected object’s menu.
    static var editDeleteImage: String { NSLocalizedString("edit-delete-image", comment: "") }
    /// All apps, the selected object’s menu.
    static var markupEditNote: String { NSLocalizedString("markup-edit-note", comment: "") }
    /// All apps, the question when closing a document with unsaved changes (the phones: Back); $name is its title.
    static func saveChanges(_ name: String) -> String {
        String(format: NSLocalizedString("save-changes", comment: ""), locale: locale, name)
    }
    /// All apps, under that question.
    static var saveChangesAbout: String { NSLocalizedString("save-changes-about", comment: "") }
    /// All apps, that question's button (the danger colour): closes without saving.
    static var dontSave: String { NSLocalizedString("dont-save", comment: "") }
    /// All apps, the title of the dialog when the document's file changed (another app, a sync) since the unsaved changes on it; $name is its file name.
    static func fileChanged(_ name: String) -> String {
        String(format: NSLocalizedString("file-changed", comment: ""), locale: locale, name)
    }
    /// All apps, under that title; “save a copy” and “save anyway” are its buttons.
    static var fileChangedAbout: String { NSLocalizedString("file-changed-about", comment: "") }
    /// All apps, a button that saves the document with its changes to a new file, chosen in the system's picker; the file stays as it is (that dialog, the moved-file notice, a failed save).
    static var saveCopy: String { NSLocalizedString("save-copy", comment: "") }
    /// All apps, the changed file's dialog's button: writes the version with the unsaved changes over the changed file.
    static var saveAnyway: String { NSLocalizedString("save-anyway", comment: "") }
    /// All apps, the changed file's dialog's button (the danger colour): drops the unsaved changes and shows the file as it is now.
    static var discardChanges: String { NSLocalizedString("discard-changes", comment: "") }
    /// Both apps, the notice over the pages when the document's file was moved or deleted while it had unsaved changes (they're shown, kept with their journal); its button is Save a copy…; $name is its file name.
    static func fileMissing(_ name: String) -> String {
        String(format: NSLocalizedString("file-missing", comment: ""), locale: locale, name)
    }
    /// Both apps, the warning under the bar while unsaved changes can't be written to the app's journal (the device's storage is full, or its folder can't be written); it goes once a write works.
    static var journalFailed: String { NSLocalizedString("journal-failed", comment: "") }
    /// Both apps, the password prompt's text under its title when the document's file is gone and it's the unsaved changes, sealed with its password, that it opens; $name is its file name.
    static func passwordChangesBody(_ name: String) -> String {
        String(format: NSLocalizedString("password-changes-body", comment: ""), locale: locale, name)
    }
    /// Both apps, Home's button that opens the system's file picker (iOS's + button too).
    static var openAPdf: String { NSLocalizedString("mobile-open-a-pdf", comment: "") }
    /// Both apps, Home with no documents yet: its title.
    static var nothingToRead: String { NSLocalizedString("mobile-nothing-to-read", comment: "") }
    /// Both apps, under that title once the app can scan.
    static var nothingToReadBodyScan: String { NSLocalizedString("mobile-nothing-to-read-body-scan", comment: "") }
    /// Both apps, Home with no documents yet: opens a two-page sample to try highlighting, filling and signing on.
    static var trySample: String { NSLocalizedString("mobile-try-sample", comment: "") }
    /// Android, a quiet line on Home's first screen when another app (or none) opens PDFs; $app is this app's name.
    static func defaultOffer(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-default-offer", comment: ""), locale: locale, app)
    }
    /// Android, the button at the end of that line: leads to the system's setting.
    static var setUp: String { NSLocalizedString("mobile-set-up", comment: "") }
    /// Both apps, the heading over Home's recent documents.
    static var recent: String { NSLocalizedString("mobile-recent", comment: "") }
    /// Both apps, Home: the row for the Scans folder (scans made with no document open), with how many it holds beside it.
    static var scans: String { NSLocalizedString("mobile-scans", comment: "") }
    /// Both apps, the lock on a recent document that needs a password, as a screen reader names it.
    static var passwordProtected: String { NSLocalizedString("mobile-password-protected", comment: "") }
    /// Both apps, Home's button that opens Settings, and the Settings screen's title.
    static var settings: String { NSLocalizedString("mobile-settings", comment: "") }
    /// Both apps, a Settings group: the app as a whole.
    static var general: String { NSLocalizedString("mobile-general", comment: "") }
    /// All apps, a Settings row (on the desktop also the title of the Settings page it's on): light or dark, or as the system is.
    static var appearance: String { NSLocalizedString("mobile-appearance", comment: "") }
    /// All apps, that row's choice: as the system's light or dark setting. On the desktop also in the command palette, after “App appearance:”.
    static var appearanceSystem: String { NSLocalizedString("mobile-appearance-system", comment: "") }
    /// All apps, that row's choice: always light. On the desktop also in the command palette, after “App appearance:”.
    static var appearanceLight: String { NSLocalizedString("mobile-appearance-light", comment: "") }
    /// All apps, that row's choice: always dark. On the desktop also in the command palette, after “App appearance:”.
    static var appearanceDark: String { NSLocalizedString("mobile-appearance-dark", comment: "") }
    /// Both apps, a Settings row under Appearance: the colour of primary buttons and switches.
    static var themeColour: String { NSLocalizedString("mobile-theme-colour", comment: "") }
    /// Both apps, that row's first choice: no theme colour, the main button and switches in the text colour (black in light, white in dark).
    static var themeColourBlackAndWhite: String { NSLocalizedString("mobile-theme-colour-black-and-white", comment: "") }
    /// Both apps, a theme colour's name (the brand's own, the green patina on copper), as a screen reader names its swatch.
    static var themeColourVerdigris: String { NSLocalizedString("mobile-theme-colour-verdigris", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourHarbor: String { NSLocalizedString("mobile-theme-colour-harbor", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourLagoon: String { NSLocalizedString("mobile-theme-colour-lagoon", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourSage: String { NSLocalizedString("mobile-theme-colour-sage", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourLavender: String { NSLocalizedString("mobile-theme-colour-lavender", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourRose: String { NSLocalizedString("mobile-theme-colour-rose", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourClay: String { NSLocalizedString("mobile-theme-colour-clay", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourSlate: String { NSLocalizedString("mobile-theme-colour-slate", comment: "") }
    /// Both apps, a theme colour's name (msg-bot's palette), as a screen reader names its swatch.
    static var themeColourHeather: String { NSLocalizedString("mobile-theme-colour-heather", comment: "") }
    /// Android, a Settings row: which app opens PDF files.
    static var defaultReader: String { NSLocalizedString("mobile-default-reader", comment: "") }
    /// Android, under that row when this app opens PDFs; $app is its name.
    static func defaultReaderIs(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-default-reader-is", comment: ""), locale: locale, app)
    }
    /// Android, under that row when another app opens PDFs.
    static var defaultReaderOther: String { NSLocalizedString("mobile-default-reader-other", comment: "") }
    /// Android, under that row when no app is set: the system asks each time.
    static var defaultReaderAsk: String { NSLocalizedString("mobile-default-reader-ask", comment: "") }
    /// Both apps, a Settings group: how documents show.
    static var reading: String { NSLocalizedString("mobile-reading", comment: "") }
    /// Both apps, under that switch.
    static var dimPagesAbout: String { NSLocalizedString("mobile-dim-pages-about", comment: "") }
    /// Both apps, a Settings row: how documents are zoomed when they open (its choices are Width and Page).
    static var fit: String { NSLocalizedString("mobile-fit", comment: "") }
    /// Both apps, that row's choice: the pages fill the screen's width (one short word).
    static var fitWidthChoice: String { NSLocalizedString("mobile-fit-width-choice", comment: "") }
    /// Both apps, that row's choice: each whole page fits the screen (one short word).
    static var fitPageChoice: String { NSLocalizedString("mobile-fit-page-choice", comment: "") }
    /// Both apps, a Settings switch: the screen doesn't dim or lock while a document is open.
    static var keepScreenOn: String { NSLocalizedString("mobile-keep-screen-on", comment: "") }
    /// Both apps, a Settings row: the signatures kept on this device, to manage.
    static var savedSignatures: String { NSLocalizedString("mobile-saved-signatures", comment: "") }
    /// Both apps, under that row.
    static func signaturesKept(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-signatures-kept", comment: ""), locale: locale, count)
    }
    /// Both apps, under that row with none kept.
    static var noSignatures: String { NSLocalizedString("mobile-no-signatures", comment: "") }
    /// Both apps, a Settings group: the app's sounds, and the taps it makes that are felt.
    static var sounds: String { NSLocalizedString("mobile-sounds", comment: "") }
    /// Both apps, a Settings switch: off, the app makes no sound at all.
    static var playSounds: String { NSLocalizedString("mobile-play-sounds", comment: "") }
    /// Both apps, under that switch.
    static var playSoundsAbout: String { NSLocalizedString("mobile-play-sounds-about", comment: "") }
    /// Both apps, a Settings switch: a sound when the scanner's Auto-capture takes a page.
    static var soundPageAdded: String { NSLocalizedString("mobile-sound-page-added", comment: "") }
    /// Both apps, under that switch.
    static var soundPageAddedAbout: String { NSLocalizedString("mobile-sound-page-added-about", comment: "") }
    /// Both apps, a Settings switch: the taps the phone makes, felt.
    static var haptics: String { NSLocalizedString("mobile-haptics", comment: "") }
    /// Both apps, under that switch.
    static var hapticsAbout: String { NSLocalizedString("mobile-haptics-about", comment: "") }
    /// Android, a Settings group: space the app uses.
    static var storage: String { NSLocalizedString("mobile-storage", comment: "") }
    /// Android, a Settings row: drawn pages and recent documents' thumbnails kept to show them faster; its size follows.
    static var pageImages: String { NSLocalizedString("mobile-page-images", comment: "") }
    /// Both apps, a Settings group: help to find a problem.
    static var troubleshooting: String { NSLocalizedString("mobile-troubleshooting", comment: "") }
    /// Both apps, a Settings switch: writes more to the app's log.
    static var debugLogs: String { NSLocalizedString("mobile-debug-logs", comment: "") }
    /// Both apps, under that switch.
    static var debugLogsAbout: String { NSLocalizedString("mobile-debug-logs-about", comment: "") }
    /// Both apps, a Settings row: sends the app's log file with another app.
    static var shareLog: String { NSLocalizedString("mobile-share-log", comment: "") }
    /// Both apps, under that row while nothing is logged.
    static var logEmpty: String { NSLocalizedString("mobile-log-empty", comment: "") }
    /// Both apps, a Settings group, and the about screen's title.
    static var about: String { NSLocalizedString("mobile-about", comment: "") }
    /// Both apps, a Settings row: the app's version (its value follows).
    static var version: String { NSLocalizedString("mobile-version", comment: "") }
    /// Both apps, a Settings row and its screen: the licences of the open-source code the app is built with.
    static var licences: String { NSLocalizedString("mobile-licences", comment: "") }
    /// iOS, the open-source licences screen: the app's own licence; $app is the app's name.
    static func licenceText(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-licence-text", comment: ""), locale: locale, app)
    }
    /// iOS, that screen: over the list of crates.
    static func crates(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-crates", comment: ""), locale: locale, count)
    }
    /// Both apps, a recent document's line under its name: the page it was left on.
    static func recentMeta(_ page: Int, _ count: Int) -> String {
        String(format: NSLocalizedString("mobile-recent-meta", comment: ""), locale: locale, page, count)
    }
    /// Both apps, how many pages: iOS's recent document's line under its name; Android's scanner page stack; the Pages sheet's header in Select mode, how many are picked.
    static func pageCount(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-page-count", comment: ""), locale: locale, count)
    }
    /// Android, when a recent document was opened less than a minute ago.
    static var justNow: String { NSLocalizedString("mobile-just-now", comment: "") }
    /// All apps, a recent document's menu item; on the desktop also the tooltip of the button on it on the start screen.
    static var removeRecent: String { NSLocalizedString("mobile-remove-recent", comment: "") }
    /// Android, the pill after a recent document was removed from the list (beside Undo).
    static var removedRecent: String { NSLocalizedString("mobile-removed-recent", comment: "") }
    /// Both apps, the pill after a scan was deleted in Home's Scans tab (beside Undo; the file goes once it closes).
    static var scanDeleted: String { NSLocalizedString("mobile-scan-deleted", comment: "") }
    /// Both apps, the menu item (a recent's long press, the document's name in its bar) that renames the file.
    static var rename: String { NSLocalizedString("mobile-rename", comment: "") }
    /// Both apps, the title and button of the prompt for a file's new name.
    static var renameTitle: String { NSLocalizedString("mobile-rename-title", comment: "") }
    /// Both apps, the label of a file's name field (Save as PDF after a scan, Rename).
    static var fileName: String { NSLocalizedString("mobile-file-name", comment: "") }
    /// Both apps, under a file's name field when it's empty.
    static var nameEmpty: String { NSLocalizedString("mobile-name-empty", comment: "") }
    /// Both apps, under a file's name field: characters a file name can't have; $chars lists the ones typed.
    static func nameCharacters(_ chars: String) -> String {
        String(format: NSLocalizedString("mobile-name-characters", comment: ""), locale: locale, chars)
    }
    /// Both apps, under a file's name field when another file there has that name; $name is that file's name.
    static func nameTaken(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-name-taken", comment: ""), locale: locale, name)
    }
    /// All apps, the folder already has a file with that name: the phones' title when a new scan is saved under it; the desktop's error when an exported file would replace one. $name is the file name.
    static func nameTakenTitle(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-name-taken-title", comment: ""), locale: locale, name)
    }
    /// Both apps, that question's text (its buttons: Keep both, Replace, Cancel).
    static var nameTakenAbout: String { NSLocalizedString("mobile-name-taken-about", comment: "") }
    /// Both apps, that question's button putting the new file in place of the old one.
    static var replace: String { NSLocalizedString("mobile-replace", comment: "") }
    /// Both apps, that question's button keeping both files (the new one gets a number after its name).
    static var keepBoth: String { NSLocalizedString("mobile-keep-both", comment: "") }
    /// Both apps, the title when a file can't be renamed where it's stored (another app's, or storage that doesn't rename).
    static var cantRename: String { NSLocalizedString("mobile-cant-rename", comment: "") }
    /// Both apps, that alert's text, beside Save a copy.
    static var cantRenameAbout: String { NSLocalizedString("mobile-cant-rename-about", comment: "") }
    /// Both apps, the button a swipe on a recent document uncovers; tapped, it removes it from the list (the file stays).
    static var remove: String { NSLocalizedString("mobile-remove", comment: "") }
    /// Both apps, Home's tab of recent documents.
    static var tabRecents: String { NSLocalizedString("mobile-tab-recents", comment: "") }
    /// Both apps, Home's tab listing every PDF on the device.
    static var tabAllPdfs: String { NSLocalizedString("mobile-tab-all-pdfs", comment: "") }
    /// Both apps, Home's Scans tab when there are no scans yet (with Scan a document).
    static var scansEmpty: String { NSLocalizedString("mobile-scans-empty", comment: "") }
    /// Both apps, the button in Home's search field that empties it (screen reader).
    static var clearSearch: String { NSLocalizedString("mobile-clear-search", comment: "") }
    /// Both apps, said to a screen reader once typing in Home's search stops: how many PDFs match in the tab showing.
    static func searchResults(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-search-results", comment: ""), locale: locale, count)
    }
    /// Android, All PDFs before it may list anything, above its two buttons (List all PDFs, Add folder).
    static var allPdfsAbout: String { NSLocalizedString("mobile-all-pdfs-about", comment: "") }
    /// iOS, All PDFs while no folder is picked, beside Add folder: why it lists only the app's folder.
    static var allPdfsAboutIos: String { NSLocalizedString("mobile-all-pdfs-about-ios", comment: "") }
    /// Android, the button asking for access to every file, to list every PDF.
    static var allPdfsListAll: String { NSLocalizedString("mobile-all-pdfs-list-all", comment: "") }
    /// Both apps, the button picking a folder whose PDFs are listed.
    static var allPdfsAddFolder: String { NSLocalizedString("mobile-all-pdfs-add-folder", comment: "") }
    /// Both apps, All PDFs' menu item listing the picked folders (to remove one).
    static var allPdfsFolders: String { NSLocalizedString("mobile-all-pdfs-folders", comment: "") }
    /// Both apps, the title of that list of picked folders.
    static var allPdfsFoldersTitle: String { NSLocalizedString("mobile-all-pdfs-folders-title", comment: "") }
    /// Both apps, that list's note: removing a folder only stops listing it.
    static var allPdfsFoldersAbout: String { NSLocalizedString("mobile-all-pdfs-folders-about", comment: "") }
    /// Both apps, the placeholder and label of Home's search field, above its tabs (filters every tab by name as you type).
    static var allPdfsSearch: String { NSLocalizedString("mobile-all-pdfs-search", comment: "") }
    /// Both apps, All PDFs' button choosing the order.
    static var allPdfsSort: String { NSLocalizedString("mobile-all-pdfs-sort", comment: "") }
    /// Both apps, an All PDFs sort order: by name.
    static var sortName: String { NSLocalizedString("mobile-sort-name", comment: "") }
    /// Both apps, an All PDFs sort order: by when each was last changed.
    static var sortDate: String { NSLocalizedString("mobile-sort-date", comment: "") }
    /// Both apps, an All PDFs sort order: by size.
    static var sortSize: String { NSLocalizedString("mobile-sort-size", comment: "") }
    /// Both apps, an All PDFs sort order: by folder.
    static var sortFolder: String { NSLocalizedString("mobile-sort-folder", comment: "") }
    /// Both apps, an All PDFs sort order: smallest, earliest or A first.
    static var sortAscending: String { NSLocalizedString("mobile-sort-ascending", comment: "") }
    /// Both apps, an All PDFs sort order: largest, latest or Z first.
    static var sortDescending: String { NSLocalizedString("mobile-sort-descending", comment: "") }
    /// Both apps, All PDFs when there are none.
    static var allPdfsNone: String { NSLocalizedString("mobile-all-pdfs-none", comment: "") }
    /// Both apps, a Home tab when nothing in it matches the search; $query is what was typed.
    static func allPdfsNoMatch(_ query: String) -> String {
        String(format: NSLocalizedString("mobile-all-pdfs-no-match", comment: ""), locale: locale, query)
    }
    /// Both apps, the button that opens a menu of more actions (screen reader).
    static var more: String { NSLocalizedString("mobile-more", comment: "") }
    /// Both apps, the button that goes back (screen reader; iOS: the reader's, while the document has unsaved changes).
    static var back: String { NSLocalizedString("mobile-back", comment: "") }
    /// Android, the reader's search button.
    static var search: String { NSLocalizedString("mobile-search", comment: "") }
    /// Android, the search field's hint.
    static var searchHint: String { NSLocalizedString("mobile-search-hint", comment: "") }
    /// Android, the button that closes the search bar (screen reader).
    static var closeSearch: String { NSLocalizedString("mobile-close-search", comment: "") }
    /// Both apps, the button that goes to the previous search hit (screen reader).
    static var previousMatch: String { NSLocalizedString("mobile-previous-match", comment: "") }
    /// Both apps, the button that goes to the next search hit (screen reader).
    static var nextMatch: String { NSLocalizedString("mobile-next-match", comment: "") }
    /// All apps, which search hit is shown, of how many ("3 of 12"); on the desktop a screen reader says it.
    static func matchCount(_ current: Int, _ count: Int) -> String {
        String(format: NSLocalizedString("mobile-match-count", comment: ""), locale: locale, current, count)
    }
    /// Both apps, when a search found nothing.
    static var noMatches: String { NSLocalizedString("mobile-no-matches", comment: "") }
    /// Both apps, the search bar's chevron before the field: shows or hides the replace row (its label).
    static var replaceToggle: String { NSLocalizedString("mobile-replace-toggle", comment: "") }
    /// Both apps, the replace row's field: the text each match becomes (its placeholder and label).
    static var replaceWith: String { NSLocalizedString("mobile-replace-with", comment: "") }
    /// Both apps, the replace row's button: replaces the match stepped to.
    static var replaceMatch: String { NSLocalizedString("mobile-replace-match", comment: "") }
    /// Both apps, the replace row's button: replaces every match.
    static var replaceAll: String { NSLocalizedString("mobile-replace-all", comment: "") }
    /// Both apps, after a replace: how many matches were replaced ("Replaced 3").
    static func replaced(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replaced", comment: ""), locale: locale, count)
    }
    /// Both apps, after a replace, after "Replaced 3 ·": how many matches couldn't be replaced.
    static func notReplaced(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-not-replaced", comment: ""), locale: locale, count)
    }
    /// Both apps, the replace notice's button: lists why matches weren't replaced, by reason, with their pages.
    static var showDetails: String { NSLocalizedString("mobile-show-details", comment: "") }
    /// Both apps, why matches weren't replaced: replacing them would have moved the rest of their line.
    static func replaceSkippedLayout(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replace-skipped-layout", comment: ""), locale: locale, count)
    }
    /// Both apps, why matches weren't replaced: they start on one line and end on the next.
    static func replaceSkippedLines(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replace-skipped-lines", comment: ""), locale: locale, count)
    }
    /// Both apps, why matches weren't replaced: they're partly in one text style, partly in another.
    static func replaceSkippedStyles(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replace-skipped-styles", comment: ""), locale: locale, count)
    }
    /// Both apps, why matches weren't replaced: they're in text the editor can't change yet.
    static func replaceSkippedText(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replace-skipped-text", comment: ""), locale: locale, count)
    }
    /// Both apps, why matches weren't replaced: another reason.
    static func replaceSkippedOther(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-replace-skipped-other", comment: ""), locale: locale, count)
    }
    /// Both apps, after a reason and " · ": the pages those matches are on ("pages 4, 5").
    static func replacePages(_ count: Int, _ pages: String) -> String {
        String(format: NSLocalizedString("mobile-replace-pages", comment: ""), locale: locale, count, pages)
    }
    /// iOS (iPad), the menu bar's Edit menu: shows the search field with its replace row.
    static var replaceMenu: String { NSLocalizedString("mobile-replace-menu", comment: "") }
    /// Android, while a search runs.
    static var searching: String { NSLocalizedString("mobile-searching", comment: "") }
    /// iOS, while a search runs.
    static var finding: String { NSLocalizedString("mobile-finding", comment: "") }
    /// Both apps, the sheet with the document's outline and page thumbnails, and its button; also reading mode's Contents (the outline, or the headings found).
    static var contents: String { NSLocalizedString("mobile-contents", comment: "") }
    /// Both apps, the page thumbnails (a tab of that sheet on Android, a sheet of its own on iOS).
    static var pages: String { NSLocalizedString("mobile-pages", comment: "") }
    /// Both apps, the tab of the contents sheet with the document's outline.
    static var outline: String { NSLocalizedString("mobile-outline", comment: "") }
    /// Both apps, the page indicator over the pages ("12 / 340").
    static func pageOf(_ page: Int, _ count: Int) -> String {
        String(format: NSLocalizedString("mobile-page-of", comment: ""), locale: locale, page, count)
    }
    /// All apps, a page's name for a screen reader; iOS's page indicator ("Page 12 of 340"); on the desktop also in the title over two compared versions of a signed document. $page is its number, or on the desktop the page's own label (“iv”).
    static func pageOfCount(_ page: Int, _ count: Int) -> String {
        String(format: NSLocalizedString("mobile-page-of-count", comment: ""), locale: locale, page, count)
    }
    /// Both apps, a page thumbnail's name for a screen reader.
    static func page(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-page", comment: ""), locale: locale, page)
    }
    /// Both apps, the menu item and dialog title that jump to a page by its number.
    static var goToPage: String { NSLocalizedString("mobile-go-to-page", comment: "") }
    /// Both apps, that dialog's button.
    static var go: String { NSLocalizedString("mobile-go", comment: "") }
    /// Both apps, a sheet's button that closes it; on Android also a note's or text box's dialog's button that keeps its words, and the selected annotation's bar's close button.
    static var done: String { NSLocalizedString("mobile-done", comment: "") }
    /// Both apps, the button that dismisses an alert.
    static var ok: String { NSLocalizedString("mobile-ok", comment: "") }
    /// Both apps, the Go to page field's hint.
    static func pageNumber(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-page-number", comment: ""), locale: locale, count)
    }
    /// Both apps, the button that shares the document with another app.
    static var share: String { NSLocalizedString("mobile-share", comment: "") }
    /// iOS, the menu over selected text: copies it.
    static var copy: String { NSLocalizedString("mobile-copy", comment: "") }
    /// iOS, the home screen while a document opens; $name is its file name.
    static func opening(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-opening", comment: ""), locale: locale, name)
    }
    /// Both apps, the title of the view shown in a document's place when it can't be opened; $name is its file name.
    static func cantOpen(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-cant-open", comment: ""), locale: locale, name)
    }
    /// Android, under that title; $reason is one sentence saying why (without its full stop).
    static func cantOpenBody(_ reason: String) -> String {
        String(format: NSLocalizedString("mobile-cant-open-body", comment: ""), locale: locale, reason)
    }
    /// Both apps, that view's button (opens the file picker).
    static var openAnother: String { NSLocalizedString("mobile-open-another", comment: "") }
    /// Android, why a document can't be opened: the file it came from isn't there any more.
    static var gone: String { NSLocalizedString("mobile-gone", comment: "") }
    /// Android, the name shown for a document whose file name isn't known.
    static var document: String { NSLocalizedString("mobile-document", comment: "") }
    /// iOS and the desktop's browser version (its touch layout), why a document can't be opened: it's protected by a password.
    static var errorEncrypted: String { NSLocalizedString("mobile-error-encrypted", comment: "") }
    /// Both apps, why a document can't be opened: reading the file failed.
    static var errorIo: String { NSLocalizedString("mobile-error-io", comment: "") }
    /// Both apps, why a document can't be opened: it isn't a PDF, or it's damaged beyond reading.
    static var errorInvalid: String { NSLocalizedString("mobile-error-invalid", comment: "") }
    /// Both apps, why a document can't be opened, for anything else; $error is a technical reason in English from the PDF engine; keep it as it is.
    static func errorOther(_ error: String) -> String {
        String(format: NSLocalizedString("mobile-error-other", comment: ""), locale: locale, error)
    }
    /// Both apps, the title of the prompt for a protected document's password; $name is its file name.
    static func passwordTitle(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-password-title", comment: ""), locale: locale, name)
    }
    /// Both apps, under that title.
    static var passwordBody: String { NSLocalizedString("mobile-password-body", comment: "") }
    /// Both apps, the prompt's password field.
    static var password: String { NSLocalizedString("mobile-password", comment: "") }
    /// Both apps, under the field when Open is pressed with nothing typed.
    static var passwordEmpty: String { NSLocalizedString("mobile-password-empty", comment: "") }
    /// Both apps, under the field when the password typed didn't open the document.
    static var passwordWrong: String { NSLocalizedString("mobile-password-wrong", comment: "") }
    /// Both apps, the prompt's button that opens the document with the password typed.
    static var open: String { NSLocalizedString("mobile-open", comment: "") }
    /// Both apps, the Settings row that opens the system's setting for the app's own language (Android 13 and up).
    static var language: String { NSLocalizedString("mobile-language", comment: "") }
    /// All apps, a Settings row: how a page looks on screen (Original, Sepia, Sage, Dark or Custom), not the file.
    static var pageAppearance: String { NSLocalizedString("page-appearance", comment: "") }
    /// All apps, under that row: explains it changes only the screen view, and that prints and exports keep the original colours.
    static var pageAppearanceAbout: String { NSLocalizedString("page-appearance-about", comment: "") }
    /// All apps, page appearance choice: follows the app's light or dark setting (light pages in light mode, dark pages in dark mode).
    static var pageAppearanceFollowApp: String { NSLocalizedString("page-appearance-follow-app", comment: "") }
    /// All apps, page appearance choice: the page's own colours.
    static var pageAppearanceOriginal: String { NSLocalizedString("page-appearance-original", comment: "") }
    /// All apps, page appearance choice: warm, paper-coloured background with brown text (one short word).
    static var pageAppearanceSepia: String { NSLocalizedString("page-appearance-sepia", comment: "") }
    /// All apps, page appearance choice: a soft, muted green paper with dark green text (not the herb; one short word).
    static var pageAppearanceSage: String { NSLocalizedString("page-appearance-sage", comment: "") }
    /// All apps, page appearance choice: light text on dark paper, images keep their colours unless the keep-image-colours switch is off (one short word).
    static var pageAppearanceDark: String { NSLocalizedString("page-appearance-dark", comment: "") }
    /// All apps, page appearance choice: the user's chosen paper and text colours (one short word).
    static var pageAppearanceCustom: String { NSLocalizedString("page-appearance-custom", comment: "") }
    /// All apps, page appearance row's choice: clears this tab's override and uses the default page appearance.
    static var pageAppearanceUseDefault: String { NSLocalizedString("page-appearance-use-default", comment: "") }
    /// All apps, the button that opens the custom paper and text colour editor.
    static var pageAppearanceChangeColours: String { NSLocalizedString("page-appearance-change-colours", comment: "") }
    /// All apps, the two-letter preview glyph inside a page appearance swatch (keep Aa, or a 1-2 character sample in the locale's script).
    static var pageThemeSample: String { NSLocalizedString("page-theme-sample", comment: "") }
    /// All apps, a Settings switch: on dark pages, leave images as they are instead of turning them dark.
    static var keepImageColours: String { NSLocalizedString("keep-image-colours", comment: "") }
    /// All apps, under that switch: photos and colour figures stay as they are, while black and white scans still turn dark.
    static var keepImageColoursAbout: String { NSLocalizedString("keep-image-colours-about", comment: "") }
    /// All apps, a Settings group title: the user's own paper and text colours for Custom page appearance.
    static var pageColours: String { NSLocalizedString("page-colours", comment: "") }
    /// All apps, the page background colour field's label (the colour of the page, not a paper size).
    static var pageColoursPaper: String { NSLocalizedString("page-colours-paper", comment: "") }
    /// All apps, the text colour field's label.
    static var pageColoursText: String { NSLocalizedString("page-colours-text", comment: "") }
    /// All apps, the error under a colour field when the hex value is not valid.
    static var pageColoursInvalid: String { NSLocalizedString("page-colours-invalid", comment: "") }
    /// All apps, the warning under the colours when their contrast is low; $ratio is a formatted decimal string like 2.4.
    static func pageColoursLowContrast(_ ratio: String) -> String {
        String(format: NSLocalizedString("page-colours-low-contrast", comment: ""), locale: locale, ratio)
    }
    /// All apps, the button that adjusts the text colour to improve contrast against the paper.
    static var pageColoursImprove: String { NSLocalizedString("page-colours-improve", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a light cream paper).
    static var pageColoursCream: String { NSLocalizedString("page-colours-cream", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a soft green paper).
    static var pageColoursSoftGreen: String { NSLocalizedString("page-colours-soft-green", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a pale blue paper).
    static var pageColoursPaleBlue: String { NSLocalizedString("page-colours-pale-blue", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a warm dark paper).
    static var pageColoursWarmDark: String { NSLocalizedString("page-colours-warm-dark", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a dark blue-grey paper).
    static var pageColoursDarkSlate: String { NSLocalizedString("page-colours-dark-slate", comment: "") }
    /// All apps, a preset paper and text colour pair's name (a black paper with light text).
    static var pageColoursBlack: String { NSLocalizedString("page-colours-black", comment: "") }
    /// Both apps, the reader's More menu, a switch: darkens the pages (and what's around them) without changing their colours.
    static var dimPages: String { NSLocalizedString("mobile-dim-pages", comment: "") }
    /// Both apps, the list of a search's matches, each with the words around it: its title, and on iOS the search bar's button that opens it.
    static var matches: String { NSLocalizedString("mobile-matches", comment: "") }
    /// Android, what the screen reader says for the match count ("3 of 12"), which opens that sheet.
    static var showMatches: String { NSLocalizedString("mobile-show-matches", comment: "") }
    /// Android, the reader's More menu, its first line: where the open file is, a folder's name or the app it came from ("From Download", "From Chrome").
    static func from(_ place: String) -> String {
        String(format: NSLocalizedString("mobile-from", comment: ""), locale: locale, place)
    }
    /// Android, the reader's More menu: shows the open file's folder in the Files app (or the downloads list).
    static var openLocation: String { NSLocalizedString("mobile-open-location", comment: "") }
    /// Android, the reader's More menu: prints the document as it is, through the system's print panel.
    static var print: String { NSLocalizedString("mobile-print", comment: "") }
    /// Android, an action the screen reader offers on the pages: goes to the next page.
    static var nextPage: String { NSLocalizedString("mobile-next-page", comment: "") }
    /// Android, an action the screen reader offers on the pages: goes to the previous page.
    static var previousPage: String { NSLocalizedString("mobile-previous-page", comment: "") }
    /// Both apps, the reader's menu: zooms so each whole page fits the screen.
    static var fitPage: String { NSLocalizedString("mobile-fit-page", comment: "") }
    /// Both apps, the reader's menu: zooms so the pages fill the screen's width.
    static var fitWidth: String { NSLocalizedString("mobile-fit-width", comment: "") }
    /// Android, the button on the screen shown when a document's file is gone (moved, deleted, or no longer readable): opens the file picker to find it again.
    static var chooseAgain: String { NSLocalizedString("mobile-choose-again", comment: "") }
    /// Both apps, a button that tries again what failed (opening a document's file on Android, saving it on iOS).
    static var tryAgain: String { NSLocalizedString("mobile-try-again", comment: "") }
    /// iOS, why a document can't be opened: its file isn't where it was any more.
    static var moved: String { NSLocalizedString("mobile-moved", comment: "") }
    /// iOS (iPad), the menu bar's Edit menu: shows the search field.
    static var find: String { NSLocalizedString("mobile-find", comment: "") }
    /// iOS (iPad), the menu bar's Edit menu: goes to the next match.
    static var findNext: String { NSLocalizedString("mobile-find-next", comment: "") }
    /// iOS (iPad), the menu bar's Edit menu: goes to the previous match.
    static var findPrevious: String { NSLocalizedString("mobile-find-previous", comment: "") }
    /// iOS (iPad), the menu bar's View menu.
    static var zoomIn: String { NSLocalizedString("mobile-zoom-in", comment: "") }
    /// iOS (iPad), the menu bar's View menu.
    static var zoomOut: String { NSLocalizedString("mobile-zoom-out", comment: "") }
    /// iOS (iPad), the button that shows the sidebar of thumbnails and outline.
    static var showSidebar: String { NSLocalizedString("mobile-show-sidebar", comment: "") }
    /// iOS (iPad), the same button while the sidebar shows: hides it.
    static var hideSidebar: String { NSLocalizedString("mobile-hide-sidebar", comment: "") }
    /// iOS (iPad) and the desktop, the sidebar's edge, dragged to make it wider or narrower (a screen reader's name for it).
    static var resizeSidebar: String { NSLocalizedString("mobile-resize-sidebar", comment: "") }
    /// iOS (iPad), a recent document's menu item: opens it in a window of its own.
    static var openInNewWindow: String { NSLocalizedString("mobile-open-in-new-window", comment: "") }
    /// iOS (iPad), a tab's menu: moves the tab, as it is, into a window of its own.
    static var moveToNewWindow: String { NSLocalizedString("mobile-move-to-new-window", comment: "") }
    /// iOS (iPad), a screen reader's action on a tab: moves it one place towards the start of the strip.
    static var moveTabLeft: String { NSLocalizedString("mobile-move-tab-left", comment: "") }
    /// iOS (iPad), a screen reader's action on a tab: moves it one place towards the end of the strip.
    static var moveTabRight: String { NSLocalizedString("mobile-move-tab-right", comment: "") }
    /// iOS, the menu over selected text: shows the dictionary's entry for it (Apple's “Look Up”).
    static var lookUp: String { NSLocalizedString("mobile-look-up", comment: "") }
    /// Both apps, the menu over selected text: selects the whole document's text; the Pages sheet's header in Select mode: picks every page.
    static var selectAll: String { NSLocalizedString("mobile-select-all", comment: "") }
    /// iOS, a link on a page, as a screen reader names it when no text is under it.
    static func linkToPage(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-link-to-page", comment: ""), locale: locale, page)
    }
    /// iOS, a link to a website, as a screen reader names it when no text is under it; $site is the site's name.
    static func linkToSite(_ site: String) -> String {
        String(format: NSLocalizedString("mobile-link-to-site", comment: ""), locale: locale, site)
    }
    /// iOS, the reader's More menu: prints the document as it is.
    static var printDialog: String { NSLocalizedString("mobile-print-dialog", comment: "") }
    /// iOS, the reader's More menu: copies all the text of the page in view.
    static var copyPageText: String { NSLocalizedString("mobile-copy-page-text", comment: "") }
    /// Both apps, the button under 'No tables found', and the app's own action in the system share sheet: export the document to Word.
    static var exportToWord: String { NSLocalizedString("mobile-export-to-word", comment: "") }
    /// Both apps, the app's own action in the system share sheet: pick pages of the document to share as a new PDF.
    static var sharePages: String { NSLocalizedString("mobile-share-pages", comment: "") }
    /// Both apps, the app's own action in the system share sheet: the document's tables as an Excel workbook.
    static var exportToExcel: String { NSLocalizedString("mobile-export-to-excel", comment: "") }
    /// iOS, the reader's More menu: opens the Files app where the document is (Apple's Files app).
    static var showInFiles: String { NSLocalizedString("mobile-show-in-files", comment: "") }
    /// iOS, the reader's More menu, a line saying where the document is; $folder is its folder's name.
    static func inFolder(_ folder: String) -> String {
        String(format: NSLocalizedString("mobile-in-folder", comment: ""), locale: locale, folder)
    }
    /// iOS and the desktop, what a screen reader says when a search ends: how many matches it found.
    static func matchTotal(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-match-total", comment: ""), locale: locale, count)
    }
    /// iOS, the button of the view in a document's place when it can't be found or read any more: opens the file picker to choose it again.
    static var openFromFiles: String { NSLocalizedString("mobile-open-from-files", comment: "") }
    /// iOS, why a document can't be opened: the app or place it came from no longer lets this app read it.
    static var noAccess: String { NSLocalizedString("mobile-no-access", comment: "") }
    /// iOS, why a document can't be opened: it's damaged or isn't a PDF.
    static var damaged: String { NSLocalizedString("mobile-damaged", comment: "") }
    /// Both apps, why a document can't be opened: it's a PDF cut short before any of its pages.
    static var truncated: String { NSLocalizedString("mobile-truncated", comment: "") }
    /// Both apps, the menu over selected text, and a markup tool: highlights it, as with a highlighter pen.
    static var highlight: String { NSLocalizedString("mobile-highlight", comment: "") }
    /// Both apps, the menu over selected text: underlines it.
    static var underline: String { NSLocalizedString("mobile-underline", comment: "") }
    /// Android, the text selection's menu: strikes the selected text through.
    static var strikeThrough: String { NSLocalizedString("mobile-strike-through", comment: "") }
    /// Both apps, markup tool: freehand drawing with a pen or a finger.
    static var ink: String { NSLocalizedString("mobile-ink", comment: "") }
    /// Both apps, markup tool: a sticky note on the page; also the note's text field's placeholder.
    static var note: String { NSLocalizedString("mobile-note", comment: "") }
    /// Both apps, markup tool: draws a rectangle.
    static var rectangle: String { NSLocalizedString("mobile-rectangle", comment: "") }
    /// Both apps, markup tool: draws an arrow.
    static var arrow: String { NSLocalizedString("mobile-arrow", comment: "") }
    /// Both apps, markup tool: a box of text typed onto the page.
    static var textBox: String { NSLocalizedString("mobile-text-box", comment: "") }
    /// Both apps, under a text box's field when its text has letters no font on the device has.
    static var textUnsupported: String { NSLocalizedString("mobile-text-unsupported", comment: "") }
    /// Both apps, the markup tools' colour button, and its list's name.
    static var colour: String { NSLocalizedString("mobile-colour", comment: "") }
    /// Both apps, an annotation colour.
    static var colourYellow: String { NSLocalizedString("mobile-colour-yellow", comment: "") }
    /// Both apps, an annotation colour.
    static var colourGreen: String { NSLocalizedString("mobile-colour-green", comment: "") }
    /// Both apps, an annotation colour.
    static var colourBlue: String { NSLocalizedString("mobile-colour-blue", comment: "") }
    /// Both apps, an annotation colour.
    static var colourPurple: String { NSLocalizedString("mobile-colour-purple", comment: "") }
    /// Both apps, an annotation colour.
    static var colourRed: String { NSLocalizedString("mobile-colour-red", comment: "") }
    /// Both apps, an annotation colour.
    static var colourBlack: String { NSLocalizedString("mobile-colour-black", comment: "") }
    /// Both apps, the markup tools' button: undoes the last change.
    static var undo: String { NSLocalizedString("mobile-undo", comment: "") }
    /// Both apps, the markup tools' button: redoes what was undone.
    static var redo: String { NSLocalizedString("mobile-redo", comment: "") }
    /// Both apps, a selected note's or text box's menu: changes its text.
    static var editText: String { NSLocalizedString("mobile-edit-text", comment: "") }
    /// Both apps, a selected annotation's menu: deletes it.
    static var delete: String { NSLocalizedString("mobile-delete", comment: "") }
    /// Both apps, the reader's search field's hint: it finds the document's text and the app's commands.
    static var searchTextAndCommands: String { NSLocalizedString("mobile-search-text-and-commands", comment: "") }
    /// Both apps, the heading over the commands that match what's typed in the reader's search.
    static var commands: String { NSLocalizedString("mobile-commands", comment: "") }
    /// Both apps, a command in the reader's search: adds a note to the page (the desktop's Add note).
    static var addNote: String { NSLocalizedString("mobile-add-note", comment: "") }
    /// Both apps, a command in the reader's search: adds a box of typed text to the page (the desktop's Add text box).
    static var addTextBox: String { NSLocalizedString("mobile-add-text-box", comment: "") }
    /// Both apps, a command in the reader's search: puts a picture from the photos on the page (the desktop's Add image…).
    static var addImage: String { NSLocalizedString("mobile-add-image", comment: "") }
    /// Both apps, a command in the reader's search and the selected pages' menu: turns the pages a quarter turn counter-clockwise (the desktop's Rotate left).
    static var rotateLeft: String { NSLocalizedString("mobile-rotate-left", comment: "") }
    /// Both apps, a command in the reader's search: turns the selected pages (else the page in view) a quarter turn clockwise (the desktop's Rotate right).
    static var rotateRight: String { NSLocalizedString("mobile-rotate-right", comment: "") }
    /// Both apps, a command in the reader's search: saves the selected pages (else the page in view) as a new PDF, put where the person picks (the desktop's Extract pages…).
    static var extractPages: String { NSLocalizedString("mobile-extract-pages", comment: "") }
    /// Both apps, a command in the reader's search: removes the selected pages (the desktop's Delete pages).
    static var deletePages: String { NSLocalizedString("mobile-delete-pages", comment: "") }
    /// Both apps, the picked pages' More menu and the reader's search: puts a copy of each right after it (the desktop's Duplicate pages).
    static var duplicatePages: String { NSLocalizedString("mobile-duplicate-pages", comment: "") }
    /// Both apps, reading mode, beside a page's number when the page has no text to read (a picture, a scan without text).
    static var pageNoText: String { NSLocalizedString("mobile-page-no-text", comment: "") }
    /// All apps, the Aa button and its panel's name: the text's size, font and theme. The phones: in reading mode (screen reader). The desktop: for a book such as an EPUB, the toolbar button's tooltip and an item in the View and More menus.
    static var textOptions: String { NSLocalizedString("mobile-text-options", comment: "") }
    /// All apps, reading mode's text size: the phones' slider in the Aa panel that makes the text smaller or larger (screen reader), and there also a text box's size; the desktop's View menu's submenu with bigger and smaller text.
    static var textSize: String { NSLocalizedString("mobile-text-size", comment: "") }
    /// Both apps, under reading mode's Aa panel: the text's size begins at the system's text size (Dynamic Type, font size), then follows the slider.
    static var sizeFromSystem: String { NSLocalizedString("mobile-size-from-system", comment: "") }
    /// Both apps, reading mode's Aa panel: text set in a typeface with serifs (one short word).
    static var serif: String { NSLocalizedString("mobile-serif", comment: "") }
    /// Both apps, reading mode's Aa panel: text set in a typeface without serifs (one short word).
    static var sans: String { NSLocalizedString("mobile-sans", comment: "") }
    /// Both apps, reading mode's theme: light or dark as the system is (one short word).
    static var themeAuto: String { NSLocalizedString("mobile-theme-auto", comment: "") }
    /// Both apps, reading mode's theme: warm, paper-coloured background with brown text (one short word).
    static var sepia: String { NSLocalizedString("mobile-sepia", comment: "") }
    /// Both apps, reading mode: a figure drawn from its page, as a screen reader names it; $page is the page's number.
    static func figurePage(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-figure-page", comment: ""), locale: locale, page)
    }
    /// Both apps, reading mode: a table drawn from its page, as a screen reader names it; $page is the page's number.
    static func tablePage(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-table-page", comment: ""), locale: locale, page)
    }
    /// Both apps, reading mode, under a table drawn from its page: shows its cells as text instead.
    static var asText: String { NSLocalizedString("mobile-as-text", comment: "") }
    /// Both apps, reading mode, under a table shown as text: shows it drawn as it is on its page again.
    static var asOnPage: String { NSLocalizedString("mobile-as-on-page", comment: "") }
    /// Both apps, reading mode, under a table (and a figure's hint): goes back to the pages, at that table or figure.
    static var showOnPage: String { NSLocalizedString("mobile-show-on-page", comment: "") }
    /// Both apps, reading mode: a footnote's mark (∗, †, 1) as a screen reader says it, in its paragraph; $n is the footnote's number.
    static func footnote(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-footnote", comment: ""), locale: locale, n)
    }
    /// Both apps, reading mode's Contents for a document with no outline when no headings were found in it.
    static var noHeadings: String { NSLocalizedString("mobile-no-headings", comment: "") }
    /// Both apps, the reader's reading mode switch (a toggle with a page-of-text icon, selected while reading): its name for a screen reader, and the tablet's More menu item.
    static var readingMode: String { NSLocalizedString("mobile-reading-mode", comment: "") }
    /// Both apps, reading mode, under a page's number when the page is mostly a form: it's read and filled in as the page (Show on page goes there).
    static var pageForm: String { NSLocalizedString("mobile-page-form", comment: "") }
    /// Both apps, the picked pages' More menu and the reader's search: an empty page after the last picked page (else the page in view), its size (the desktop's Insert blank page).
    static var insertBlankPage: String { NSLocalizedString("mobile-insert-blank-page", comment: "") }
    /// Both apps, the Watermark sheet's style choice: text at an edge of the pages (beside Watermark, across them).
    static var stamp: String { NSLocalizedString("mobile-stamp", comment: "") }
    /// Both apps, the Stamp sheet's button that stamps the pages.
    static var addStamp: String { NSLocalizedString("mobile-add-stamp", comment: "") }
    /// Both apps, Add's item and the reader's search for text stamped on the pages, its sheet's title, and its style choice: large faint text across the page.
    static var watermark: String { NSLocalizedString("mobile-watermark", comment: "") }
    /// Both apps, the Stamp sheet's text field's label.
    static var stampText: String { NSLocalizedString("mobile-stamp-text", comment: "") }
    /// Both apps, under the Stamp sheet's text field: $number, $total and $file are codes the person types ({page}, {pages}, {file}), shown as they are.
    static func stampTextHelp(_ number: String, _ total: String, _ file: String) -> String {
        String(format: NSLocalizedString("mobile-stamp-text-help", comment: ""), locale: locale, number, total, file)
    }
    /// Both apps, under the Stamp sheet's text field when Add stamp is tapped with no text.
    static var stampTextNeeded: String { NSLocalizedString("mobile-stamp-text-needed", comment: "") }
    /// Both apps, the Stamp sheet's label over the 3 × 3 grid of where the stamp goes.
    static var stampPosition: String { NSLocalizedString("mobile-stamp-position", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid, as a screen reader names it.
    static var atTopLeft: String { NSLocalizedString("mobile-at-top-left", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atTop: String { NSLocalizedString("mobile-at-top", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atTopRight: String { NSLocalizedString("mobile-at-top-right", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atLeft: String { NSLocalizedString("mobile-at-left", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atCentre: String { NSLocalizedString("mobile-at-centre", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atRight: String { NSLocalizedString("mobile-at-right", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atBottomLeft: String { NSLocalizedString("mobile-at-bottom-left", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atBottom: String { NSLocalizedString("mobile-at-bottom", comment: "") }
    /// Both apps, a place in the Stamp sheet's grid.
    static var atBottomRight: String { NSLocalizedString("mobile-at-bottom-right", comment: "") }
    /// Both apps, the Stamp sheet's slider: the text's size in points.
    static var stampSize: String { NSLocalizedString("mobile-stamp-size", comment: "") }
    /// Both apps, the Stamp sheet's slider: how see-through the stamp is.
    static var stampOpacity: String { NSLocalizedString("mobile-stamp-opacity", comment: "") }
    /// Both apps, the Stamp sheet's choice of pages (when some are picked): every page.
    static var stampAllPages: String { NSLocalizedString("mobile-stamp-all-pages", comment: "") }
    /// Both apps, the Stamp sheet's choice of pages: the picked ones; $count how many.
    static func stampSelectedPages(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-stamp-selected-pages", comment: ""), locale: locale, count)
    }
    /// Both apps, under the Stamp sheet's text field when the core refuses the text: a character the standard fonts (Western European) can't show.
    static var stampCantSet: String { NSLocalizedString("mobile-stamp-cant-set", comment: "") }
    /// Both apps, Add ▸ Stamp (and the iPad's toolbar): puts a stamp, such as Approved or a company seal, on the page.
    static var stamps: String { NSLocalizedString("mobile-stamps", comment: "") }
    /// Both apps, the stamps sheet's title.
    static var stampsTitle: String { NSLocalizedString("mobile-stamps-title", comment: "") }
    /// Both apps, the stamps sheet's group of the person's own stamps.
    static var stampsMine: String { NSLocalizedString("mobile-stamps-mine", comment: "") }
    /// Both apps, the stamps sheet's group of built-in stamps (Approved, Draft…).
    static var stampsStandard: String { NSLocalizedString("mobile-stamps-standard", comment: "") }
    /// Both apps, the stamps sheet's header button: a new stamp.
    static var stampsNew: String { NSLocalizedString("mobile-stamps-new", comment: "") }
    /// Both apps, the title of the menu (iOS) or sheet (Android) of where a new stamp comes from.
    static var stampsNewFrom: String { NSLocalizedString("mobile-stamps-new-from", comment: "") }
    /// Both apps, a new stamp from a picture in Photos (the gallery).
    static var stampsPhotos: String { NSLocalizedString("mobile-stamps-photos", comment: "") }
    /// Both apps, a new stamp from a photo taken now (the paper is taken out).
    static var stampsCamera: String { NSLocalizedString("mobile-stamps-camera", comment: "") }
    /// Both apps, a new stamp from a file (an image or a PDF's first page).
    static var stampsFiles: String { NSLocalizedString("mobile-stamps-files", comment: "") }
    /// Both apps, a new stamp from an image copied.
    static var stampsPaste: String { NSLocalizedString("mobile-stamps-paste", comment: "") }
    /// Both apps, a new stamp of words typed.
    static var stampsText: String { NSLocalizedString("mobile-stamps-text", comment: "") }
    /// Both apps, the new text stamp's title.
    static var stampsNewTitle: String { NSLocalizedString("mobile-stamps-new-title", comment: "") }
    /// Both apps, the new text stamp's field: its words (lines after the first are smaller).
    static var stampsWords: String { NSLocalizedString("mobile-stamps-words", comment: "") }
    /// Both apps, the words field's placeholder: an example stamp's word, as on an invoice.
    static var stampsWordsEmpty: String { NSLocalizedString("mobile-stamps-words-empty", comment: "") }
    /// Both apps, before the buttons that put a field into the words.
    static var stampsAdd: String { NSLocalizedString("mobile-stamps-add", comment: "") }
    /// Both apps, a button: puts the date (filled in when placed) into the words.
    static var stampsFieldDate: String { NSLocalizedString("mobile-stamps-field-date", comment: "") }
    /// Both apps, a button: puts the person's name (filled in when placed) into the words.
    static var stampsFieldName: String { NSLocalizedString("mobile-stamps-field-name", comment: "") }
    /// Both apps, a button: puts the page number (filled in when placed) into the words.
    static var stampsFieldPage: String { NSLocalizedString("mobile-stamps-field-page", comment: "") }
    /// Both apps, the new text stamp's frame choice.
    static var stampsBorder: String { NSLocalizedString("mobile-stamps-border", comment: "") }
    /// Both apps, no frame around the stamp's words.
    static var stampsBorderNone: String { NSLocalizedString("mobile-stamps-border-none", comment: "") }
    /// Both apps, one frame around the stamp's words.
    static var stampsBorderBox: String { NSLocalizedString("mobile-stamps-border-box", comment: "") }
    /// Both apps, two frames, one inside the other.
    static var stampsBorderDouble: String { NSLocalizedString("mobile-stamps-border-double", comment: "") }
    /// Both apps, the stamp's name in the person's stamps.
    static var stampsName: String { NSLocalizedString("mobile-stamps-name", comment: "") }
    /// Both apps, the new text stamp's button: keeps it and places it.
    static var stampsSave: String { NSLocalizedString("mobile-stamps-save", comment: "") }
    /// Both apps, under the words field when Save is pressed with none.
    static var stampsNeedWords: String { NSLocalizedString("mobile-stamps-need-words", comment: "") }
    /// Both apps, when Paste finds no image copied.
    static var stampsNoImage: String { NSLocalizedString("mobile-stamps-no-image", comment: "") }
    /// Both apps, when an image can't be made a stamp; $error is a technical reason in English.
    static func stampsCantUse(_ error: String) -> String {
        String(format: NSLocalizedString("mobile-stamps-cant-use", comment: ""), locale: locale, error)
    }
    /// All apps, deletes the selected stamp from the page (its menu); on the phones also one of the person's own stamps (menu item, swipe).
    static var stampsDelete: String { NSLocalizedString("mobile-stamps-delete", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampApproved: String { NSLocalizedString("mobile-stamp-approved", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampRejected: String { NSLocalizedString("mobile-stamp-rejected", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampDraft: String { NSLocalizedString("mobile-stamp-draft", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampFinal: String { NSLocalizedString("mobile-stamp-final", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampConfidential: String { NSLocalizedString("mobile-stamp-confidential", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampReceived: String { NSLocalizedString("mobile-stamp-received", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampReviewed: String { NSLocalizedString("mobile-stamp-reviewed", comment: "") }
    /// Both apps, a standard stamp's word, as stamps print it.
    static var stampForComment: String { NSLocalizedString("mobile-stamp-for-comment", comment: "") }
    /// Both apps, a placed stamp as the screen reader names it; $words are its words or its name.
    static func stampsNamed(_ words: String) -> String {
        String(format: NSLocalizedString("mobile-stamps-named", comment: ""), locale: locale, words)
    }
    /// Both apps, a placed stamp's menu: turns it a quarter clockwise.
    static var stampsTurn: String { NSLocalizedString("mobile-stamps-turn", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: turns it 15° clockwise.
    static var stampsTurnRight: String { NSLocalizedString("mobile-stamps-turn-right", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: turns it 15° anticlockwise.
    static var stampsTurnLeft: String { NSLocalizedString("mobile-stamps-turn-left", comment: "") }
    /// Both apps, a placed stamp's menu: how faint it's drawn.
    static var stampsOpacity: String { NSLocalizedString("mobile-stamps-opacity", comment: "") }
    /// Both apps, a placed stamp's menu: keeps it in the person's stamps.
    static var stampsSaveMine: String { NSLocalizedString("mobile-stamps-save-mine", comment: "") }
    /// Both apps, a brief message once Save to my stamps is done.
    static var stampsSaved: String { NSLocalizedString("mobile-stamps-saved", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: moves it up.
    static var stampsMoveUp: String { NSLocalizedString("mobile-stamps-move-up", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: moves it down.
    static var stampsMoveDown: String { NSLocalizedString("mobile-stamps-move-down", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: makes it bigger.
    static var stampsBigger: String { NSLocalizedString("mobile-stamps-bigger", comment: "") }
    /// Both apps, the screen reader's action on a placed stamp: makes it smaller.
    static var stampsSmaller: String { NSLocalizedString("mobile-stamps-smaller", comment: "") }
    /// Both apps, Settings' section for stamps.
    static var stampsSettings: String { NSLocalizedString("mobile-stamps-settings", comment: "") }
    /// Both apps, under Settings' name field for stamps.
    static var stampsYourNameAbout: String { NSLocalizedString("mobile-stamps-your-name-about", comment: "") }
    /// Both apps, Settings: writes the person's stamps into one file, to share.
    static var stampsExport: String { NSLocalizedString("mobile-stamps-export", comment: "") }
    /// Both apps, Settings: adds the stamps in such a file.
    static var stampsImport: String { NSLocalizedString("mobile-stamps-import", comment: "") }
    /// Both apps, after Import stamps; $count is how many were added.
    static func stampsImported(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-stamps-imported", comment: ""), locale: locale, count)
    }
    /// Both apps, when Export or Import fails; $error is a technical reason in English.
    static func stampsCantFile(_ error: String) -> String {
        String(format: NSLocalizedString("mobile-stamps-cant-file", comment: ""), locale: locale, error)
    }
    /// All apps, goes to that page: the phones' command in the reader's search when a page number is typed, and an outline entry's long-press menu; the desktop's button under the preview of a link's destination. $page is its number, or on the desktop the page's own label (“iv”, “Ch-1”).
    static func goToPageNumber(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-go-to-page-number", comment: ""), locale: locale, page)
    }
    /// Both apps, the notice when a damaged file was read repaired (Android: under the reader's bar; iOS: over the pages, with Save a copy…), the desktop's words; $app is the app's name.
    static func repairedNotice(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-repaired-notice", comment: ""), locale: locale, app)
    }
    /// Both apps, the dot after a document's name while it has unsaved changes (screen reader; one word).
    static var edited: String { NSLocalizedString("mobile-edited", comment: "") }
    /// Both apps, the title of the alert after saving a document's changes failed; $name is its file name.
    static func saveFailed(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-save-failed", comment: ""), locale: locale, name)
    }
    /// Both apps, under that title when the file couldn't be written.
    static var saveFailedAbout: String { NSLocalizedString("mobile-save-failed-about", comment: "") }
    /// Android, a scan draft's menu on Home: throws the draft away.
    static var discard: String { NSLocalizedString("mobile-discard", comment: "") }
    /// iOS, the menu over selected text: strikes it through.
    static var strike: String { NSLocalizedString("mobile-strike", comment: "") }
    /// iOS, the text box's text field's placeholder.
    static var text: String { NSLocalizedString("mobile-text", comment: "") }
    /// Both apps, the reader's Add (iOS's bar, Android's dock), its menu of what can be put on a page; on iOS also the button that puts a note or text box on the page once its text is typed.
    static var add: String { NSLocalizedString("mobile-add", comment: "") }
    /// Both apps, under that title when the file can't be changed where it is (another app's copy, a read-only folder).
    static var saveReadOnly: String { NSLocalizedString("mobile-save-read-only", comment: "") }
    /// Android, the alert when leaving with changes that couldn't be saved: leaves (the changes stay kept, offered again next time).
    static var leaveAnyway: String { NSLocalizedString("mobile-leave-anyway", comment: "") }
    /// Both apps, the markup bar's button that opens the signatures.
    static var sign: String { NSLocalizedString("mobile-sign", comment: "") }
    /// Both apps, the signatures sheet's title.
    static var signatures: String { NSLocalizedString("mobile-signatures", comment: "") }
    /// iOS, the button that makes a new signature, and that sheet's title.
    static var signNew: String { NSLocalizedString("mobile-sign-new", comment: "") }
    /// iOS, under that title.
    static var signNewAbout: String { NSLocalizedString("mobile-sign-new-about", comment: "") }
    /// iOS, how a new signature is made: drawn on the pad.
    static var signDraw: String { NSLocalizedString("mobile-sign-draw", comment: "") }
    /// iOS, how a new signature is made: typed, set in a script face.
    static var signType: String { NSLocalizedString("mobile-sign-type", comment: "") }
    /// iOS, how a new signature is made: from a picture of it.
    static var signImage: String { NSLocalizedString("mobile-sign-image", comment: "") }
    /// Both apps, on the pad's line, before anything is drawn.
    static var signHere: String { NSLocalizedString("mobile-sign-here", comment: "") }
    /// iOS, the drawing pad, as a screen reader names it.
    static var signPad: String { NSLocalizedString("mobile-sign-pad", comment: "") }
    /// iOS, the choice of the signature's ink (black or blue).
    static var signInk: String { NSLocalizedString("mobile-sign-ink", comment: "") }
    /// iOS, the typed signature's field placeholder.
    static var signYourName: String { NSLocalizedString("mobile-sign-your-name", comment: "") }
    /// iOS, under a signature's picture.
    static var signImageNote: String { NSLocalizedString("mobile-sign-image-note", comment: "") }
    /// iOS, the button that keeps the new signature and places it.
    static var signSave: String { NSLocalizedString("mobile-sign-save", comment: "") }
    /// Both apps, under the pad when Save signature is pressed with nothing drawn.
    static var signNeedDrawing: String { NSLocalizedString("mobile-sign-need-drawing", comment: "") }
    /// Both apps, under the field when Save signature is pressed with nothing typed.
    static var signNeedName: String { NSLocalizedString("mobile-sign-need-name", comment: "") }
    /// Both apps, when Save signature is pressed with no picture chosen.
    static var signNeedImage: String { NSLocalizedString("mobile-sign-need-image", comment: "") }
    /// iOS, a kept signature's menu: deletes it from this device.
    static var signDelete: String { NSLocalizedString("mobile-sign-delete", comment: "") }
    /// Both apps, the button that empties the signature pad (shown once something is drawn). On Android also Settings' Storage row's button: clears page images and thumbnails.
    static var clear: String { NSLocalizedString("mobile-clear", comment: "") }
    /// iOS, under the kept signatures: where they're kept.
    static var signKept: String { NSLocalizedString("mobile-sign-kept", comment: "") }
    /// iOS, the button that picks a signature's picture from Photos.
    static var signFromPhotos: String { NSLocalizedString("mobile-sign-from-photos", comment: "") }
    /// iOS, the button that picks a signature's picture from Files.
    static var signFromFiles: String { NSLocalizedString("mobile-sign-from-files", comment: "") }
    /// Both apps, the pill while filling a form in a certified document (signed by its author, allowing form filling).
    static var formCertified: String { NSLocalizedString("mobile-form-certified", comment: "") }
    /// Both apps, the same pill for a certified document that allows no changes at all.
    static var formCertifiedLocked: String { NSLocalizedString("mobile-form-certified-locked", comment: "") }
    /// Both apps, the button over the keyboard that goes to the form's previous field.
    static var previousField: String { NSLocalizedString("mobile-previous-field", comment: "") }
    /// Both apps, the button over the keyboard that goes to the form's next field.
    static var nextField: String { NSLocalizedString("mobile-next-field", comment: "") }
    /// iOS, the field in a combo box's list for text of one's own, its placeholder.
    static var choiceOther: String { NSLocalizedString("mobile-choice-other", comment: "") }
    /// Android, a kept signature, as a screen reader names it (a tap places it).
    static func signatureN(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-signature-n", comment: ""), locale: locale, n)
    }
    /// Android, the button beside a kept signature that deletes it.
    static var deleteSignature: String { NSLocalizedString("mobile-delete-signature", comment: "") }
    /// Android, under the kept signatures: they're stored in the app's own files, on this phone or tablet only.
    static var keptOnDevice: String { NSLocalizedString("mobile-kept-on-device", comment: "") }
    /// Android, the signature sheet's button that makes a new one, and the title over it.
    static var newSignature: String { NSLocalizedString("mobile-new-signature", comment: "") }
    /// Android, where a new signature comes from (Draw, Type, Image), as a screen reader names the choice.
    static var signatureFrom: String { NSLocalizedString("mobile-signature-from", comment: "") }
    /// Both apps, a new signature drawn with a finger or a stylus (one word); also the reader's dock's Draw, which turns on drawing on the pages (a verb).
    static var draw: String { NSLocalizedString("mobile-draw", comment: "") }
    /// Android, a new signature typed as a name (one word).
    static var type: String { NSLocalizedString("mobile-type", comment: "") }
    /// Both apps, a new signature from a picture of it (one word); also Add ▸ Image in the reader, a picture put on the page.
    static var image: String { NSLocalizedString("mobile-image", comment: "") }
    /// Android, the label of the field a typed signature's name goes in.
    static var signName: String { NSLocalizedString("mobile-sign-name", comment: "") }
    /// Android, that field's placeholder.
    static var yourName: String { NSLocalizedString("mobile-your-name", comment: "") }
    /// Android, the box a signature is drawn in, as a screen reader names it.
    static var signaturePad: String { NSLocalizedString("mobile-signature-pad", comment: "") }
    /// Android, in the box until a name is typed.
    static var typedEmpty: String { NSLocalizedString("mobile-typed-empty", comment: "") }
    /// Android, in the box until a picture is chosen.
    static var imageEmpty: String { NSLocalizedString("mobile-image-empty", comment: "") }
    /// Android, beside Choose image: what happens to the picture.
    static var imageNote: String { NSLocalizedString("mobile-image-note", comment: "") }
    /// Android, the button that opens the system's photo picker for a signature's picture.
    static var chooseImage: String { NSLocalizedString("mobile-choose-image", comment: "") }
    /// Android, the button that keeps the new signature and places it.
    static var saveSignature: String { NSLocalizedString("mobile-save-signature", comment: "") }
    /// Android, under the box when the chosen file can't be read as a picture.
    static var notAPicture: String { NSLocalizedString("mobile-not-a-picture", comment: "") }
    /// Android, Home's button (and its empty list's second action) that opens the camera to scan pages into a new PDF.
    static var scanDocument: String { NSLocalizedString("mobile-scan-document", comment: "") }
    /// Android, the reader's More menu: scans pages with the camera, added after the page in view.
    static var scanPages: String { NSLocalizedString("mobile-scan-pages", comment: "") }
    /// Android, at the top of the camera while scanning into a new document (kept in the app's Scans folder).
    static var scanNewPdf: String { NSLocalizedString("mobile-scan-new-pdf", comment: "") }
    /// Android, at the top of the camera while scanning into an open document; $page is the page the scans follow, $name the document.
    static func scanAfterPage(_ page: Int, _ name: String) -> String {
        String(format: NSLocalizedString("mobile-scan-after-page", comment: ""), locale: locale, page, name)
    }
    /// Android, the camera's close button (the scan is kept, to resume).
    static var close: String { NSLocalizedString("mobile-close", comment: "") }
    /// Android, the camera's torch button, as a screen reader names it.
    static var torch: String { NSLocalizedString("mobile-torch", comment: "") }
    /// Android, the camera's shutter, as a screen reader names it.
    static var capturePage: String { NSLocalizedString("mobile-capture-page", comment: "") }
    /// Android and the desktop (one short word). Android: the camera's switch that takes a page by itself once it's held steady, and the colour mode that picks text or colour by itself. The desktop: Print's orientation choice, beside Portrait and Landscape, that picks the paper's direction from the pages.
    static var auto: String { NSLocalizedString("mobile-auto", comment: "") }
    /// Android, that switch as a screen reader names it.
    static var autoCapture: String { NSLocalizedString("mobile-auto-capture", comment: "") }
    /// iOS, a switch's state as VoiceOver says it (the camera's Auto-capture).
    static var on: String { NSLocalizedString("mobile-on", comment: "") }
    /// iOS, the same, off.
    static var off: String { NSLocalizedString("mobile-off", comment: "") }
    /// Android, the camera's guidance when no page is in view.
    static var lineUpPage: String { NSLocalizedString("mobile-line-up-page", comment: "") }
    /// Android, the camera's guidance when a page is found but still moving.
    static var holdSteady: String { NSLocalizedString("mobile-hold-steady", comment: "") }
    /// Android, the camera's guidance when the page is held steady and can be taken.
    static var pageFound: String { NSLocalizedString("mobile-page-found", comment: "") }
    /// Android, the camera's guidance when the page is too small in the frame.
    static var moveCloser: String { NSLocalizedString("mobile-move-closer", comment: "") }
    /// Android, the camera's page stack, as a screen reader names it.
    static func pagesCaptured(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-pages-captured", comment: ""), locale: locale, count)
    }
    /// Android, the review's button that goes back to the camera for more pages.
    static var keepScanning: String { NSLocalizedString("mobile-keep-scanning", comment: "") }
    /// Android, the review's button that opens the page's corners to move.
    static var crop: String { NSLocalizedString("mobile-crop", comment: "") }
    /// Android, turns a scanned page a quarter turn.
    static var rotate: String { NSLocalizedString("mobile-rotate", comment: "") }
    /// Android, takes the selected page again with the camera.
    static var retake: String { NSLocalizedString("mobile-retake", comment: "") }
    /// Android, a scanned page's colour mode for text: black and white, smallest (one short word).
    static var textMode: String { NSLocalizedString("mobile-text-mode", comment: "") }
    /// Android, a scanned page's colour mode that keeps every colour (one short word).
    static var colourMode: String { NSLocalizedString("mobile-colour-mode", comment: "") }
    /// Android, the review's main button; $name is the open document the pages go into.
    static func addPages(_ count: Int, _ name: String) -> String {
        String(format: NSLocalizedString("mobile-add-pages", comment: ""), locale: locale, count, name)
    }
    /// Android, the review's main button for a new document.
    static var saveAsPdf: String { NSLocalizedString("mobile-save-as-pdf", comment: "") }
    /// Android, a scanned page in the review, as a screen reader names it; $size is its size in the file.
    static func scannedPage(_ page: Int, _ size: String) -> String {
        String(format: NSLocalizedString("mobile-scanned-page", comment: ""), locale: locale, page, size)
    }
    /// Android, puts a page's corners back where the camera found them.
    static var reset: String { NSLocalizedString("mobile-reset", comment: "") }
    /// Android, the pill over the reader after scanned pages were added (beside Undo).
    static func pagesAdded(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-pages-added", comment: ""), locale: locale, count)
    }
    /// Android, Home's row for a scan closed before its pages were added.
    static var unfinishedScan: String { NSLocalizedString("mobile-unfinished-scan", comment: "") }
    /// Android, under that row's title: how many pages, and the document they're for.
    static func scanFor(_ count: Int, _ name: String) -> String {
        String(format: NSLocalizedString("mobile-scan-for", comment: ""), locale: locale, count, name)
    }
    /// Android, that row's button: back to the camera with its pages.
    static var resumeScan: String { NSLocalizedString("mobile-resume-scan", comment: "") }
    /// Android, in the camera's place when the app may not use the camera.
    static var cameraOff: String { NSLocalizedString("mobile-camera-off", comment: "") }
    /// Android, the button beside that: the app's page in the system's settings.
    static var openSettings: String { NSLocalizedString("mobile-open-settings", comment: "") }
    /// Android, in the camera's place when it couldn't be started.
    static var cameraFailed: String { NSLocalizedString("mobile-camera-failed", comment: "") }
    /// Android, in the review when adding or saving the pages failed (they stay in the scan).
    static func scanNotSaved(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-scan-not-saved", comment: ""), locale: locale, count)
    }
    /// Android, a pill while the text recognition models download (the first time a scan needs them); $percent is how much has come.
    static func gettingOcr(_ percent: String) -> String {
        String(format: NSLocalizedString("mobile-getting-ocr", comment: ""), locale: locale, percent)
    }
    /// Android, the file name of a scan saved with no document open (in the app's Scans folder); $date like 2026-11-29, $time like 14.32.
    static func scanUntitled(_ date: String, _ time: String) -> String {
        String(format: NSLocalizedString("mobile-scan-untitled", comment: ""), locale: locale, date, time)
    }
    /// Android, over the camera when a photo couldn't be written to the scan (a full disk, as a rule); shown until a page is kept.
    static var pageNotKept: String { NSLocalizedString("mobile-page-not-kept", comment: "") }
    /// iOS, the system's question about the camera (Info.plist's NSCameraUsageDescription): why the app wants it.
    static var cameraUsage: String { NSLocalizedString("mobile-camera-usage", comment: "") }
    /// iOS, a scanned page's corner in the corner editor, as a screen reader names it (moved with swipes up and down).
    static var cornerTopLeft: String { NSLocalizedString("mobile-corner-top-left", comment: "") }
    /// iOS, the same, another corner.
    static var cornerTopRight: String { NSLocalizedString("mobile-corner-top-right", comment: "") }
    /// iOS, the same, another corner.
    static var cornerBottomRight: String { NSLocalizedString("mobile-corner-bottom-right", comment: "") }
    /// iOS, the same, another corner.
    static var cornerBottomLeft: String { NSLocalizedString("mobile-corner-bottom-left", comment: "") }
    /// iOS, on the camera and in the scan's review when a page or a change couldn't be written to the device (the scan so far is kept).
    static var scanWriteFailed: String { NSLocalizedString("mobile-scan-write-failed", comment: "") }
    /// Both apps, the scanner's auto-capture control: the option that takes pages only with the shutter (one short word).
    static var manual: String { NSLocalizedString("mobile-manual", comment: "") }
    /// Both apps, over the camera right after a page is taken (beside Undo); $page is its number in the scan.
    static func scanPageAdded(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-scan-page-added", comment: ""), locale: locale, page)
    }
    /// Both apps, a scanned page's menu: moves it one place earlier.
    static var moveLeft: String { NSLocalizedString("mobile-move-left", comment: "") }
    /// Both apps, a scanned page's menu: moves it one place later.
    static var moveRight: String { NSLocalizedString("mobile-move-right", comment: "") }
    /// Both apps, a scanned page's menu: opens the manual margin brush editor to clean a thumb or edge shadow.
    static var cleanMargin: String { NSLocalizedString("mobile-clean-margin", comment: "") }
    /// Both apps, scan review banner when a finger or thumb appears to overlap printed text (non-destructive retake nudge).
    static var thumbOverText: String { NSLocalizedString("mobile-thumb-over-text", comment: "") }
    /// Both apps, manual margin brush editor: label beside the brush size slider.
    static var brush: String { NSLocalizedString("mobile-brush", comment: "") }
    /// Both apps, manual margin brush editor: applies the text-safe harmonic fill to the brushed margin.
    static var apply: String { NSLocalizedString("mobile-apply", comment: "") }
    /// Both apps, manual margin brush editor: confirmation pill after applying the text-safe margin fill.
    static var textProtected: String { NSLocalizedString("mobile-text-protected", comment: "") }
    /// Both apps, a scanned page's menu, last: deletes the page from the scan.
    static var deletePage: String { NSLocalizedString("mobile-delete-page", comment: "") }
    /// Both apps, on a scanned page's preview while it's being made (cut along its corners, flattened).
    static var straightening: String { NSLocalizedString("mobile-straightening", comment: "") }
    /// Both apps, under the scan review's title: the scan's size in the file ($size, like 296 kB), and that its text can be searched.
    static func scanSize(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-scan-size", comment: ""), locale: locale, size)
    }
    /// Android, under the scan review's title instead of mobile-scan-size when text recognition's models couldn't be downloaded (offline): the scan's size ($size, like 296 kB), and that its text can't be searched.
    static func scanSizeUnsearchable(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-scan-size-unsearchable", comment: ""), locale: locale, size)
    }
    /// Android, the scan review, under its title when text recognition's models couldn't be downloaded (offline), beside Try again (which downloads them and reads the pages).
    static var scanUnread: String { NSLocalizedString("mobile-scan-unread", comment: "") }
    /// Both apps, the scan review's colour mode control (Auto, Text, Colour), as a screen reader names it.
    static var colourModeLabel: String { NSLocalizedString("mobile-colour-mode-label", comment: "") }
    /// Both apps, the camera's tip when it's too dark to find the page and the torch is off (its action, Turn on light, follows).
    static var tipDark: String { NSLocalizedString("mobile-tip-dark", comment: "") }
    /// Both apps, the action in the too-dark tip: switches the torch on.
    static var tipDarkAction: String { NSLocalizedString("mobile-tip-dark-action", comment: "") }
    /// Both apps, the camera's tip when it's too dark with the torch on, or no torch.
    static var tipDarkNoTorch: String { NSLocalizedString("mobile-tip-dark-no-torch", comment: "") }
    /// Both apps, the camera's tip when the picture is blurred or moving.
    static var tipMoving: String { NSLocalizedString("mobile-tip-moving", comment: "") }
    /// Both apps, the camera's tip when the page hardly stands out from what it lies on.
    static var tipContrast: String { NSLocalizedString("mobile-tip-contrast", comment: "") }
    /// Both apps, the camera's tip when the page runs past the edge of the picture.
    static var tipPartial: String { NSLocalizedString("mobile-tip-partial", comment: "") }
    /// Both apps, drawing's tool in the drawing pill: draws freehand lines (the desktop's pen).
    static var pen: String { NSLocalizedString("mobile-pen", comment: "") }
    /// Both apps, the help shown for a moment as the dock's Highlight comes on: a finger drawn across text highlights it.
    static var highlightHint: String { NSLocalizedString("mobile-highlight-hint", comment: "") }
    /// Both apps, the help shown for a moment after Add ▸ Note: a tap on the page places the note there.
    static var noteHint: String { NSLocalizedString("mobile-note-hint", comment: "") }
    /// Both apps, the help shown for a moment after Add ▸ Text box: a tap (or a drag, for its size) places the box there.
    static var textBoxHint: String { NSLocalizedString("mobile-text-box-hint", comment: "") }
    /// Both apps, said for a moment when the reader's Undo is tapped with nothing to undo.
    static var nothingToUndo: String { NSLocalizedString("mobile-nothing-to-undo", comment: "") }
    /// Both apps, Edit text's note on a line of a block that can't be changed as a paragraph; $why is the editor's reason (in English).
    static func textLineOnly(_ why: String) -> String {
        String(format: NSLocalizedString("mobile-text-line-only", comment: ""), locale: locale, why)
    }
    /// Both apps, the bar's button while a paragraph is being changed: change only the line the caret is on (the desktop's Option-click).
    static var textOneLine: String { NSLocalizedString("mobile-text-one-line", comment: "") }
    /// Both apps, the bar's button for a paragraph told wrong: split it in two before the caret's line.
    static var textSplit: String { NSLocalizedString("mobile-text-split", comment: "") }
    /// Both apps, the bar's button for a paragraph told wrong: join it with the block below it.
    static var textJoin: String { NSLocalizedString("mobile-text-join", comment: "") }
    /// Both apps, the bar's note when a paragraph as typed is too long for the space below it.
    static var textWontFit: String { NSLocalizedString("mobile-text-wont-fit", comment: "") }
    /// Both apps, the bar's button that sets the paragraph smaller to fit; $size is the type size it'd be, in points.
    static func textFit(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-text-fit", comment: ""), locale: locale, size)
    }
    /// Both apps, said after the note above when even a tenth smaller won't fit.
    static var textFitNone: String { NSLocalizedString("mobile-text-fit-none", comment: "") }
    /// Both apps, the bar's button that sets the paragraph over what's below it.
    static var textOverlap: String { NSLocalizedString("mobile-text-overlap", comment: "") }
    /// Both apps, the button offered after a paragraph got a line or more shorter: pull the text below up into the space.
    static var textCloseUp: String { NSLocalizedString("mobile-text-close-up", comment: "") }
    /// Both apps, the title of the message after saving a signed file whose text was changed.
    static var textSavedSigned: String { NSLocalizedString("mobile-text-saved-signed", comment: "") }
    /// Both apps, that message's explanation.
    static var textSavedSignedAbout: String { NSLocalizedString("mobile-text-saved-signed-about", comment: "") }
    /// Both apps, the title of the message when Edit text finds text it can't change there (the reason follows, from the editor).
    static var textNotEditable: String { NSLocalizedString("mobile-text-not-editable", comment: "") }
    /// Both apps, Edit text's note under the field as it's typed; $count characters, $font the line's font, $other the standard font that sets them.
    static func textSubstituted(_ count: Int, _ font: String, _ other: String) -> String {
        String(format: NSLocalizedString("mobile-text-substituted", comment: ""), locale: locale, count, font, other)
    }
    /// Both apps, Edit text's note under the field: characters no font has, so the line can't be changed to it; $font the line's font.
    static func textCantSet(_ count: Int, _ font: String) -> String {
        String(format: NSLocalizedString("mobile-text-cant-set", comment: ""), locale: locale, count, font)
    }
    /// Both apps, the Pages sheet's button that starts picking pages (Done ends it).
    static var select: String { NSLocalizedString("mobile-select", comment: "") }
    /// Both apps, the Pages sheet's title while picking pages, before any is picked.
    static var selectPages: String { NSLocalizedString("mobile-select-pages", comment: "") }
    /// Both apps, the Pages sheet's + menu: its title, the gap new pages go into (after the last picked page, else the page in view); also the + button's name for a screen reader. $page is the page before the gap.
    static func insertAfterPage(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-insert-after-page", comment: ""), locale: locale, page)
    }
    /// Both apps, the Pages sheet's + menu: puts an empty page into that gap, the size of the page before it.
    static var blankPage: String { NSLocalizedString("mobile-blank-page", comment: "") }
    /// Both apps, the Pages sheet's + menu: every page of a PDF the person picks goes into that gap.
    static var insertFile: String { NSLocalizedString("mobile-insert-file", comment: "") }
    /// Both apps, an outline entry's long-press menu: picks its section's pages in the Pages sheet (Select mode), for the bar's actions; $from and $to are the section's first and last page.
    static func selectPageRange(_ from: Int, _ to: Int) -> String {
        String(format: NSLocalizedString("mobile-select-page-range", comment: ""), locale: locale, from, to)
    }
    /// Both apps, the same, for a section that's one page.
    static func selectOnePage(_ page: Int) -> String {
        String(format: NSLocalizedString("mobile-select-one-page", comment: ""), locale: locale, page)
    }
    /// Both apps, the picked pages' action: saves them as a new PDF (the document stays as it is).
    static var extract: String { NSLocalizedString("mobile-extract", comment: "") }
    /// Both apps, a page menu's item (iOS: long press on a thumbnail): Extract, which asks where the new PDF goes.
    static var extractMore: String { NSLocalizedString("mobile-extract-more", comment: "") }
    /// Both apps, the suggested name of the PDF Extract makes; $name the document's (without .pdf), $pages the pages ("2–3, 5").
    static func extractedName(_ count: Int, _ name: String, _ pages: String) -> String {
        String(format: NSLocalizedString("mobile-extracted-name", comment: ""), locale: locale, count, name, pages)
    }
    /// Both apps, said for a moment after Extract wrote its file; $name the file's.
    static func extracted(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-extracted", comment: ""), locale: locale, name)
    }
    /// Both apps, said when every page is picked and Delete is tapped: a PDF can't have none.
    static var keepOnePage: String { NSLocalizedString("mobile-keep-one-page", comment: "") }
    /// iOS, the error pill when turning, deleting, duplicating, moving or adding pages failed.
    static var couldntChangePages: String { NSLocalizedString("mobile-couldnt-change-pages", comment: "") }
    /// iOS, the error pill when Delete is tapped with every page picked (mobile-keep-one-page under it).
    static var couldntDeletePages: String { NSLocalizedString("mobile-couldnt-delete-pages", comment: "") }
    /// iOS, the error pill when a PDF couldn't be put in after a page; $name is its file name.
    static func couldntAddFile(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-couldnt-add-file", comment: ""), locale: locale, name)
    }
    /// iOS, the error pill when the pages picked couldn't be saved as a new PDF (Extract).
    static var couldntSavePages: String { NSLocalizedString("mobile-couldnt-save-pages", comment: "") }
    /// iOS, the error pill when the pages picked couldn't be made into a PDF to share.
    static var couldntSharePages: String { NSLocalizedString("mobile-couldnt-share-pages", comment: "") }
    /// iOS, the error pill when Share's Word or Excel file couldn't be made.
    static var couldntExport: String { NSLocalizedString("mobile-couldnt-export", comment: "") }
    /// iOS, the error pill when a text box typed on the page couldn't be kept.
    static var couldntKeepTextBox: String { NSLocalizedString("mobile-couldnt-keep-text-box", comment: "") }
    /// iOS, under an error pill's title: nothing was changed, and what to do.
    static var asItWas: String { NSLocalizedString("mobile-as-it-was", comment: "") }
    /// Both apps, a wide window's top bar: the small ▾ beside a tool, which opens its options; $name is the tool (Highlight), as the desktop's tool-options.
    static func toolOptions(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-tool-options", comment: ""), locale: locale, name)
    }
    /// iOS, said until dismissed when an edit made before last time's unsaved changes were restored (as the document opens) brought them back instead of being made (its page numbers may name other pages now).
    static var restoredFirst: String { NSLocalizedString("mobile-restored-first", comment: "") }
    /// Android, the error pill over the pages when pages from another PDF (Pages ▸ + ▸ From file…) couldn't be put in; $name is that file's name.
    static func insertFailed(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-insert-failed", comment: ""), locale: locale, name)
    }
    /// Android, an error pill's button: shows what went wrong, in the engine's words.
    static var details: String { NSLocalizedString("mobile-details", comment: "") }
    /// All apps: the text a size up.
    static var readingBigger: String { NSLocalizedString("reading-bigger", comment: "") }
    /// All apps: the text a size down.
    static var readingSmaller: String { NSLocalizedString("reading-smaller", comment: "") }
    /// All apps: the text's size; $size is a number of points.
    static func readingPoints(_ size: String) -> String {
        String(format: NSLocalizedString("reading-points", comment: ""), locale: locale, size)
    }
    /// All apps: a serif typeface (one short word).
    static var readingSerif: String { NSLocalizedString("reading-serif", comment: "") }
    /// All apps: a sans-serif typeface (one short word).
    static var readingSans: String { NSLocalizedString("reading-sans", comment: "") }
    /// All apps: the name of the typeface choice.
    static var readingFace: String { NSLocalizedString("reading-face", comment: "") }
    /// Both apps, the reader's More menu: opens the Export sheet, which writes the document as a Word or Excel file to share or save.
    static var export: String { NSLocalizedString("mobile-export", comment: "") }
    /// Both apps, the reader's More menu: opens the Export sheet (Word or Excel).
    static var exportMenu: String { NSLocalizedString("mobile-export-menu", comment: "") }
    /// Both apps, the Export sheet, a choice: a Word document (.docx).
    static var exportWord: String { NSLocalizedString("mobile-export-word", comment: "") }
    /// Both apps, under Word in the Export sheet: what the file has.
    static var exportWordAbout: String { NSLocalizedString("mobile-export-word-about", comment: "") }
    /// Both apps, the Export sheet, a choice: an Excel workbook (.xlsx).
    static var exportExcel: String { NSLocalizedString("mobile-export-excel", comment: "") }
    /// Both apps, under Excel in the Export sheet: what the file has.
    static var exportExcelAbout: String { NSLocalizedString("mobile-export-excel-about", comment: "") }
    /// Both apps, the Export sheet's button: writes the file and saves it where the user picks, in Files.
    static var saveToFiles: String { NSLocalizedString("mobile-save-to-files", comment: "") }
    /// Both apps, the Export sheet: a screen reader's name for the spinner in a button while the file is written.
    static var exporting: String { NSLocalizedString("mobile-exporting", comment: "") }
    /// Both apps, the Export sheet when writing the file failed; $error says why (the core's words).
    static func exportFailed(_ error: String) -> String {
        String(format: NSLocalizedString("mobile-export-failed", comment: ""), locale: locale, error)
    }
    /// Both apps, the Export sheet when the file couldn't be written (a full disk, as a rule).
    static var exportCantWrite: String { NSLocalizedString("mobile-export-cant-write", comment: "") }
    /// Both apps, the Export sheet when an Excel export found no tables (the report's count), said under Excel; no file is made.
    static var exportNoTables: String { NSLocalizedString("mobile-export-no-tables", comment: "") }
    /// Both apps, reading mode: a figure's or tile's action (TalkBack and VoiceOver), opening the image viewer.
    static var openImage: String { NSLocalizedString("mobile-open-image", comment: "") }
    /// Both apps, the image viewer's title and its accessibility name: the picture's place among the document's ($n of $count, numbers) and its page ($page).
    static func imagePosition(_ n: String, _ count: Int, _ page: Int) -> String {
        String(format: NSLocalizedString("mobile-image-position", comment: ""), locale: locale, n, count, page)
    }
    /// Both apps, the image viewer: the accessibility action (and button) that steps to the next picture.
    static var imageNext: String { NSLocalizedString("mobile-image-next", comment: "") }
    /// Both apps, the image viewer: the accessibility action (and button) that steps to the previous picture.
    static var imagePrevious: String { NSLocalizedString("mobile-image-previous", comment: "") }
    /// Both apps, the image viewer: shares the picture through the system's share sheet (to save it to Photos or Files).
    static var imageSave: String { NSLocalizedString("mobile-image-save", comment: "") }
    /// Both apps, the image viewer: copies the picture to the clipboard.
    static var imageCopy: String { NSLocalizedString("mobile-image-copy", comment: "") }
    /// Both apps, the file name a shared picture gets: the document's name ($name, without .pdf) and the picture's number ($n).
    static func imageFileName(_ name: String, _ n: String) -> String {
        String(format: NSLocalizedString("mobile-image-file-name", comment: ""), locale: locale, name, n)
    }
    /// Both apps, the image viewer: said for a moment once the picture is copied.
    static var imageCopied: String { NSLocalizedString("mobile-image-copied", comment: "") }
    /// Both apps, the image viewer: said when the picture couldn't be saved or shared.
    static var imageSaveFailed: String { NSLocalizedString("mobile-image-save-failed", comment: "") }
    /// Both apps, a 3D model's box on a page: the small pill on it (the letters on it, as short as can be).
    static var scene3dBadge: String { NSLocalizedString("mobile-scene3d-badge", comment: "") }
    /// Both apps, a 3D model's box: its action (TalkBack and VoiceOver) and button, opening the model to turn it.
    static var scene3dOpen: String { NSLocalizedString("mobile-scene3d-open", comment: "") }
    /// Both apps: TalkBack's and VoiceOver's name for the open model.
    static var scene3dModel: String { NSLocalizedString("mobile-scene3d-model", comment: "") }
    /// Both apps, over the model's picture while the model is read, when that takes a moment.
    static var scene3dLoading: String { NSLocalizedString("mobile-scene3d-loading", comment: "") }
    /// Both apps, over a model that couldn't be read (its picture stays).
    static var scene3dError: String { NSLocalizedString("mobile-scene3d-error", comment: "") }
    /// Both apps, the 3D toolbar: puts the camera back where the file has it.
    static var scene3dReset: String { NSLocalizedString("mobile-scene3d-reset", comment: "") }
    /// Both apps, the 3D toolbar: the model's named views.
    static var scene3dViews: String { NSLocalizedString("mobile-scene3d-views", comment: "") }
    /// Both apps, the Views list: the view the file opens with.
    static var scene3dDefaultView: String { NSLocalizedString("mobile-scene3d-default-view", comment: "") }
    /// Both apps, the 3D toolbar: how the model is drawn (Solid, Wireframe…).
    static var scene3dRenderMode: String { NSLocalizedString("mobile-scene3d-render-mode", comment: "") }
    /// Both apps, the 3D toolbar: the lights on the model.
    static var scene3dLighting: String { NSLocalizedString("mobile-scene3d-lighting", comment: "") }
    /// Both apps, the 3D toolbar: the model's parts, each with its eye.
    static var scene3dParts: String { NSLocalizedString("mobile-scene3d-parts", comment: "") }
    /// Both apps, the Parts list: a part's eye, which hides it; $name is the part's name from the file.
    static func scene3dHidePart(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-scene3d-hide-part", comment: ""), locale: locale, name)
    }
    /// Both apps, the Parts list: a hidden part's eye, which shows it again.
    static func scene3dShowPart(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-scene3d-show-part", comment: ""), locale: locale, name)
    }
    /// Both apps, the Parts list: shows every part again.
    static var scene3dShowAll: String { NSLocalizedString("mobile-scene3d-show-all", comment: "") }
    /// Both apps, the 3D toolbar: a plane cutting through the model to see inside.
    static var scene3dSection: String { NSLocalizedString("mobile-scene3d-section", comment: "") }
    /// Both apps, the 3D toolbar: the model fills the screen.
    static var scene3dExpand: String { NSLocalizedString("mobile-scene3d-expand", comment: "") }
    /// Both apps, the 3D toolbar while the model fills the screen: back to its place on the page.
    static var scene3dRestore: String { NSLocalizedString("mobile-scene3d-restore", comment: "") }
    /// Both apps, the Render mode list (one at a time): lit surfaces.
    static var scene3dSolid: String { NSLocalizedString("mobile-scene3d-solid", comment: "") }
    /// Both apps, render mode: lit surfaces with every edge drawn over them.
    static var scene3dSolidWireframe: String { NSLocalizedString("mobile-scene3d-solid-wireframe", comment: "") }
    /// Both apps, render mode: lit surfaces with only their outlines drawn.
    static var scene3dSolidOutline: String { NSLocalizedString("mobile-scene3d-solid-outline", comment: "") }
    /// Both apps, render mode: see-through surfaces.
    static var scene3dTransparent: String { NSLocalizedString("mobile-scene3d-transparent", comment: "") }
    /// Both apps, render mode: see-through surfaces with every edge drawn over them.
    static var scene3dTransparentWireframe: String { NSLocalizedString("mobile-scene3d-transparent-wireframe", comment: "") }
    /// Both apps, render mode: flat surfaces with outlines, as a drawing.
    static var scene3dIllustration: String { NSLocalizedString("mobile-scene3d-illustration", comment: "") }
    /// Both apps, render mode: lit surfaces with outlines.
    static var scene3dShadedIllustration: String { NSLocalizedString("mobile-scene3d-shaded-illustration", comment: "") }
    /// Both apps, render mode: edges only.
    static var scene3dWireframe: String { NSLocalizedString("mobile-scene3d-wireframe", comment: "") }
    /// Both apps, render mode: edges only, coloured by the lights.
    static var scene3dShadedWireframe: String { NSLocalizedString("mobile-scene3d-shaded-wireframe", comment: "") }
    /// Both apps, render mode: edges only, those behind surfaces hidden.
    static var scene3dHiddenWireframe: String { NSLocalizedString("mobile-scene3d-hidden-wireframe", comment: "") }
    /// Both apps, render mode: the model's points only.
    static var scene3dVertices: String { NSLocalizedString("mobile-scene3d-vertices", comment: "") }
    /// Both apps, render mode: the model's points only, coloured by the lights.
    static var scene3dShadedVertices: String { NSLocalizedString("mobile-scene3d-shaded-vertices", comment: "") }
    /// Both apps, render mode: each part as the box around it.
    static var scene3dBoundingBox: String { NSLocalizedString("mobile-scene3d-bounding-box", comment: "") }
    /// Both apps, render mode: each part as a see-through box around it.
    static var scene3dTransparentBoundingBox: String { NSLocalizedString("mobile-scene3d-transparent-bounding-box", comment: "") }
    /// Both apps, render mode: each part as a see-through box around it, its edges drawn.
    static var scene3dTransparentBoundingBoxOutline: String { NSLocalizedString("mobile-scene3d-transparent-bounding-box-outline", comment: "") }
    /// Both apps, the Lighting list (one at a time): the lights the model's file brings.
    static var scene3dLightArtwork: String { NSLocalizedString("mobile-scene3d-light-artwork", comment: "") }
    /// Both apps, lighting: the lights CAD programs use (CAD stays as it is).
    static var scene3dLightCad: String { NSLocalizedString("mobile-scene3d-light-cad", comment: "") }
    /// Both apps, lighting: plain white lights.
    static var scene3dLightWhite: String { NSLocalizedString("mobile-scene3d-light-white", comment: "") }
    /// Both apps, lighting: bright daylight.
    static var scene3dLightDay: String { NSLocalizedString("mobile-scene3d-light-day", comment: "") }
    /// Both apps, lighting: warm and cool night lights.
    static var scene3dLightNight: String { NSLocalizedString("mobile-scene3d-light-night", comment: "") }
    /// Both apps, lighting: strong lights with sharp contrast.
    static var scene3dLightHard: String { NSLocalizedString("mobile-scene3d-light-hard", comment: "") }
    /// Both apps, lighting: red, green and blue lights.
    static var scene3dLightPrimary: String { NSLocalizedString("mobile-scene3d-light-primary", comment: "") }
    /// Both apps, lighting: blue lights.
    static var scene3dLightBlue: String { NSLocalizedString("mobile-scene3d-light-blue", comment: "") }
    /// Both apps, lighting: red lights.
    static var scene3dLightRed: String { NSLocalizedString("mobile-scene3d-light-red", comment: "") }
    /// Both apps, lighting: lights from the six sides of a cube.
    static var scene3dLightCube: String { NSLocalizedString("mobile-scene3d-light-cube", comment: "") }
    /// Both apps, lighting: one light from where the viewer is, as a lamp on the head.
    static var scene3dLightHeadlamp: String { NSLocalizedString("mobile-scene3d-light-headlamp", comment: "") }
    /// Both apps, lighting: no lights, plain colours.
    static var scene3dLightNone: String { NSLocalizedString("mobile-scene3d-light-none", comment: "") }
    /// Both apps, the Cross-section sheet, a choice beside X, Y and Z: no cut.
    static var scene3dSectionOff: String { NSLocalizedString("mobile-scene3d-section-off", comment: "") }
    /// Both apps, the Cross-section sheet: the axis the plane cuts across (the letters as in maths).
    static var scene3dAxisX: String { NSLocalizedString("mobile-scene3d-axis-x", comment: "") }
    /// Both apps, the Cross-section sheet: the Y axis.
    static var scene3dAxisY: String { NSLocalizedString("mobile-scene3d-axis-y", comment: "") }
    /// Both apps, the Cross-section sheet: the Z axis.
    static var scene3dAxisZ: String { NSLocalizedString("mobile-scene3d-axis-z", comment: "") }
    /// Both apps, the Cross-section sheet: the slider that moves the plane through the model.
    static var scene3dSectionPosition: String { NSLocalizedString("mobile-scene3d-section-position", comment: "") }
    /// Both apps, the Views list: a view the file gives no name; $n is its number.
    static func scene3dViewN(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-scene3d-view-n", comment: ""), locale: locale, n)
    }
    /// Both apps, the Parts list: a part the file gives no name; $n is its number.
    static func scene3dPartN(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-scene3d-part-n", comment: ""), locale: locale, n)
    }
    /// Both apps: the tab beside Contents in the pages sheet listing the document's notes (sticky notes, and highlights with a comment), and its heading.
    static var notes: String { NSLocalizedString("mobile-notes", comment: "") }
    /// Both apps, the reader's menu (a switch): notes' markers on the pages, on or off; highlights stay.
    static var showNotes: String { NSLocalizedString("mobile-show-notes", comment: "") }
    /// Both apps: the Notes tab's search field, its placeholder.
    static var searchNotes: String { NSLocalizedString("mobile-search-notes", comment: "") }
    /// Both apps: the Notes tab of a document without notes.
    static var notesEmpty: String { NSLocalizedString("mobile-notes-empty", comment: "") }
    /// Both apps: the Notes tab when its search matches none; $query is what was typed.
    static func notesNoMatch(_ query: String) -> String {
        String(format: NSLocalizedString("mobile-notes-no-match", comment: ""), locale: locale, query)
    }
    /// Both apps: under a note in the Notes tab and its bubble: how many replies (from other apps) it has.
    static func noteReplies(_ count: Int) -> String {
        String(format: NSLocalizedString("mobile-note-replies", comment: ""), locale: locale, count)
    }
    /// Both apps: a note's marker on the page, as VoiceOver and TalkBack name it; $text is its first words.
    static func noteMarker(_ text: String) -> String {
        String(format: NSLocalizedString("mobile-note-marker", comment: ""), locale: locale, text)
    }
    /// Both apps: a highlight's comment marker, as VoiceOver and TalkBack name it; $quote is the highlighted words, $text the comment's first words.
    static func commentMarker(_ quote: String, _ text: String) -> String {
        String(format: NSLocalizedString("mobile-comment-marker", comment: ""), locale: locale, quote, text)
    }
    /// Both apps, the reader's More menu: makes a smaller copy of the PDF (as the desktop's reduce-file-size).
    static var reduceFileSize: String { NSLocalizedString("mobile-reduce-file-size", comment: "") }
    /// Both apps, the Reduce file size sheet's title.
    static var reduceTitle: String { NSLocalizedString("mobile-reduce-title", comment: "") }
    /// Both apps, the Reduce file size sheet: a compression level (one word each, as the desktop's).
    static var reduceLossless: String { NSLocalizedString("mobile-reduce-lossless", comment: "") }
    /// Both apps, the Reduce file size sheet: a compression level.
    static var reduceBalanced: String { NSLocalizedString("mobile-reduce-balanced", comment: "") }
    /// Both apps, the Reduce file size sheet: a compression level.
    static var reduceSmallest: String { NSLocalizedString("mobile-reduce-smallest", comment: "") }
    /// Both apps, the Reduce file size sheet: the levels' group, as VoiceOver and TalkBack name it.
    static var reduceCompression: String { NSLocalizedString("mobile-reduce-compression", comment: "") }
    /// Both apps, the Reduce file size sheet: what Lossless does.
    static var reduceLosslessAbout: String { NSLocalizedString("mobile-reduce-lossless-about", comment: "") }
    /// Both apps, the Reduce file size sheet: what Balanced does.
    static var reduceBalancedAbout: String { NSLocalizedString("mobile-reduce-balanced-about", comment: "") }
    /// Both apps, the Reduce file size sheet: what Smallest does.
    static var reduceSmallestAbout: String { NSLocalizedString("mobile-reduce-smallest-about", comment: "") }
    /// Both apps, the Reduce file size sheet: while the smaller copy is made.
    static var reduceWorking: String { NSLocalizedString("mobile-reduce-working", comment: "") }
    /// Both apps, the Reduce file size sheet: the copy couldn't be made; $error is the core's reason.
    static func reduceCant(_ error: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-cant", comment: ""), locale: locale, error)
    }
    /// Both apps, the Reduce file size sheet: $size is the file's size (12.5 MB); nothing is offered to save.
    static func reduceNoSmaller(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-no-smaller", comment: ""), locale: locale, size)
    }
    /// Both apps, the Reduce file size sheet: $before and $after are sizes, $percent a number: "12.5 MB → 3.1 MB, 75% smaller".
    static func reduceSmaller(_ before: String, _ after: String, _ percent: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-smaller", comment: ""), locale: locale, before, after, percent)
    }
    /// Both apps, the Reduce file size sheet: the fourth choice beside the levels, a copy made to fit under a size (as the desktop's reduce-target).
    static var reduceTarget: String { NSLocalizedString("mobile-reduce-target", comment: "") }
    /// Both apps, the Reduce file size sheet: what Target size does.
    static var reduceTargetAbout: String { NSLocalizedString("mobile-reduce-target-about", comment: "") }
    /// Both apps, the Reduce file size sheet: the sizes to fit under and the field for another, as VoiceOver and TalkBack name them.
    static var reduceTargetSizes: String { NSLocalizedString("mobile-reduce-target-sizes", comment: "") }
    /// Both apps, the Reduce file size sheet: the field for another size to fit under; a number alone is in MB.
    static var reduceTargetOther: String { NSLocalizedString("mobile-reduce-target-other", comment: "") }
    /// Both apps, the Reduce file size sheet: under that field while what's typed isn't a size; the units as mobile-reduce-size-mb and -kb show them.
    static var reduceTargetInvalid: String { NSLocalizedString("mobile-reduce-target-invalid", comment: "") }
    /// Both apps, the Reduce file size sheet: $before and $after are sizes, $percent a number, $target the size picked: "12.5 MB → 1.9 MB, 85% smaller, under 2 MB".
    static func reduceTargetMet(_ before: String, _ after: String, _ percent: String, _ target: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-target-met", comment: ""), locale: locale, before, after, percent, target)
    }
    /// Both apps, the Reduce file size sheet: the file already fits, so nothing is offered to save; $size is its size, $target the size picked.
    static func reduceTargetAlready(_ size: String, _ target: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-target-already", comment: ""), locale: locale, size, target)
    }
    /// Both apps, the Reduce file size sheet: nothing readable fits; $after is the smallest readable copy's size, $target the size picked.
    static func reduceTargetMissed(_ after: String, _ target: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-target-missed", comment: ""), locale: locale, after, target)
    }
    /// Both apps, the Reduce file size sheet: said when the document is digitally signed.
    static var reduceSigned: String { NSLocalizedString("mobile-reduce-signed", comment: "") }
    /// Both apps, the Reduce file size sheet: said when the document has unsaved edits.
    static var reduceUnsavedKept: String { NSLocalizedString("mobile-reduce-unsaved-kept", comment: "") }
    /// Both apps, the Reduce file size sheet's button: saves the smaller copy where the person picks, beside the original to start with.
    static var reduceSaveCopy: String { NSLocalizedString("mobile-reduce-save-copy", comment: "") }
    /// Both apps: the smaller copy's suggested name; $name is the document's name.
    static func reduceFileName(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-file-name", comment: ""), locale: locale, name)
    }
    /// Both apps, the Reduce file size sheet: puts the smaller copy in the original file's place (asks first).
    static var reduceReplace: String { NSLocalizedString("mobile-reduce-replace", comment: "") }
    /// Both apps: asked before the smaller copy replaces the original; $name is the document's name.
    static func reduceReplaceQuestion(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-replace-question", comment: ""), locale: locale, name)
    }
    /// Both apps: the question's button that replaces the original; $name is the document's name.
    static func reduceReplaceButton(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-replace-button", comment: ""), locale: locale, name)
    }
    /// Both apps, the Reduce file size sheet: a size in binary megabytes (as the desktop's size-mb); $size is a number already formatted for the language.
    static func reduceSizeMb(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-size-mb", comment: ""), locale: locale, size)
    }
    /// Both apps, the Reduce file size sheet: a size in binary kilobytes (as the desktop's size-kb).
    static func reduceSizeKb(_ size: String) -> String {
        String(format: NSLocalizedString("mobile-reduce-size-kb", comment: ""), locale: locale, size)
    }
    /// Both apps, a video or sound on a page: its play button, and TalkBack's and VoiceOver's name for the badge over it.
    static var mediaPlay: String { NSLocalizedString("mobile-media-play", comment: "") }
    /// Both apps, a video or sound playing: its pause button.
    static var mediaPause: String { NSLocalizedString("mobile-media-pause", comment: "") }
    /// Both apps — replay button on an ended embedded sound or video.
    static var mediaPlayAgain: String { NSLocalizedString("mobile-media-play-again", comment: "") }
    /// Both apps, a video or sound playing: turns its sound off.
    static var mediaMute: String { NSLocalizedString("mobile-media-mute", comment: "") }
    /// Both apps, a video or sound playing: turns its sound back on.
    static var mediaUnmute: String { NSLocalizedString("mobile-media-unmute", comment: "") }
    /// Both apps, a video playing: shows it on the whole screen.
    static var mediaFullscreen: String { NSLocalizedString("mobile-media-fullscreen", comment: "") }
    /// Both apps, a video on the whole screen: back to the page.
    static var mediaExitFullscreen: String { NSLocalizedString("mobile-media-exit-fullscreen", comment: "") }
    /// Both apps, a video or sound playing: stops it and closes its controls.
    static var mediaClose: String { NSLocalizedString("mobile-media-close", comment: "") }
    /// Both apps: a video on a page, as TalkBack and VoiceOver name it (before its title, if it has one).
    static var mediaVideo: String { NSLocalizedString("mobile-media-video", comment: "") }
    /// Both apps: a sound on a page, as TalkBack and VoiceOver name it (before its title, if it has one).
    static var mediaAudio: String { NSLocalizedString("mobile-media-audio", comment: "") }
    /// Both apps: saves a video or sound kept in the document as a file of its own (the share sheet follows).
    static var mediaShare: String { NSLocalizedString("mobile-media-share", comment: "") }
    /// Both apps, the error pill: a video or sound on a page couldn't be played.
    static var mediaUnsupported: String { NSLocalizedString("mobile-media-unsupported", comment: "") }
    /// Both apps, the error pill, under mobile-media-unsupported: why.
    static var mediaUnsupportedDetail: String { NSLocalizedString("mobile-media-unsupported-detail", comment: "") }
    /// Both apps, the error pill: the page's media is Flash.
    static var mediaFlash: String { NSLocalizedString("mobile-media-flash", comment: "") }
    /// Both apps: asked before a video or sound the document links to on the web is opened in the browser.
    static var mediaExternalTitle: String { NSLocalizedString("mobile-media-external-title", comment: "") }
    /// Both apps, under mobile-media-external-title; $host is the web address's host (example.com).
    static func mediaExternalBody(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-media-external-body", comment: ""), locale: locale, host)
    }
    /// Both apps, that question's button: opens the link in the browser.
    static var mediaExternalOpen: String { NSLocalizedString("mobile-media-external-open", comment: "") }
    /// Both apps, the error pill: the page's video or sound is a file the document only names, not one it keeps.
    static var mediaExternalFile: String { NSLocalizedString("mobile-media-external-file", comment: "") }
    /// Both apps, Settings ▸ General, a switch: whether documents’ scripts (PDF JavaScript in forms) run.
    static var scriptsSetting: String { NSLocalizedString("mobile-scripts-setting", comment: "") }
    /// Both apps, under that switch.
    static var scriptsSettingAbout: String { NSLocalizedString("mobile-scripts-setting-about", comment: "") }
    /// Both apps, Settings ▸ Sounds, a switch shown while sounds are on: a beep when a document’s script asks for one (app.beep).
    static var soundsBeep: String { NSLocalizedString("mobile-sounds-beep", comment: "") }
    /// Both apps, under that switch.
    static var soundsBeepAbout: String { NSLocalizedString("mobile-sounds-beep-about", comment: "") }
    /// Both apps, neutral notice under the top bar: the document has scripts and the setting is off.
    static var scriptsOffNotice: String { NSLocalizedString("mobile-scripts-off-notice", comment: "") }
    /// Both apps, neutral notice under the top bar: the document’s scripts were stopped (Stop scripts, or paused).
    static var scriptsStoppedNotice: String { NSLocalizedString("mobile-scripts-stopped-notice", comment: "") }
    /// Both apps, neutral notice under the top bar: a script ran too long or used too much memory, so the document’s scripts ended.
    static var scriptsFailedNotice: String { NSLocalizedString("mobile-scripts-failed-notice", comment: "") }
    /// Both apps, the notices’ button: run this document’s scripts.
    static var scriptsTurnOn: String { NSLocalizedString("mobile-scripts-turn-on", comment: "") }
    /// Both apps, a script’s dialog (app.alert): its title, naming the document; never a title the script chose.
    static func scriptAlertTitle(_ file: String) -> String {
        String(format: NSLocalizedString("mobile-script-alert-title", comment: ""), locale: locale, file)
    }
    /// Both apps, a script’s dialog (app.response): its title, naming the document; never a title the script chose.
    static func scriptResponseTitle(_ file: String) -> String {
        String(format: NSLocalizedString("mobile-script-response-title", comment: ""), locale: locale, file)
    }
    /// Both apps, a script’s dialog, under its title: whose dialog this is, and whose it is not; $app is the app’s name.
    static func scriptFromDocument(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-script-from-document", comment: ""), locale: locale, app)
    }
    /// Both apps, a script’s dialog (app.response), under a masked answer field: where the answer goes.
    static func scriptPasswordHint(_ app: String) -> String {
        String(format: NSLocalizedString("mobile-script-password-hint", comment: ""), locale: locale, app)
    }
    /// Both apps, a script’s dialog: the button that goes on (OK, or Yes).
    static var scriptContinue: String { NSLocalizedString("mobile-script-continue", comment: "") }
    /// Both apps, a script’s yes-or-no dialog: the button that doesn’t (No).
    static var scriptDontContinue: String { NSLocalizedString("mobile-script-dont-continue", comment: "") }
    /// Both apps, a script’s dialog, at its foot: stop this document’s scripts until they’re turned on again.
    static var scriptsStop: String { NSLocalizedString("mobile-scripts-stop", comment: "") }
    /// Both apps, a script’s question (app.response): the answer field’s label.
    static var scriptAnswer: String { NSLocalizedString("mobile-script-answer", comment: "") }
    /// Both apps, neutral pill that stays: a document’s scripts opened dialogs too fast, so they were paused.
    static var scriptsPaused: String { NSLocalizedString("mobile-scripts-paused", comment: "") }
    /// Both apps, that pill’s button: run them again.
    static var scriptsResume: String { NSLocalizedString("mobile-scripts-resume", comment: "") }
    /// Both apps, confirmation dialog’s title: a document’s script asked to open a link; $host is its address.
    static func scriptLinkTitle(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-script-link-title", comment: ""), locale: locale, host)
    }
    /// Both apps, under that title; $link is the link as it will open.
    static func scriptLinkAbout(_ link: String) -> String {
        String(format: NSLocalizedString("mobile-script-link-about", comment: ""), locale: locale, link)
    }
    /// Both apps, under that title, when the address carries what's typed in the form; $fields names those fields, $host is where it would go.
    static func scriptLinkLeakWarning(_ fields: String, _ host: String) -> String {
        String(format: NSLocalizedString("mobile-script-link-leak-warning", comment: ""), locale: locale, fields, host)
    }
    /// Both apps, that dialog’s button: opens the link.
    static var scriptOpenLink: String { NSLocalizedString("mobile-script-open-link", comment: "") }
    /// Both apps, neutral pill: an action asked to open something that isn’t a web or email link.
    static var scriptLinkRefused: String { NSLocalizedString("mobile-script-link-refused", comment: "") }
    /// Both apps, confirmation dialog’s title: a document’s script asked to reset the form.
    static var scriptResetTitle: String { NSLocalizedString("mobile-script-reset-title", comment: "") }
    /// Both apps, under that title.
    static var scriptResetAbout: String { NSLocalizedString("mobile-script-reset-about", comment: "") }
    /// Both apps, that dialog’s button.
    static var scriptReset: String { NSLocalizedString("mobile-script-reset", comment: "") }
    /// Both apps, neutral pill: a script asked to send the form to a server; $host is where, $app the app’s name. Both apps, neutral pill: an action asked to open another file or app (a Launch action).
    static var scriptLaunchRefused: String { NSLocalizedString("mobile-script-launch-refused", comment: "") }
    /// Both apps, neutral pill: a submit no click asked for; $host is where, shown as the resolver sees it.
    static func actionSubmitAutoRefused(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-action-submit-auto-refused", comment: ""), locale: locale, host)
    }
    /// Both apps, neutral pill: a submit to a plain http address; $host is where.
    static func actionSubmitHttpRefused(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-action-submit-http-refused", comment: ""), locale: locale, host)
    }
    /// Both apps, neutral pill: a submit to a local or private address; $host is where.
    static func actionSubmitPrivateRefused(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-action-submit-private-refused", comment: ""), locale: locale, host)
    }
    /// Both apps, neutral pill: a submit to anything that isn’t a valid http(s) address.
    static var actionSubmitSchemeRefused: String { NSLocalizedString("mobile-action-submit-scheme-refused", comment: "") }
    /// Both apps, confirmation dialog’s title: a person clicked to send the form; $host is where.
    static func submitTitle(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-submit-title", comment: ""), locale: locale, host)
    }
    /// Both apps, under that title; $url is the whole destination, never shortened.
    static func submitAbout(_ url: String) -> String {
        String(format: NSLocalizedString("mobile-submit-about", comment: ""), locale: locale, url)
    }
    /// Both apps, above the fields that will be sent; $format is the data format.
    static func submitFieldsHeading(_ format: String) -> String {
        String(format: NSLocalizedString("mobile-submit-fields-heading", comment: ""), locale: locale, format)
    }
    /// Both apps, under that heading when the form has no filled fields.
    static var submitFieldsEmpty: String { NSLocalizedString("mobile-submit-fields-empty", comment: "") }
    /// Both apps, above what is sent when the whole document goes.
    static var submitWholeHeading: String { NSLocalizedString("mobile-submit-whole-heading", comment: "") }
    /// Both apps, under that heading: the whole document is sent as a PDF.
    static var submitWholePdf: String { NSLocalizedString("mobile-submit-whole-pdf", comment: "") }
    /// Both apps, the form data format.
    static var submitFormatHtml: String { NSLocalizedString("mobile-submit-format-html", comment: "") }
    /// Both apps, the form data format.
    static var submitFormatFdf: String { NSLocalizedString("mobile-submit-format-fdf", comment: "") }
    /// Both apps, the form data format.
    static var submitFormatXfdf: String { NSLocalizedString("mobile-submit-format-xfdf", comment: "") }
    /// Both apps, that dialog’s button.
    static var submitSend: String { NSLocalizedString("mobile-submit-send", comment: "") }
    /// Both apps, status pill while the request is in flight; $host is where.
    static func submitSending(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-submit-sending", comment: ""), locale: locale, host)
    }
    /// Both apps, status pill: the server accepted the form; $status is the HTTP status.
    static func submitSent(_ host: String, _ status: Int) -> String {
        String(format: NSLocalizedString("mobile-submit-sent", comment: ""), locale: locale, host, status)
    }
    /// Both apps, status pill: the server answered with an error; $status is the HTTP status.
    static func submitHttpError(_ host: String, _ status: Int) -> String {
        String(format: NSLocalizedString("mobile-submit-http-error", comment: ""), locale: locale, host, status)
    }
    /// Both apps, status pill: no connection was made.
    static func submitNetworkError(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-submit-network-error", comment: ""), locale: locale, host)
    }
    /// Both apps, status pill: the destination resolves to a local or private address.
    static func submitPrivateError(_ host: String) -> String {
        String(format: NSLocalizedString("mobile-submit-private-error", comment: ""), locale: locale, host)
    }
    /// Both apps, under a form field, in the danger colour: its scripts refused what was typed and said nothing about why; Cancel puts the field back as it was.
    static var fieldInvalid: String { NSLocalizedString("mobile-field-invalid", comment: "") }
    /// Both apps, the layers panel's title and its button.
    static var layers: String { NSLocalizedString("mobile-layers", comment: "") }
    /// Both apps, the button that puts every layer back as the document has it.
    static var layersReset: String { NSLocalizedString("mobile-layers-reset", comment: "") }
    /// Both apps, a layer's switch, and its accessible name when it's off.
    static func layerShow(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-layer-show", comment: ""), locale: locale, name)
    }
    /// Both apps, a layer's switch when it's on: what pressing it does.
    static func layerHide(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-layer-hide", comment: ""), locale: locale, name)
    }
    /// Both apps, a locked layer's state, in place of its switch.
    static var layerLocked: String { NSLocalizedString("mobile-layer-locked", comment: "") }
    /// Both apps, the name of a layer the document doesn't name: $n is its place among the layers, from 1.
    static func layerUnnamed(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-layer-unnamed", comment: ""), locale: locale, n)
    }
    /// Both apps, a radio-button layer's hint: its group shows one at a time.
    static var layerRadioGroup: String { NSLocalizedString("mobile-layer-radio-group", comment: "") }
    /// Both apps, the button that shows the document full screen, one page at a time.
    static var present: String { NSLocalizedString("mobile-present", comment: "") }
    /// Both apps, the button that leaves presentation.
    static var exitPresentation: String { NSLocalizedString("mobile-exit-presentation", comment: "") }
    /// Both apps, the button that goes to the page before.
    static var previousSlide: String { NSLocalizedString("mobile-previous-slide", comment: "") }
    /// Both apps, the button that goes to the next page.
    static var nextSlide: String { NSLocalizedString("mobile-next-slide", comment: "") }
    /// Both apps, the button that stops the page's automatic advance (/Dur).
    static var pauseAutoAdvance: String { NSLocalizedString("mobile-pause-auto-advance", comment: "") }
    /// Both apps, the same button once automatic advance is paused.
    static var resumeAutoAdvance: String { NSLocalizedString("mobile-resume-auto-advance", comment: "") }
    /// Both apps, a notice over the first presentation of a document.
    static var fullscreenNotice: String { NSLocalizedString("mobile-fullscreen-notice", comment: "") }
    /// Both apps, the file picker's title for a document link matched by name; $name is its file name.
    static func gotorSandboxedTitle(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-gotor-sandboxed-title", comment: ""), locale: locale, name)
    }
    /// Both apps, why the picker opens.
    static var gotorSandboxedBody: String { NSLocalizedString("mobile-gotor-sandboxed-body", comment: "") }
    /// Both apps, the picker's button.
    static var gotorSandboxedPick: String { NSLocalizedString("mobile-gotor-sandboxed-pick", comment: "") }
    /// Both apps, a pill: a document link's name is refused.
    static func gotorBlocked(_ name: String) -> String {
        String(format: NSLocalizedString("mobile-gotor-blocked", comment: ""), locale: locale, name)
    }
    /// Both apps, Settings ▸ General, section heading grouping document scripts, embedded audio/video, and 3D models.
    static var settingsActiveContent: String { NSLocalizedString("mobile-settings-active-content", comment: "") }
    /// Both apps, Settings ▸ General ▸ Active content, a switch: whether embedded audio and video play.
    static var settingsMedia: String { NSLocalizedString("mobile-settings-media", comment: "") }
    /// Both apps, under that switch.
    static var settingsMediaAbout: String { NSLocalizedString("mobile-settings-media-about", comment: "") }
    /// Both apps, Settings ▸ General ▸ Active content, a switch: whether embedded interactive 3D models open.
    static var settings3d: String { NSLocalizedString("mobile-settings-3d", comment: "") }
    /// Both apps, under that switch.
    static var settings3dAbout: String { NSLocalizedString("mobile-settings-3d-about", comment: "") }
    /// Both apps, a tablet reader's tab strip: as Android's keyboard shortcuts list heads its group, and as a screen reader names it on the iPad.
    static var tabs: String { NSLocalizedString("mobile-tabs", comment: "") }
    /// All apps, the + at the end of the tab strip (on the phones' side a tablet reader's, which opens a document in a new tab; Ctrl+T, ⌘T in the iPad's View menu); on the desktop also the File menu item, and the title of the new tab until a document opens in it.
    static var newTab: String { NSLocalizedString("mobile-new-tab", comment: "") }
    /// Both apps, a tablet reader's tab menu and the × on the active tab (Ctrl+W, ⌘W in the iPad's View menu).
    static var closeTab: String { NSLocalizedString("mobile-close-tab", comment: "") }
    /// Both apps, a tablet reader's tab menu: closes every tab but this one, asking about each with unsaved changes.
    static var closeOtherTabs: String { NSLocalizedString("mobile-close-other-tabs", comment: "") }
    /// Both apps, a tablet reader's tab menu, and its speaker: silences that tab's video or sound.
    static var muteTab: String { NSLocalizedString("mobile-mute-tab", comment: "") }
    /// Both apps, a tablet reader's tab menu, and its speaker: turns that tab's sound back on.
    static var unmuteTab: String { NSLocalizedString("mobile-unmute-tab", comment: "") }
    /// Both apps, the button at the end of a tablet reader's tab strip when the tabs don't fit: lists every tab.
    static var allTabs: String { NSLocalizedString("mobile-all-tabs", comment: "") }
    /// Both apps, touch and hold the + of a tablet reader's tab strip: the tabs closed lately.
    static var recentlyClosed: String { NSLocalizedString("mobile-recently-closed", comment: "") }
    /// Both apps, Android's keyboard shortcuts list and the iPad's View menu: opens the tab closed last again (Ctrl+Shift+T, ⇧⌘T).
    static var reopenClosedTab: String { NSLocalizedString("mobile-reopen-closed-tab", comment: "") }
    /// Both apps, Android's keyboard shortcuts list and the iPad's View menu (Ctrl+Tab, ⇧⌘] and ⌃Tab).
    static var showNextTab: String { NSLocalizedString("mobile-show-next-tab", comment: "") }
    /// Both apps, Android's keyboard shortcuts list and the iPad's View menu (Ctrl+Shift+Tab, ⇧⌘[ and ⌃⇧Tab).
    static var showPreviousTab: String { NSLocalizedString("mobile-show-previous-tab", comment: "") }
    /// Both apps, Android's keyboard shortcuts list and the iPad's View menu: Ctrl+1 to Ctrl+8, ⌘1 to ⌘8; $n is the tab's place.
    static func showTabN(_ n: String) -> String {
        String(format: NSLocalizedString("mobile-show-tab-n", comment: ""), locale: locale, n)
    }
    /// Both apps, Android's keyboard shortcuts list and the iPad's View menu (Ctrl+9, ⌘9).
    static var showLastTab: String { NSLocalizedString("mobile-show-last-tab", comment: "") }
    /// Both apps, a tablet reader's tab, to a screen reader: its place in the strip.
    static func tabOf(_ current: Int, _ count: Int) -> String {
        String(format: NSLocalizedString("mobile-tab-of", comment: ""), locale: locale, current, count)
    }
    /// Both apps, a tablet reader's tab, to a screen reader: its video or sound is playing.
    static var tabPlaying: String { NSLocalizedString("mobile-tab-playing", comment: "") }
    /// Both apps, a tablet reader's tab, to a screen reader: its sound is off.
    static var tabMuted: String { NSLocalizedString("mobile-tab-muted", comment: "") }
    /// All apps, the what's-new view or menu item's title.
    static var whatsNew: String { NSLocalizedString("whats-new", comment: "") }
    /// All apps, the heading over the changes in a version; $version is the version ("0.2.0").
    static func whatsNewIn(_ version: String) -> String {
        String(format: NSLocalizedString("whats-new-in", comment: ""), locale: locale, version)
    }
    /// All apps, the notice after updating to a new version; $version is the version now running.
    static func nowUsing(_ version: String) -> String {
        String(format: NSLocalizedString("now-using", comment: ""), locale: locale, version)
    }
    /// All apps, the button or menu item that opens what's new.
    static var seeWhatsNew: String { NSLocalizedString("see-whats-new", comment: "") }
    /// All apps: page margins choice.
    static var sizeModeMargins: String { NSLocalizedString("size-mode-margins", comment: "") }
    /// All apps: a monospaced typeface (one short word).
    static var hfFontMono: String { NSLocalizedString("hf-font-mono", comment: "") }
    /// All apps, tab layout and groups.
    static var switchVerticalTabs: String { NSLocalizedString("switch-vertical-tabs", comment: "") }
    /// All apps, tab layout and groups.
    static var switchHorizontalTabs: String { NSLocalizedString("switch-horizontal-tabs", comment: "") }
    /// All apps, tab layout and groups.
    static var collapseTabRail: String { NSLocalizedString("collapse-tab-rail", comment: "") }
    /// All apps, tab layout and groups.
    static var expandTabRail: String { NSLocalizedString("expand-tab-rail", comment: "") }
    /// All apps, tab layout and groups.
    static var tabsOnTop: String { NSLocalizedString("tabs-on-top", comment: "") }
    /// All apps, tab layout and groups.
    static var tabsOnSide: String { NSLocalizedString("tabs-on-side", comment: "") }
    /// All apps, tab layout and groups.
    static var tabPosition: String { NSLocalizedString("tab-position", comment: "") }
    /// All apps, tab layout and groups.
    static var newTabGroup: String { NSLocalizedString("new-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var addNewTabGroup: String { NSLocalizedString("add-new-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var addToGroup: String { NSLocalizedString("add-to-group", comment: "") }
    /// All apps, tab layout and groups.
    static var removeFromGroup: String { NSLocalizedString("remove-from-group", comment: "") }
    /// All apps, tab layout and groups.
    static var collapseTabGroup: String { NSLocalizedString("collapse-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var expandTabGroup: String { NSLocalizedString("expand-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var renameTabGroup: String { NSLocalizedString("rename-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var changeGroupColor: String { NSLocalizedString("change-group-color", comment: "") }
    /// All apps, tab layout and groups.
    static var ungroupTabs: String { NSLocalizedString("ungroup-tabs", comment: "") }
    /// All apps, tab layout and groups.
    static var closeTabGroup: String { NSLocalizedString("close-tab-group", comment: "") }
    /// All apps, tab layout and groups.
    static var openInGroup: String { NSLocalizedString("open-in-group", comment: "") }
    /// All apps, tab layout and groups.
    static var tabGroupName: String { NSLocalizedString("tab-group-name", comment: "") }
    /// All apps, tab layout and groups.
    static var resizeTabRail: String { NSLocalizedString("resize-tab-rail", comment: "") }
    /// All apps, tab group colour.
    static var groupTeal: String { NSLocalizedString("group-teal", comment: "") }
    /// All apps, tab group colour.
    static var groupBlue: String { NSLocalizedString("group-blue", comment: "") }
    /// All apps, tab group colour.
    static var groupPurple: String { NSLocalizedString("group-purple", comment: "") }
    /// All apps, tab group colour.
    static var groupPink: String { NSLocalizedString("group-pink", comment: "") }
    /// All apps, tab group colour.
    static var groupRed: String { NSLocalizedString("group-red", comment: "") }
    /// All apps, tab group colour.
    static var groupOrange: String { NSLocalizedString("group-orange", comment: "") }
    /// All apps, tab group colour.
    static var groupYellow: String { NSLocalizedString("group-yellow", comment: "") }
    /// All apps, tab group colour.
    static var groupGreen: String { NSLocalizedString("group-green", comment: "") }
    /// All apps, the heading over a document's digital signatures.
    static var signaturesTitle: String { NSLocalizedString("signatures-title", comment: "") }
    /// All apps, shown when a document has no signatures.
    static var signatureEmpty: String { NSLocalizedString("signature-empty", comment: "") }
    /// All apps, shown when the signatures couldn't be checked.
    static var signatureReadFailed: String { NSLocalizedString("signature-read-failed", comment: "") }
    /// All apps, the signature's integrity is intact.
    static var signatureIntact: String { NSLocalizedString("signature-intact", comment: "") }
    /// All apps, the signed content changed after signing.
    static var signatureTampered: String { NSLocalizedString("signature-tampered", comment: "") }
    /// All apps, signature verification failed.
    static var signatureInvalid: String { NSLocalizedString("signature-invalid", comment: "") }
    /// All apps, the signer's name or certificate subject.
    static var signatureSigner: String { NSLocalizedString("signature-signer", comment: "") }
    /// All apps, when the signature was made.
    static var signatureTime: String { NSLocalizedString("signature-time", comment: "") }
    /// All apps, the signer's certificate was not checked.
    static var signatureUnchecked: String { NSLocalizedString("signature-unchecked", comment: "") }
    /// All apps, the heading for whether the signer's certificate is trusted.
    static var signatureTrust: String { NSLocalizedString("signature-trust", comment: "") }
    /// All apps, the signer's certificate is trusted.
    static var signatureTrusted: String { NSLocalizedString("signature-trusted", comment: "") }
    /// All apps, the signer's certificate is not trusted.
    static var signatureUntrusted: String { NSLocalizedString("signature-untrusted", comment: "") }
    /// All apps, the certificate issuer's name.
    static var signatureIssuer: String { NSLocalizedString("signature-issuer", comment: "") }
    /// All apps, shown when a signing certificate is revoked.
    static var sigPanelRevoked: String { NSLocalizedString("sig-panel-revoked", comment: "") }
    /// All apps: menu and button to convert a read-only document to an editable PDF copy.
    static var convertToPdf: String { NSLocalizedString("convert-to-pdf", comment: "") }
    /// All apps: shown when converting a document to PDF fails.
    static var convertToPdfFailed: String { NSLocalizedString("convert-to-pdf-failed", comment: "") }
    /// All apps: neutral notice shown when viewing a read-only non-PDF document.
    static func formatReadOnlyNotice(_ format: String) -> String {
        String(format: NSLocalizedString("format-read-only-notice", comment: ""), locale: locale, format)
    }
    /// All apps: shown when an edit action is refused on a read-only document.
    static var formatReadOnlyCantEdit: String { NSLocalizedString("format-read-only-cant-edit", comment: "") }
    /// All apps: shown when a file cannot be opened because it is protected by DRM.
    static var openDrmBody: String { NSLocalizedString("open-drm-body", comment: "") }
    /// All apps: shown when a file's built-in format is turned off in Settings.
    static func openFormatDisabled(_ format: String) -> String {
        String(format: NSLocalizedString("open-format-disabled", comment: ""), locale: locale, format)
    }
    /// All apps: shown when a file's built-in format is turned off in Settings and the format name is unknown.
    static var openFormatDisabledGeneric: String { NSLocalizedString("open-format-disabled-generic", comment: "") }
    /// All apps: button on the disabled-format screen to enable that format and reopen the file.
    static func openFormatEnable(_ format: String) -> String {
        String(format: NSLocalizedString("open-format-enable", comment: ""), locale: locale, format)
    }
    /// All apps: shown when a non-PDF document of a known format is damaged or incomplete.
    static func openDamagedFormat(_ format: String) -> String {
        String(format: NSLocalizedString("open-damaged-format", comment: ""), locale: locale, format)
    }
    /// All apps: shown when a non-PDF document is damaged or incomplete.
    static var openDamagedDocument: String { NSLocalizedString("open-damaged-document", comment: "") }
    /// All apps: heading for the built-in document formats section in Settings.
    static var pluginsBuiltinFormats: String { NSLocalizedString("plugins-builtin-formats", comment: "") }
    /// All apps: description under the built-in formats heading in Settings.
    static var pluginsBuiltinFormatsAbout: String { NSLocalizedString("plugins-builtin-formats-about", comment: "") }
    /// All apps: description for a built-in read-only format switch row in Settings.
    static func formatReadOnlyDesc(_ format: String) -> String {
        String(format: NSLocalizedString("format-read-only-desc", comment: ""), locale: locale, format)
    }
    /// All apps, shown under a signature verified through the EU Trusted List.
    static var sigPanelEutl: String { NSLocalizedString("sig-panel-eutl", comment: "") }
    /// All apps, the qualification group's heading in signature details.
    static var sigQualLabel: String { NSLocalizedString("sig-qual-label", comment: "") }
    /// All apps, short badge for a qualified electronic signature.
    static var sigQualBadgeQes: String { NSLocalizedString("sig-qual-badge-qes", comment: "") }
    /// All apps, short badge for a qualified electronic seal.
    static var sigQualBadgeQeseal: String { NSLocalizedString("sig-qual-badge-qeseal", comment: "") }
    /// All apps, full wording for a qualified electronic signature.
    static var sigQualQes: String { NSLocalizedString("sig-qual-qes", comment: "") }
    /// All apps, full wording for a qualified electronic seal.
    static var sigQualQeseal: String { NSLocalizedString("sig-qual-qeseal", comment: "") }
    /// All apps, full wording for an advanced signature on a qualified certificate.
    static var sigQualAdesQc: String { NSLocalizedString("sig-qual-ades-qc", comment: "") }
    /// All apps, full wording for an advanced seal on a qualified certificate.
    static var sigQualAdesealQc: String { NSLocalizedString("sig-qual-adeseal-qc", comment: "") }
    /// All apps, full wording for an advanced electronic signature.
    static var sigQualAdes: String { NSLocalizedString("sig-qual-ades", comment: "") }
    /// All apps, qualification status when checking is turned off.
    static var sigQualNotChecked: String { NSLocalizedString("sig-qual-not-checked", comment: "") }
    /// All apps, qualification status when the issuer is not listed.
    static var sigQualNotListed: String { NSLocalizedString("sig-qual-not-listed", comment: "") }
    /// All apps, qualification status when the list cannot be read.
    static var sigQualUnknown: String { NSLocalizedString("sig-qual-unknown", comment: "") }
    /// All apps, reason when the issuer is granted and the device is qualified; $country is the country code.
    static func sigQualReasonGrantedQscd(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-granted-qscd", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the issuer is granted without a qualified signing device; $country is the country code.
    static func sigQualReasonGrantedNoQscd(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-granted-no-qscd", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the issuer was withdrawn before the signing time; $country is the country code.
    static func sigQualReasonWithdrawnSigning(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-withdrawn-signing", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the issuer was not granted at issuance time; $country is the country code.
    static func sigQualReasonWithdrawnIssuance(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-withdrawn-issuance", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the issuer is not in the list.
    static var sigQualReasonNotInList: String { NSLocalizedString("sig-qual-reason-not-in-list", comment: "") }
    /// All apps, reason when the country's list is unavailable; $country is the country code.
    static func sigQualReasonListUnavailable(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-list-unavailable", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the issuer is marked not qualified; $country is the country code.
    static func sigQualReasonNotQualified(_ country: String) -> String {
        String(format: NSLocalizedString("sig-qual-reason-not-qualified", comment: ""), locale: locale, country)
    }
    /// All apps, reason when the certificate declares a non-EU legal framework.
    static var sigQualReasonNonEu: String { NSLocalizedString("sig-qual-reason-non-eu", comment: "") }
    /// All apps, reason when the certificate is for website authentication.
    static var sigQualReasonWeb: String { NSLocalizedString("sig-qual-reason-web", comment: "") }
    /// All apps, reason when the EUTL check is off but the certificate has EU qualified statements.
    static var sigQualReasonDisabled: String { NSLocalizedString("sig-qual-reason-disabled", comment: "") }
    /// All apps, reason when the EUTL check did not run for the certificate.
    static var sigQualReasonUnavailable: String { NSLocalizedString("sig-qual-reason-unavailable", comment: "") }
    /// All apps, reason when the certificate has no EU qualified statements.
    static var sigQualReasonNoQc: String { NSLocalizedString("sig-qual-reason-no-qc", comment: "") }
    /// All apps, reason when the certificate type does not match the list entry.
    static var sigQualReasonTypeMismatch: String { NSLocalizedString("sig-qual-reason-type-mismatch", comment: "") }
    /// All apps, reason when the signature or certificate is not valid.
    static var sigQualReasonInvalid: String { NSLocalizedString("sig-qual-reason-invalid", comment: "") }
    /// All apps, reason when the certificate is revoked.
    static var sigQualReasonRevoked: String { NSLocalizedString("sig-qual-reason-revoked", comment: "") }
    /// All apps, reason when the list data is not enough to decide.
    static var sigQualReasonIndeterminate: String { NSLocalizedString("sig-qual-reason-indeterminate", comment: "") }
    /// All apps, the trust service provider's name.
    static var sigQualTsp: String { NSLocalizedString("sig-qual-tsp", comment: "") }
    /// All apps, the certificate type row label.
    static var sigQualType: String { NSLocalizedString("sig-qual-type", comment: "") }
    /// All apps, certificate type: electronic signature.
    static var sigQualTypeEsign: String { NSLocalizedString("sig-qual-type-esign", comment: "") }
    /// All apps, certificate type: electronic seal.
    static var sigQualTypeEseal: String { NSLocalizedString("sig-qual-type-eseal", comment: "") }
    /// All apps, certificate type: website authentication.
    static var sigQualTypeWeb: String { NSLocalizedString("sig-qual-type-web", comment: "") }
    /// All apps, the signing device row label.
    static var sigQualDevice: String { NSLocalizedString("sig-qual-device", comment: "") }
    /// All apps, signing device: qualified device.
    static var sigQualDeviceQscd: String { NSLocalizedString("sig-qual-device-qscd", comment: "") }
    /// All apps, signing device: not a qualified device.
    static var sigQualDeviceOther: String { NSLocalizedString("sig-qual-device-other", comment: "") }
    /// All apps, the qualified timestamp row label.
    static var sigQualTimestamp: String { NSLocalizedString("sig-qual-timestamp", comment: "") }
    /// All apps, the retention period row label.
    static var sigQualRetention: String { NSLocalizedString("sig-qual-retention", comment: "") }
    /// All apps, retention period length in years; $years is the number of years.
    static func sigQualRetentionYears(_ years: String) -> String {
        String(format: NSLocalizedString("sig-qual-retention-years", comment: ""), locale: locale, years)
    }
    /// All apps, a Settings switch that turns on EU Trusted List checks.
    static var sigEutlToggle: String { NSLocalizedString("sig-eutl-toggle", comment: "") }
    /// All apps, the description under that switch.
    static var sigEutlAbout: String { NSLocalizedString("sig-eutl-about", comment: "") }
    /// All apps, the button that updates the downloaded list.
    static var sigEutlUpdate: String { NSLocalizedString("sig-eutl-update", comment: "") }
    /// All apps, status while the list downloads.
    static var sigEutlDownloading: String { NSLocalizedString("sig-eutl-downloading", comment: "") }
    /// All apps, status with the date of the last update; $date is the localized date.
    static func sigEutlUpdated(_ date: String) -> String {
        String(format: NSLocalizedString("sig-eutl-updated", comment: ""), locale: locale, date)
    }
    /// All apps, status when the list was never downloaded.
    static var sigEutlNotDownloaded: String { NSLocalizedString("sig-eutl-not-downloaded", comment: "") }
    /// All apps, status when only some country lists are available; $ok and $total are counts.
    static func sigEutlPartial(_ ok: String, _ total: String) -> String {
        String(format: NSLocalizedString("sig-eutl-partial", comment: ""), locale: locale, ok, total)
    }
    /// All apps, error when the first download fails.
    static var sigEutlFailed: String { NSLocalizedString("sig-eutl-failed", comment: "") }
    /// All apps, error when an update fails but a saved copy is used.
    static var sigEutlFailedCached: String { NSLocalizedString("sig-eutl-failed-cached", comment: "") }
    /// All apps, button that retries a failed list download.
    static var sigEutlTryAgain: String { NSLocalizedString("sig-eutl-try-again", comment: "") }
    /// Both apps, opens the Signature details sheet.
    static var sigView: String { NSLocalizedString("mobile-sig-view", comment: "") }
    /// All apps, reading settings for a book: the choice for the book’s original look.
    static var bookOriginal: String { NSLocalizedString("book-original", comment: "") }
    /// All apps, reading settings for a book: the label over its line spacing choices.
    static var bookLineSpacing: String { NSLocalizedString("book-line-spacing", comment: "") }
    /// All apps, reading settings for a book: line spacing choice with the least space between lines.
    static var bookSpacingCompact: String { NSLocalizedString("book-spacing-compact", comment: "") }
    /// All apps, reading settings for a book: line spacing choice with the usual space between lines.
    static var bookSpacingNormal: String { NSLocalizedString("book-spacing-normal", comment: "") }
    /// All apps, reading settings for a book: line spacing choice with the most space between lines.
    static var bookSpacingRelaxed: String { NSLocalizedString("book-spacing-relaxed", comment: "") }
    /// All apps, reading settings for a book: the narrowest page margin choice, under Margins.
    static var bookMarginsNarrow: String { NSLocalizedString("book-margins-narrow", comment: "") }
    /// All apps, reading settings for a book: the usual page margin choice, under Margins.
    static var bookMarginsNormal: String { NSLocalizedString("book-margins-normal", comment: "") }
    /// All apps, reading settings for a book: the widest page margin choice, under Margins.
    static var bookMarginsWide: String { NSLocalizedString("book-margins-wide", comment: "") }
    /// All apps, reading settings for a book: the label over its text alignment choices.
    static var bookAlignment: String { NSLocalizedString("book-alignment", comment: "") }
    /// All apps, reading settings for a book: text aligned to the left edge.
    static var bookAlignLeft: String { NSLocalizedString("book-align-left", comment: "") }
    /// All apps, reading settings for a book: text aligned to the right edge.
    static var bookAlignRight: String { NSLocalizedString("book-align-right", comment: "") }
    /// All apps, reading settings for a book: text aligned to both edges.
    static var bookAlignJustified: String { NSLocalizedString("book-align-justified", comment: "") }
    /// All apps, reading settings for a book: a switch to hyphenate words at the end of a line.
    static var bookHyphenate: String { NSLocalizedString("book-hyphenate", comment: "") }
    /// All apps, reading settings for a book: a switch to keep the book’s own styles instead of the app’s.
    static var bookKeepStyles: String { NSLocalizedString("book-keep-styles", comment: "") }
}
