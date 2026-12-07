# Plans

Next, in the owner's order: what's still out of each plan, now that each is built. Then what we chose not to
do yet: one line each, and the features planned but deferred by the owner, their plans kept.

## Next

### Editing page text: paragraphs that reflow
- **Out until later:** text set top to bottom and right-to-left runs (refused with the reason), Arabic and Indic shaping (full fonts only), Form XObject text, links across columns and pages.

### Agents: find, patterns and acting on matches
- **Out:** replace over two runs of a line, or a line whose next words are another run (refused with the reason: a line edited a run at a time would leave a gap); highlight and replace on the CLI's command line (its MCP server has them, and `redact --pattern`, `--id`); patterns beyond the six (national ids, postcodes) until one is asked for; web addresses without a scheme or www (file names look like them).

### Reflow and reading mode
- **Out:** editing or marking up in the flow (highlights shown later), math layout, scans not yet recognised (the phones' OCR of opened files is deferred).

### Export to Excel (.xlsx)
- **Out:** dates as dates (the order is ambiguous), formulas, charts.
- **Later:** a dragged region exported as a table, for when detection misses (`tables.rs` on a rectangle).

## Deferred

What we chose not to do yet, why, and what would bring it back: one line each. Add a line
whenever something is deferred on purpose, and remove it when it's done. Plans only: how
something works is the code's to say.

- **Linux updates refreshing the launcher's icons and desktop entry**: an update replaces the app and the CLI (`src/updater/linux.rs`), not the icons `install.sh` copied. Deferred 2026-12-04. Back when: the icon or the desktop entry changes again (copy the tarball's `icons/` where `install.sh` put them).
- **What changed, beside Restart to update**: Hex lists a dev build's changes from its published dev notes; the release notes here link to a private repository. Deferred 2026-12-04. Back when: the Release workflow publishes public notes.
- **Page text: glyphs a whole one-byte font has but its text never used**: an edit uses a fully embedded font's other glyphs only for two-byte TrueType fonts (a new font object shares the program); a one-byte font's would need a code of its own and its encoding's `Differences`. Deferred 2026-12-01. Back when: edits fall back on such a font's characters in the corpus check.
- **The browser build's documents coming back after Update now**: the page holds opened files in memory, so the reload into a new build closes them (unsaved changes are asked about first; `src/updater/web.rs`), where the desktop's restart reopens its session. Deferred 2026-12-07. Back when: the browser build keeps a session (its files' handles in IndexedDB, say).
- **tear on the desktop's Rune UI**: the tear tests drive the core, not the app: a Rune headless run takes its whole input script up front, so a test can't act, look and choose step by step, and tear lists driving a Rune UI as an unscheduled spike. Deferred 2026-12-04. Back when: Rune's headless runtime can be stepped from a host process, or tear's Rune spike lands.
- **tear on the phones' own UI**: tear has no iOS or Android driver; the C interface both apps call is tested instead (`tear/src/mobile.rs`). Deferred 2026-12-04. Back when: tear drives an app in the iOS simulator or the Android emulator.
- **The browser build's own data across visits**: the browser gives the app no folder, so stamps, signatures and an imported settings file last the page (in memory); the recent files, the session and recovery aren't kept. Deferred 2026-12-02. Back when: Rune keeps an app's files in the browser (OPFS or IndexedDB) behind its dirs.
- **The browser build's size**: 7.6 MB brotli (21.7 MB raw) against 3.3 MB for the spike's HTML front end: Rune, its kit, 14 locales and the ops crate's writers. Deferred 2026-12-02. Back when: first load time matters for the browser build (locales loaded on demand, `wasm-opt` passes, `cargo bloat` on the wasm).
- **The browser build's background work off the page's thread**: without the `threads` feature tiles, search and export run between frames on the page's one thread (Rune has no worker pool on the web); a heavy page holds a frame for its whole render (the SF map: about 160 ms). Deferred 2026-12-02. Back when: Rune runs tasks in Web Workers, or wasm threads (COOP/COEP, nightly `build-std`) are taken on.
- **The browser build's OCR and printing**: `ocr-native` and `printing` are off there; PP-OCR runs in wasm (5 s a page in the spike) and Rune prints a PDF blob on the web (`print_pdf`). Deferred 2026-12-02. Back when: the owner asks for either in the browser.
- **Gaps between pages in the page grid**: the sidebar's gaps take inserts (a line and + under the pointer, a right-click), the grid's don't yet; the toolbar's ⋯ (Insert after page n) and the menu bar insert after the grid's selection. Deferred 2026-11-30. Back when: people insert from the grid.
- **The outline's right-click menu on the desktop** (Select pages 12–18, Open in split view, Expand all, Collapse all, from the approved pages concept): the outline is editable there, and its menu should come with the outline editing's own commands. Deferred 2026-11-30. Back when: the outline's editing commands get a menu.
- **OCR of figure and screenshot text in born-digital PDFs, on request (like Live Text)**: automatic OCR is scans only; the CLI has `darkline ocr --force`. Deferred 2026-11-27. Back when: someone asks for it in the app (a menu item).
- **In-app pruning of half-written Vision (`e5bundlecache`) entries**: rejected for now; users rarely have them, the folder layout is Apple's private one, and the real fix is test harnesses not killing the app mid-compile. Deferred 2026-11-27. Back when: users hit stale entries.
- **PP-OCR on Core ML or the GPU, or our own OCR engine**: Vision is faster and as accurate on macOS. Deferred 2026-11-27. Back when: Vision falls short, or PP-OCR's speed matters on Linux.
- **Resize: link destinations and structure BBoxes**: `Op::Resize` moves annotations but not the coordinates in /Dest arrays (`/XYZ`, `/FitR`) or tagged-PDF `/BBox` attributes, so a link may land a little off on a resized page. Deferred 2026-11-27. Back when: resized documents with precise destinations matter.
- **Crop: each page fitted to its own content in the app**: the app applies one box to every chosen page; `darkline crop --auto` fits each page. Deferred 2026-11-27. Back when: users crop scanned books in the app.
- **Fast print: a clone plus an incremental update for "all pages with changes"**: the writer makes those jobs for now. Deferred 2026-11-27. Back when: printing edited large files is slow.
- **Fast print: the stray cancelled AppKit job in the CUPS history**: harmless, and avoiding it means working around AppKit's print operation. Deferred 2026-11-27. Back when: users notice or it confuses a printer queue.
- **Printing hidden-layer pages as vector**: such pages print as images; stripping the hidden content instead would keep them vector. Deferred 2026-11-27. Back when: layered documents print poorly.
- **Scrolling: a page wider than the view opens centred on its overflow** (PDFKit does): it opens at the left edge. Deferred 2026-11-27. Back when: wide pages are common in testing.
- **Scrolling: page gaps scale during a live pinch**: they snap at the commit. Deferred 2026-11-27. Back when: the jump is noticed.
- **Moving images clipped or masked together with other drawing** (and images in a clip that isn't a rectangle): they can be removed, not moved, since the clip would have to be split from what else it clips. Deferred 2026-11-27. Back when: such images are common in files users edit.
- **Picking images in patterns, Type 3 glyphs and annotation appearances**: only images the page's content and its forms draw are picked. Deferred 2026-11-27. Back when: someone needs to move one.
- **Turning, cropping, replacing or nudging (arrow keys) a page's images, or several at once**: move, resize and remove only. Deferred 2026-11-27. Back when: users ask.
- **Dropping a removed image's bytes on an incremental save**: the object stays until a rewrite (Save As, `compress`). Deferred 2026-11-27. Back when: removing images must shrink the file at once.
- **Reduce File Size to a size in the apps' sheets**: the core (`compress::reduce_to_target`), the C interface, the CLI (`compress --target`) and the agent tools take a size to fit; the desktop, Android and iOS sheets and their strings in every language come in a change of their own. Deferred 2026-12-07. Back when: next, once the C interface is in.
- **Corpus files with inline images and turned pages**: the tests build an inline image and turn a corpus page instead. Deferred 2026-11-27. Back when: a real file with them turns up.
- **Links to files and other PDFs, launch actions, a document's base URI**: `file:` links (to other PDFs too), `GoToR` and Launch actions aren't followed, and a relative URI isn't resolved against the catalog's `/URI /Base`; web and mail links (`http`, `https`, `mailto`) open. Deferred 2026-11-27. Back when: users ask to follow links between PDFs.
- **Opening web links on Windows** (`ShellExecute`): the port came without it, so a link there says it can't be opened yet. Deferred 2026-11-27. Back when: Windows users follow links.
- **Back and Forward across restarts or after reordering pages**: the history lives with the tab, not the session, and an edit that moves pages leaves its places pointing at the old page numbers (clamped to the last page). Deferred 2026-11-27. Back when: users miss it after a restart or notice a wrong place.
- **Back and Forward buttons in the default toolbar**: they have tool ids (`back`, `forward`) for a customised toolbar; the keys, mouse buttons, View menu and palette reach them. Deferred 2026-11-27. Back when: users want them on screen.
- **Linearization (fast web view)**: `optimize` had a `--linearize` that only said `unsupported`, so it's gone until it works (`optimize` compresses losslessly meanwhile, and `darkline mcp` doesn't list it); it needs an object-ordering pass and hint tables. Deferred 2026-11-27. Back when: fast web view matters for files we write.
- **An append-only journal**: it's rewritten whole on each write, added images included; fine for operations, heavy for many large images. Deferred 2026-11-27. Back when: journals of image-heavy edits get slow.
- **Journals for encrypted documents (encrypting them)**: encrypted documents aren't journaled at all, since a journal holds the operations (form values, text, notes) in clear; their unsaved edits live only in memory. Deferred 2026-11-27. Back when: a keychain (or the document's own key) can encrypt the journal.
- **Recovery on Windows**: extended attributes and alternate data streams aren't carried across a save, and renaming over a file the app has mapped is untested. Deferred 2026-11-27. Back when: Windows users meet one of them.
- **Keeping hard links and the file's identity across a save**: a save renames a new file over the old one, so a hard link keeps the old version and the file gets a new inode. Deferred 2026-11-27. Back when: someone relies on hard links to their PDFs.
- **The outline: generating it over MCP**: agents read and replace the outline (`document`'s outline and set_outline); generating one from the headings or a contents page is the app's and `outline generate`'s. Deferred 2026-11-29. Back when: an agent needs to generate outlines.
- **The outline: nesting by a drag's sideways offset**: a dropped bookmark nests by its neighbours (between a parent and its first child it becomes the first child, else the row above's sibling); Tab and Shift-Tab change its level. Rune-kit's reorder reports only the rows. Deferred 2026-11-27. Back when: rune-kit's `Reorder` reports the drop's horizontal offset.
- **The outline: producers' own heading types in generation**: only the standard `H1`-`H6` (and `H`) count; FrameMaker's `_1Heading` (pdf_reference maps it to `P`) found 12.5% of that outline against 95.7% from the text. Deferred 2026-11-27. Back when: a tagged corpus file has a role map that names its levels.
- **The outline: picking which generated entries to keep**: the preview is used or dropped whole; edit it after. Deferred 2026-11-27. Back when: users ask.
- **The outline: per-file entries (`merge --outline files`) after an outline edit**: once edited, the outline is the whole outline, and page edits keep its entries for kept pages. Deferred 2026-11-27. Back when: someone combines files after editing an outline and wants the wrapping.
- **Page layouts: the PDF's page labels under grid pages**: the grid numbers pages by position (1, 2, 3…), as the thumbnails do; a document with roman front matter (`/PageLabels`) shows its labels nowhere yet. Deferred 2026-11-27. Back when: labelled documents come up in testing, or the thumbnails and the page field take labels.
- **Page layouts: the grid's selection highlight riding the move**: during a layout change the pages spring from their old places, but the fill behind selected grid pages appears at the new place at once. Deferred 2026-11-27. Back when: it's noticed (selected pages and a layout change together).
- **Page layouts: checked View items for Cover Page Alone and Right to Left**: they read as toggles, since the macOS menu bar can't check items; the popover shows their state. Deferred 2026-11-27. Back when: Rune's menu bar checks items.
- **Page layouts: text prefetch and OCR for grid pages**: the grid shows a hundred pages or more at a time, so it doesn't prefetch their text or recognise scans; a press on a grid page reads its text then, and a scan gets its OCR once it's opened. Deferred 2026-11-27. Back when: selecting text in the grid turns out to matter.
- **Image formats beyond PNG and JPEG (HEIC, TIFF, WebP, GIF) for dropped images and `images-to-pdf`**: only the two a PDF holds without re-encoding (JPEG) or that decode losslessly with the png crate. Deferred 2026-11-27. Back when: users drop phone photos (HEIC).
- **16-bit PNGs and PNG colour profiles (iCCP, gAMA) as they are**: 16-bit samples go in as 8-bit and profiles are dropped, as `images-to-pdf` and Add Image already do. Deferred 2026-11-27. Back when: someone needs exact colour from PNGs.
- **Sweeping untitled documents a crash left in the cache**: closing, saving and quitting remove them; a crash leaves the file under `<cache>/untitled/` (edits made to it are journaled and offered back like any file's, under the cache name). Deferred 2026-11-27. Back when: they pile up (sweep files older than a day at launch).
- **Restoring untitled documents with the session**: they aren't brought back, and closing or quitting asks to save them first. Deferred 2026-11-27. Back when: users want unsaved work kept across launches.
- **Images and PDFs dropped together in the sidebar as one edit**: they're two (the images' pages, then the PDFs'), undone one at a time. Deferred 2026-11-27. Back when: mixed drops are common.
- **Redacting on a page added from images before saving**: refused ("save it before redacting there"), since redaction reads images from the file. Deferred 2026-11-27. Back when: someone needs it; reading the new page's image from the overlay would do.
- **Images dropped elsewhere in a window with a document open (the toolbar, the tab bar)**: ignored; on a page they're added to it, in the sidebar they become pages, on an empty window a new document. Deferred 2026-11-27. Back when: users expect a new document from a drop on the tab bar.
- **The outline: keyboard steps through filter results**: Return goes to the first match; Up and Down in the filter field don't step through the matches (click one, or Esc and use the list). Deferred 2026-11-27. Back when: people filter long outlines often.
- **The outline: a contents page combined with the headings**: Generate takes one source (the preview switches to the other); merging the contents page's exact top levels with the headings' deeper ones is left. Deferred 2026-11-27. Back when: documents whose contents page lists only chapters are common.
- **The outline: contents pages without links**: the contents source needs link annotations; a contents page as plain text (scans, older files) isn't parsed into entries. Deferred 2026-11-27. Back when: such files turn up wanting an outline.
- **The outline: frame timing on Linux**: `READER_FRAMES` gets no frames from Rune on Linux (its frame hooks report Metal's presentation), so outline frame times are measured on macOS. Deferred 2026-11-27. Back when: Rune reports Linux frames.
- **A native speaker's review of the 14 translations**: they come from DeepSeek with a glossary per language and a critic's pass. Deferred 2026-11-28. Back when: users or translators report wording, or before a release is promoted in a language.
- **Warming the system's fallback fonts for CJK, Arabic and Devanagari off the UI thread**: the first big CJK view pays 25–35 ms once (a Rune change). Deferred 2026-11-28. Back when: Rune loads fallback fonts off the UI thread.
- **Compare: pixels of pages with plenty of text that hold images or drawings**: only page pairs with fewer than 20 words on both sides are compared by pixels; a changed figure on a text page shows only through its caption. Deferred 2026-11-28. Back when: the Compare UI's Graphic Changes needs it (render only pairs whose drawn content differs).
- **Compare: pairing pages without text by a difference hash**: between pages paired by their text, pages with little text pair in order; an inserted drawing among drawings shifts the ones after it. Deferred 2026-11-28. Back when: drawing sets with inserted sheets (a 32×32 hash of the 72 dpi renders, already made).
- **Compare: first results before the whole documents are aligned**: the alignment needs every line, so the first region comes after both documents' text (Arm manual: 1.4 s of 1.44). Deferred 2026-11-28. Back when: very large documents need earlier highlights (diff stretches between pages identical on both sides as they are extracted).
- **Compare: recognised text of scans (OCR) through the text diff**: scans compare by pixels. Deferred 2026-11-28. Back when: the Compare UI's Compare Recognised Text.
- **Compare: formatting changes (font, size, colour)**: not compared; it's the main source of noise elsewhere. Deferred 2026-11-28. Back when: users ask for it.
- **Compare: anchors for pages without text**: the alignment's anchors are matched lines; pages compared by pixels give none (the page pairs place them). Deferred 2026-11-28. Back when: the Compare UI's sync needs them.
- **Compare: `textdiff` printed from the engine's changes**: `darkline textdiff` keeps its own line diff and `reader.textdiff/1`. Deferred 2026-11-28. Back when: the two drift apart.
- **Compare: words hyphenated across a page break**: a word split at a line's end is one word within a page, two across pages. Deferred 2026-11-28. Back when: a reflow over a page break shows it.
- **The rest of the memory plan**: the owner settled at "memory okay, nothing leaks" after the large-mask fix (switching peak 3.3 -> 1.9 GB on the M4). Deferred 2026-11-28. Back when: the owner's `perf-mem` review branch, off `dev` once the work in flight is merged, reviewed by the owner and not merged. Its goal: the fastest and least-memory PDF app there is, at minimal code complexity, beating every reader on every row of the M4 scoreboard (Preview, Chrome, Firefox, Skim, PDF Expert; SumatraPDF and Edge once Windows runs). Speed: first window, first sharp page, scroll frames, zoom tiles, search. Memory: at rest, peak, scrolling, after close. A row that can't be won says why (the complexity it would cost, or what can't be avoided). The scoreboard is run on the M4 under the lock with the corrected comparison at the branch's start and end; each change is kept only for measured wins, with its lines added and removed and its speed and memory deltas noted; the end is a short summary for the owner (key rows before, after and the best other reader; wins and losses; net lines). Candidates: these and the scoreboard losses (the 8x zoom tile vs PDFium, the CJK white paper's open, peak memory vs Preview):
  - **Shared per-document render caches**: fonts, outlines and glyph bitmaps parsed once per document instead of once per worker (up to 8), byte-capped, dropped for background tabs; less peak and less fragmentation.
  - **Flat display-list paths**: one buffer of path elements per list instead of one allocation per path, so lists free as a few large blocks; with mimalloc, after-close 432 -> 219 MB in the research's synthetic test (worse with macOS's malloc alone).
  - **One global memory budget with priorities**: tiles, lists, text index and caches under one cap, the visible tab first, halved on memory pressure.
  - **mimalloc v3 with a collect on every thread**: after close the research reached ~217 MB synthetic (system malloc ~500), the switching peak about halved in the lead's test; a documented C exception the owner pre-approved, with a system-allocator build kept. Linux: compare glibc + `malloc_trim(0)` (124-139 MB synthetic) first.
  - **OCR on two workers under the allocator change**: with Vision, Codex Gigas keeps ~100 MB
    more with two workers than with one, and ending idle workers frees none of it, most likely
    fragmentation from two 300 dpi renders in flight. Re-measure the
    two-worker footprint under mimalloc with a collect on every thread, which may return it
    without the 0.3 s. (The third page's slower read was the OCR cache hashing the whole
    file first; `ocr-fast` hashes it beside the first pages.)
  - **Maps' first sharp page**: 153-157 ms on the M4 after `gpu-regress`, against 128/142 ms on
    `main` before it; get it back without delaying other windows.
  - **Codex Gigas against `760d2aa`**: +278 MB at the end and settling 1.9 -> 2.3 s, on both the
    CPU and GPU paths; the scan side, likely tied to the two-worker OCR fragmentation above.
  - **Memory-pressure handlers**: macOS's dispatch memory-pressure source, Linux PSI, Windows' low-memory notification, dropping caches and collecting when the system asks.
  - **The system's fallback fonts off the UI thread** (a Rune change): the first frame showing a lot of CJK text (Settings in Japanese) takes 35-47 ms instead of 10, once a launch, on Linux and macOS, while fontconfig or CoreText loads them; wanted loaded off the UI thread or lazily for the glyphs that need them, and once.
  - **The owner's next step, once the review package is ready** (2026-11-28): the package is `perf-mem` reshaped as one commit per kept change on current `dev` (each with its lines, M4 speed and memory deltas, `ux-check` result and any visual difference), the 30-minute soak and the stability checks on the final combination, the full end scoreboard (Codex rows with Vision warmed up, the SF map's end memory marked bimodal) and the owner's summary with a UX section. Not merged. Then, before anything merges:
    1. An independent review of the performance and memory work by another model.
    2. Gemini 4 Neon agents (`console-google/gemini-4-neon`), two passes. **Performance and memory:** they suggest improvements; each suggestion is reviewed critically and proven on its own branch with the M4 A/B and `ux-check`, and only proven wins come in. **Architecture, exploration only, no changes:** what in the architecture blocks further speed and memory progress, and what should be changed or reworked, toward being faster at less memory than every popular PDF reader and editor. The findings are discussed with the owner before anything is reworked.
- **Split View: the tab strip's group.** The split's two tabs sit side by side, the unfocused one drawn with the hover background; they aren't drawn as one tab, dragging one doesn't move both, and the strip's right-click has Open in Split View but not Separate Views (the split's own menu has it). Deferred 2026-11-28. Back when: rune-kit has tab groups (a Rune change).
- **Split View: the follower during a pinch.** A pinch in one pane of a synced split scales the other when it ends (with the same factor), not frame by frame. Deferred 2026-11-28. Back when: someone pinches synced splits and notices.
- **Split View: one page at two zooms.** Both panes showing the same page draw the GPU scene recorded for the focused pane's zoom, so a page twice as large in the other pane records images at the focused pane's resolution until it's focused. Deferred 2026-11-28. Back when: scenes are kept per scale.
- **Split View: sync across windows, find in both documents, pages dragged between panes.** Deferred 2026-11-28 (the spec leaves them out of v1). Back when: asked for.
- **Split View: the tint for a tab dragged to the pages' edge, in a real window.** Built on the strip's tear-out and checked headless; not yet tried with a real pointer on macOS or GNOME. Deferred 2026-11-28. Back when: the next real-window pass.
- **Compare: Show filters** (text, graphics, form values, annotations as a popover by the count). All kinds are shown. Deferred 2026-11-28. Back when: noise from one kind gets in the way.
- **Compare: the narrow inline view** (one pane with both sides' marks when the window is too narrow for two). Narrow, the focused pane shows alone with its own marks. Deferred 2026-11-28. Back when: small windows compare.
- **Compare: recognised text of scans (Compare Recognised Text).** The UI compares the files' own text; scans compare by pixels. Deferred 2026-11-28. Back when: the engine's OCR compare.
- **Compare: the Changes list's ↑/↓ keys and Esc on the change map.** The list takes clicks, F7 and the toolbar's arrows step. Deferred 2026-11-28. Back when: keyboard users ask.
- **Compare: the drop tint's own Compare target.** A second file dropped with ⌥ compares; the tint doesn't say so. Deferred 2026-11-28. Back when: the tint gets a second zone.
- **Compare: form values read from the saved file**, so unsaved form edits compare only after a save. Deferred 2026-11-28. Back when: someone compares while filling forms.
- **Compare: an edit re-runs the whole comparison** (after 300 ms quiet) instead of the pages it touched. Deferred 2026-11-28. Back when: large documents are edited while compared.
- **Compare: the theme's diff tokens in light mode.** The change map's ticks use `icon-diff-*-base`, which are the dark steps in both appearances; fine on the strip, but the theme should say. Deferred 2026-11-28. Back when: the theme pass.
- **Fidelity against PDFium, what the sweep has left**: transfer functions (`/TR`) and knockout groups (hayro implements neither); non-embedded Latin fonts with Identity-H encoding (the system-font substitute covers CJK collections only); generated appearances for rotated widgets (`/MK /R`), list boxes, push buttons, `/NeedAppearances` and line endings. Colour management and hairline snapping differ from PDFium by design. Deferred 2026-11-28. Back when: a document people use depends on them.
- **Export: vector figures as images**: a figure drawn with paths (attention's Figure 1) keeps its labels as loose text; only image figures are saved. Deferred 2026-11-28. Back when: rendering a path-dense region to PNG is wanted.
- **Export: bold run-in headings** ("**Uptraining** Uptrained models are…"): they stay bold words starting a paragraph, so GQA's heading F1 is 0.74 (Docling 0.76). Deferred 2026-11-28. Back when: papers with `\paragraph` heads matter.
- **Export: the tagged structure beyond headings** (lists, tables, figures from `/L`, `/Table`, `/Figure`): tags vary too much (pdf_reference maps its headings to `P`). Deferred 2026-11-28. Back when: well-tagged documents convert worse than their tags would.
- **Export: math as LaTeX, merged table cells as HTML, strikethrough**: math stays its Unicode text; a merged cell's text goes in its first cell. Deferred 2026-11-28. Back when: users ask.
- **Copy as Markdown: tables**: a selection's tables come as their lines (tables are found on whole pages only). Deferred 2026-11-28. Back when: users copy tables.
- **The export sheet's options across launches**: kept for the session only. Deferred 2026-11-28. Back when: users set them often.
- **Scanning: eSCL over HTTPS (`_uscans`)**: our client speaks HTTP only (what ImageCaptureCore and sane-airscan use where a scanner offers it); HTTPS-only scanners aren't reached. Deferred 2026-11-28. Back when: a scanner offers only `_uscans` (TLS pinned to its uuid on first use).
- **Scanning: finding the sheet on the glass**: cropping trims a feeder's dark backing only; on the glass the page and the lid are both white. Deferred 2026-11-28. Back when: glass scans come out with the lid's margins in them (Vision's document segmentation on Apple, edges and a quad elsewhere).
- **Scanning: upright from OCR**: the turn comes from the text's lines and ascenders (Latin, Greek, Cyrillic; other scripts stay as scanned), since the OCR engines don't report the orientation they found alike. Deferred 2026-11-28. Back when: CJK or Arabic scans come out sideways (PP-OCR's classifier result exposed through reader-ocr).
- **Scanning: blank pages of foxed paper**: brown age spots look like marks, so such pages are kept (the check never drops a page with something on it). Deferred 2026-11-28. Back when: users scan old books with blank leaves.
- **Scanning: back sides, interleaving and rescanning a page from the CLI** (`--backs`, `--rescan N`): a session adds pages in the order they come. Deferred 2026-11-28. Back when: agents scan two-sided stacks on one-sided feeders.
- **Scanning: WIA (Windows)**: the backend slot is in `Scanners::platform`; eSCL covers network scanners there now. Deferred 2026-11-28. Back when: the Windows port.
- **Camera scanning: Book mode** (an open book's two pages in one shot, split at the spine): the owner wants it, once single pages are reliable. Deferred 2026-11-30. Back when: single-page scanning is proven hardcore reliable on books and every other document (scan-corpus), and Book mode can be held to the same bar (its spreads stay scored in the corpus as its baseline).
- **Camera scanning: curved page edges**: a page's bent sides flattened as a Coons patch is ready on `scan-books-4` (an interface no app uses yet); finding the curl from the page's edges made pages worse on scan-corpus (`scan-bends-experiment`). Deferred 2026-11-30. Back when: the curl is found from the page's lines of print, with Book mode.
- **Camera document scanning from the Mac**: the phones photograph documents through the scan pipeline; the Mac would get the same from a nearby iPhone (Continuity Camera).
- **Binary size**: (1) trim both binaries: strip, drop duplicate dependencies, find what's large in each, with no speed cost; (2) then, if still needed, one library loaded on first use for heavy features both rarely use (OCR, scanning, the JBIG2 encoder), so nothing hot crosses the boundary and startup stays the same. Keep the CLI a separate program.
- **Android: hardware bitmaps for tiles** (no heap copy of each tile's pixels): on the emulator they were slower (cold start 300 to 470 ms, frames 16 to 20 ms) and saved 23 MB. Deferred 2026-11-29. Back when: measured on a phone.
- **Android: adaptive refresh and sub-pixel flings**: setFrameContentVelocity during a fling (Android 15 and up) so a 120 Hz panel holds its rate while scrolling and drops it at rest, and a fling driven by Choreographer in float pixels instead of OverScroller's whole pixels and milliseconds. The emulator's display is a fixed 60 Hz, so neither can be measured there. Deferred 2026-11-29. Back when: measured on a 120 Hz phone with adaptive refresh.
- **Android: right-to-left spreads in the keys and the thumbnails**: the spreads follow the file's /Direction, but the left and right arrow keys and the thumbnail grid still go in page order. Deferred 2026-11-29. Back when: a right-to-left reader asks, or the layout moves into the core.
- **Android: a restore that stops part way says why**: when a journaled edit no longer applies, the edits before it are restored and shown, but nothing names the one that stopped (the desktop's "Some changes couldn't be restored" and its reasons). Deferred 2026-11-29. Back when: the mobile strings take the desktop's recovery reasons.
- **Android: annotations for TalkBack and the keyboard**: an annotation is selected, moved and resized by touch only; TalkBack lists a page's notes and the selected stamp, not its other annotations, and the arrow keys don't move the selected one. Deferred 2026-11-29. Back when: the page view's accessibility nodes cover annotations as they cover links.
- **Android: form fields for TalkBack and a hardware keyboard**: fields are filled by touch; TalkBack doesn't list a page's fields, Tab doesn't go through them (the desktop's), and the bar's Previous and Next go through the text fields of the pages read so far (the one shown and the next), not check boxes or choices. Deferred 2026-11-29. Back when: the page view's accessibility nodes cover fields as they cover links.
- **The page layout in one place**: Android's rows and spreads port apps/desktop/src/layout.rs (Layout::arranged) to Kotlin; iOS will need it too. Deferred 2026-11-29. Back when: the layout moves into the core with a C call.
- **Mobile users' pain points**: address the researched complaints about mobile PDF apps one by one, low-hanging ones first.
- **Mobile open and share**: receive PDFs and images through an iOS Share extension (which only copies and queues; the app does the work), and images through Android's share targets, with recent documents in the share sheet. Then: images or PDFs into a new PDF, appended to an existing one picked from recents, or an image placed on a page and opened in edit mode. Design the flows from first principles, not by copying other apps, and let the owner review mockups before building.
- **Mobile: cancelling a page's recording** (a display list being recorded for a tile no longer wanted runs to its end; only the rasterising after it checks the cancel flag). Deferred 2026-11-29. Back when: flings through heavy pages (maps, CAD) keep workers busy recording pages already scrolled past.
- **Styled text in table cells** (attention's Table 3 header reads "dmodel", "dk", "Pdrop": cells are plain strings, and Unicode has no subscript d or f, so only some scripts survive as letters): a cell as spans (`Inline`, as paragraphs have) in the model; the JSON's `rows` cells as span arrays (a new key beside `rows`, so the phones' and desktop's parsers keep working), Word's runs with vertAlign, Excel's rich strings, Markdown's <sub>/<sup>, the C interface unchanged (JSON). Deferred 2026-11-30. Back when: a table's scripts or emphasis matter to a reader (formulas, chemistry), or the flow's cells need links.
- **ZUGFeRD invoices' line items as one table** (the visualisation's "Positionsdaten": each item a band between double rules of two widths, its Pos under its first line, a note row between items): they read as a header, a fragment table and paragraphs. Idea: a header row whose phrases start the columns leads the rows below it, a new row at each line with text in the Pos or Art-Nr column, through rules and gaps, until a heading. Deferred 2026-11-30. Back when: more ZUGFeRD or XRechnung invoices are in the corpus.

### Planned, deferred by the owner

Investigated and planned on 2026-11-30, not built until the owner schedules them; the open owner decisions are at
their entries.

#### Read aloud
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** listen to a document with the spoken word highlighted, page after page, skipping running heads, page numbers and footnote marks, at a chosen speed and voice, in the background on phones.
- **Approach:** the system's offline voices only: AVSpeechSynthesizer (macOS, iOS), Android's TextToSpeech, speech-dispatcher on Linux, WinRT's SpeechSynthesizer with the Windows port; a small backend in each app, since each platform reports word ranges its own way. The text is reflow's blocks, so order and skipping are the export pipeline's, and their sources put each spoken word on the page.
- **Scope:** in: play from the page shown or a selection, pause, speed, the system's voices, on into the next page, lock-screen and headphone controls, a sleep timer on mobile. Out: voices of our own, saving audio, cloud voices.
- **Owner decision:** the systems' neural voices (Apple's enhanced voices and Personal Voice, Google's) are the OS's, not a model we ship or call; confirm that fits "no AI features".
- **Risks:** mapping the engines' ranges back through ligatures and joined hyphens (an offset table per utterance); robotic Linux voices; gaps between paragraphs (queue two ahead).
- **Order:** after reflow's block sources; Android, iOS, macOS, Linux.
- **Ready when:** a two-column paper is read column by column with no running head or page number spoken; the highlight stays on the spoken word over 50 pages; playback continues locked and in the background with no gap over 300 ms between paragraphs.

#### Certificate signatures (PAdES)
- **Deferred 2026-11-30 by the owner.** **Owner decision:** when to do it. Back when: the owner asks for signed documents.
- **Goal:** check the signatures on PDFs people receive, then sign with a certificate, offline.
- **Approach:** validation first: more people receive signed PDFs than sign them, and Preview shows nothing. Pure Rust: RustCrypto's `cms` (SignedData, and its builder for signing), `x509-cert`, `rsa`, `p256` and `p384`, `sha2` (in the tree); the chain checked against the system's trust store behind a backend trait (Security.framework, Android's, Windows' later, Linux's CA bundle); no network unless asked.
- **Validation:** per signature: who, the chain and whether it's trusted, intact (the /ByteRange digest), the revision it covers and whether later changes are ones its DocMDP or FieldMDP allows (form filling, comments), the claimed or timestamped time; a banner and a Signatures panel; `darkline signatures` (`reader.signatures/1`) and its MCP tool.
- **Signing:** PAdES B-B into a /Sig field, its appearance from today's visual signatures (`edit/sign.rs`), always as an incremental update with /Contents reserved and filled in after hashing; keys from a PKCS#12 file everywhere, then the Keychain and smart cards (CryptoTokenKit) on Apple, KeyChain on Android, PKCS#11 on Linux; B-T with an RFC 3161 timestamp from a server the user names; B-LT (/DSS) later.
- **Post-quantum:** when it's built, check whether the PDF standards (ISO 32000, ETSI's PAdES, the PDF Association) by then define post-quantum signatures (ML-DSA, FIPS 204); if they do and the major validators accept them, sign and validate them alongside RSA and ECDSA. Until then none are used: no other PDF app could verify them.
- **Risks:** crypto correctness (audited crates, no primitives of ours); `cms` is before 1.0; the major PAdES validators must call ours valid; a rewrite (compress, Save As, repair) breaks signatures, so it warns first.
- **Order:** validation in ops and the CLI; the desktop's banner and panel; mobile; signing from PKCS#12; the systems' identities; timestamps.
- **Ready when:** pyHanko's and other signers' test files (valid, changed after signing, untrusted, expired, a change the document forbids) get the major validators' verdict; ours validate in the major PAdES validators, pyHanko and Okular; sign, validate, edit, validate ("changed after signing") becomes a critical-path CLI test.

#### Headers and footers
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** Add, Update and Remove Header & Footer, as PDF editors have them.
- **Have:** most of it: `edit/stamp.rs` sets text at an edge or across the page with {page}, {pages} and {file}; `number` does page and Bates numbers; the desktop's Stamp… and Page numbers…; the CLI's and MCP's `stamp` and `number`.
- **Add:** six slots (left, centre and right, top and bottom) in one dialog, margins, page ranges, odd or even pages, {date}, {title} and page labels; text beyond Windows-1252 set through `edit/scripts.rs`, as edited text is; saved presets.
- **Update and remove:** each is marked as a pagination artifact (`/Artifact <</Type /Pagination /Subtype /Header>>`), so ours and other editors' can be found, replaced and removed, and export, reflow and read aloud skip them by their mark.
- **Mobile:** the number operation in the C interface (stamps are there), and a sheet in each app.
- **Risks:** small; unmarked headers from other tools can't be removed, and the dialog says so.
- **Ready when:** add, update and remove on corpus files leave pages drawn as before; Japanese and Arabic headers read back with `darkline text`; export leaves them out.

#### Exporting comments
- **Export comments…:** Markdown, CSV and JSON from the CLI (never "Summarise"); writing replies and review states; XFDF in and out.

#### Handwriting in form fields (Apple Pencil, Android stylus)
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** write into a form's text fields with the Pencil or a stylus, without tapping first.
- **Have:** iOS opens a real UITextField or UITextView over a field when it's tapped (`FormViews.swift`), so Scribble works once a field is open; while reading, the Pencil draws (`MarkupDriver.swift`), so writing on a closed field makes ink today. Android types in place with a Compose BasicTextField over the page.
- **iOS:** a UIIndirectScribbleInteraction on the page view lists the text fields under the Pencil, opens the one written on and hands it the strokes; the Pencil writes over text fields and draws elsewhere; the system's Scribble switch is respected.
- **Android (14 and later):** Compose's `handwritingDetector` over each text field's rectangle and `handwritingHandler` on the in-place field (handwriting delegation), with Gboard or Samsung's keyboard.
- **Scope:** in: single-line, multi-line and comb fields. Out: ticking check boxes with a stroke, signatures (they stay ink), macOS.
- **Risks:** a first stroke left as ink; tiny fields (the systems pad their handwriting bounds).
- **Ready when:** on an iPad with a Pencil and an Android 14 stylus tablet, a tax form's text fields fill by writing alone, scratch-out deletes, and no ink lands on a field.

#### OCR and search for scanned PDFs on iOS and Android
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** a scanned PDF opened on a phone selects, copies and searches like a born-digital one, on the device, with nothing to buy.
- **Have:** the desktop's path in the core (`ocr::plan` picks the pages; `Document::recognize_cached` and `OcrCache`; `TextPage::with_ocr` merges the words); reader-ocr with Vision (iOS too) and PP-OCR. The C interface recognises scan sessions' pages only (writing words into a file will come back with this work).
- **Approach:** the desktop's: the page shown and the next recognised when the plan says they're scans, cached per file; a search on a scanned document recognises the rest with progress; Make searchable writes the text layer. One engine path in the library: Vision on iOS (instead of the app's own call), PP-OCR on Android.
- **C interface:** a call that recognises a page into the cache; the text and search calls merge cached words.
- **Owner decision:** Android's PP-OCR models (31 MB measured: PP-OCRv6 small, detection 9.9 MB and recognition 21.2 MB) fetched on first use as now, or bundled (the competitor research's preference); fetching is one network call, asked once.
- **Risks:** battery and heat (only pages shown, and searches asked for); about a second for the first page; the cache's size on a phone.
- **Ready when:** on a 100-page scan, the page shown selects within about a second on a mid-range phone, search finds words on every page with progress, a reopen is instant from the cache, and a searchable copy reads back with `darkline text`; the OCR text layer stays a critical-path test.

#### Night mode
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** dark pages with light text for reading at night, photos and figures natural. Dim pages only darkens white paper, and Android's pages stay white in dark mode.
- **Approach:** colours mapped where pages are painted, in the rasteriser's paint stage and render-gpu's: fills, strokes, text and gradients get their lightness inverted and their hue kept, images stay as they are, and scanned pages, which are their text, are inverted. Why: one implementation for every platform, exact at edges, with none of the image masks a filter over finished tiles would need.
- **Scope:** in: Night as a page theme (beside reading mode's Sepia and Dark), off per document for maps and photo books, tiles cached per theme. Out: printing, exporting or saving in night colours.
- **Order:** core; Android first, then iOS and desktop.
- **Risks:** black line art in transparent images vanishes on dark paper (invert images with alpha and no colour); colour-coded charts after the flip; highlights need a blend that reads on dark.
- **Ready when:** a switch re-renders the visible tiles within 150 ms with no white flash on scrolling or turning pages; photos look as by day; a scanned book page goes dark; memory as before.

#### Flatten annotations and form values into a copy
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** one file that shows the same everywhere: comments, markups, form values and visual signatures drawn into the pages.
- **Have:** printing flattens already (`print/mod.rs`: annotations drawn by the print rules, form values through `forms::ensure_appearances`), and `darkline print -o` writes that file, but it also drops the outline, links, tags and attachments, as a print job should.
- **Approach:** an `Op::Flatten` sharing print's annotation drawing: the chosen annotations drawn into the content and removed, fields removed, the rest kept (outline, links, metadata, tags, attachments); written as a copy. Options: comments and markups, form fields, visual signatures, or all.
- **Pieces:** `darkline flatten` and its MCP tool; desktop File ▸ Save flattened copy…; mobile Share ▸ Flattened copy (in the open-and-share mockups) through a C call.
- **Risks:** certified or certificate-signed files (warn: the copy's signature won't hold); annotations without appearances (drawn from their data, as the renderer does); the Hidden and Print flags.
- **Ready when:** flattened corpus copies look as the originals did in our renderer, Preview, Chrome and the major PDF viewers, keep their outline, and list no fields and no annotations but links; fill, flatten, then `darkline text` finds the value (a form-filling critical-path test).

#### Layers and attachments panels (desktop)
- **Deferred 2026-11-30 by the owner** (only the three in Next are next). Back when: the owner schedules it.
- **Goal:** see and switch a document's layers; see, open, save, add and remove its attachments; both in the sidebar.
- **Have:** `darkline layers` and `darkline attachments --extract` (`inspect/resources.rs`, `inspect/files.rs`), print's layer print states, hayro-interpret's `OcgState` (the default configuration only).
- **Layers:** a Layers panel from the document's /Order tree (nesting, locked groups) with show and hide; the renderer takes a visibility override (a small patch to `OcgState`) that's part of the tile and scene keys; per view, not saved; print and export follow the view.
- **Attachments:** an Attachments panel (name, size, date, description; file-attachment annotations with their page): Open as a private read-only copy in the system's app (a PDF in a new tab), Save to…, and Add and Remove as edits. Executables and scripts are never opened; copies are quarantined on macOS.
- **Risks:** CAD files with hundreds of layers; the GPU scene cache keeping a hidden layer.
- **Ready when:** a layered map or drawing hides a layer in one re-render of the visible pages and prints as shown; add, save and extract gives back the same bytes; an attachment's name can't write outside the chosen folder (the security test stays).

#### Covered elsewhere
- **The share extension and the open-and-share round trip:** design agent 2's mockups (pending owner review) and "Mobile open and share" above.
- **Book scanning (split spreads, flatten curves, remove fingers):** the scanner plan.
- **Respect the system's high-contrast mode (Windows contrast themes, macOS Increase contrast)**: Darkline never reads Rune's `system_contrast()`, so under a contrast theme it keeps its own colours; a design change across the app. Deferred 2026-11-30. Back when: the app's colours get a design for it.
