import SwiftUI
import UIKit

/// Every page as a thumbnail, the current one ringed, as a sheet (compact width); a tap goes there.
/// With an outline, the outline is a tab beside them, as in the iPad's sidebar. Select picks pages
/// for Rotate, Extract and Delete (the bar under them); a long press opens a page's menu, and
/// dragging from it reorders. The header's + inserts after the last page picked (else the current).
struct PagesSheet: View {
    @Bindable var session: ReaderSession
    @Environment(\.dismiss) private var dismiss
    @SceneStorage("sheet-tab") private var tab = SideTab.pages
    /// Insert ▸ Scan pages…: the scanner opens once this sheet is gone.
    @State private var scanWhenClosed = false

    var body: some View {
        NavigationStack {
            VStack(spacing: 0) {
                if !session.selectingPages {
                    SideTabPicker(tab: $tab, outline: !session.outline.isEmpty, layers: session.hasLayers)
                        .padding(.horizontal, 16)
                        .padding(.vertical, 8)
                }
                if tab == .outline, !session.outline.isEmpty, !session.selectingPages {
                    OutlineList(session: session, pick: {
                        session.go(to: $0)
                        dismiss()
                    }, select: { pages in
                        tab = .pages
                        session.pick(section: pages)
                    })
                } else if tab == .notes, !session.selectingPages {
                    NotesList(session: session) { n in
                        dismiss()
                        session.surface?.notes.reveal(n)
                    }
                } else if tab == .layers, session.hasLayers, !session.selectingPages {
                    // The sheet stays open: the pages above it at half height show each switch.
                    LayersList(session: session)
                } else {
                    ThumbnailGrid(session: session, current: session.currentPage, selecting: session.selectingPages, picked: session.selectedPages, line: session.insertLine) { page in
                        session.go(to: .page(page, nil))
                        dismiss()
                    }
                    .ignoresSafeArea(edges: .bottom)
                }
            }
            .safeAreaInset(edge: .bottom) {
                if session.selectingPages, !session.selectedPages.isEmpty, session.isEditable {
                    if session.sharePagesShown { SharePagesBar(session: session).padding(.bottom, 8) } else { PageActions(session: session).padding(.bottom, 8) }
                }
            }
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .topBarLeading) {
                    if session.selectingPages {
                        SelectAllButton(session: session)
                    } else {
                        Button(Strings.close, systemImage: "xmark") { dismiss() }
                    }
                }
                // Share pages… is picking already; + and Select are the pages' own (not for a
                // read-only document, whose pages can't be changed).
                if shown == .pages, !session.sharePagesShown, session.isEditable {
                    ToolbarItem(placement: .topBarTrailing) {
                        InsertMenu(session: session) {
                            scanWhenClosed = true
                            dismiss()
                        }
                    }
                    ToolbarSpacer(.fixed, placement: .topBarTrailing)
                    ToolbarItem(placement: .topBarTrailing) { SelectButton(session: session) }
                }
            }
            // Layers kept from another document that has none: Pages, with its tab picked.
            .onAppear { if tab == .layers, !session.hasLayers { tab = .pages } }
            .modifier(ExtractedMover(session: session))
            .modifier(InsertFileFlow(session: session))
            .sheet(item: $session.sharedPages, onDismiss: { session.pagesShared() }) { f in
                ShareFile(url: f.url) { session.sharedPages = nil }
                    .presentationDetents([.medium, .large])
                    .ignoresSafeArea()
            }
        }
        .presentationDetents([.medium, .large])
        // Opaque at either height: the outline's words never sit over the page showing through.
        .presentationBackground(Color(.systemBackground))
        // The reader stays usable above it at half height: its Undo, and the pages changing.
        .presentationBackgroundInteraction(.enabled(upThrough: .medium))
        .onDisappear {
            session.selectingPages = false
            session.sharePagesShown = false
            if scanWhenClosed { session.onScan?() }
        }
    }

    /// The tab the sheet shows: the one picked, or the pages when it has nothing (no outline or
    /// layers) or pages are being picked.
    private var shown: SideTab {
        if session.selectingPages { return .pages }
        switch tab {
        case .outline where !session.outline.isEmpty, .notes: return tab
        case .layers where session.hasLayers: return tab
        default: return .pages
        }
    }

    /// The shown tab's name, or the picks' count while picking.
    private var title: String {
        if session.selectingPages { return session.selectedPages.isEmpty ? Strings.selectPages : Strings.pageCount(session.selectedPages.count) }
        return switch shown {
        case .pages: Strings.pages
        case .outline: Strings.outline
        case .notes: Strings.notes
        case .layers: Strings.layers
        }
    }
}

/// Select all, while picking pages.
struct SelectAllButton: View {
    let session: ReaderSession

    var body: some View {
        Button(Strings.selectAll) { session.selectedPages = Set(0..<session.document.pageCount) }
            .accessibilityIdentifier("select-all-pages")
    }
}

/// The header's +: a blank page or scanned pages, after the last page picked (else the current
/// one), never in their place. The menu's title names the gap, and the thumbnails draw it while
/// the menu is open. `scan`: opens the scanner (the sheet first closing, where there's one).
struct InsertMenu: UIViewRepresentable {
    let session: ReaderSession
    let scan: () -> Void

    func makeUIView(context: Context) -> InsertButton { InsertButton(session: session, scan: scan) }

    func updateUIView(_ b: InsertButton, context: Context) {
        b.scan = scan
        b.isEditable = session.isEditable
        b.accessibilityLabel = Strings.insertAfterPage(session.insertAfter + 1)
    }
}

/// UIKit's menu button: it says when its menu opens and closes (SwiftUI's Menu doesn't), for the
/// gap's line, and makes the menu as it opens, for the gap as it is then.
final class InsertButton: UIButton {
    private let session: ReaderSession
    var scan: () -> Void
    /// A read-only document hides the insert button: its pages can't be changed.
    var isEditable = true {
        didSet {
            isHidden = !isEditable
            invalidateIntrinsicContentSize()
        }
    }

    override var intrinsicContentSize: CGSize { isEditable ? super.intrinsicContentSize : .zero }

    init(session: ReaderSession, scan: @escaping () -> Void) {
        self.session = session
        self.scan = scan
        super.init(frame: .zero)
        isEditable = session.isEditable
        isHidden = !isEditable
        var c = UIButton.Configuration.plain()
        c.image = UIImage(systemName: "plus")
        c.preferredSymbolConfigurationForImage = UIImage.SymbolConfiguration(textStyle: .body, scale: .large)
        configuration = c
        showsMenuAsPrimaryAction = true
        preferredMenuElementOrder = .fixed
        menu = UIMenu(children: [UIDeferredMenuElement.uncached { [weak self] done in done(self?.items() ?? []) }])
        accessibilityIdentifier = "pages-insert"
        setContentHuggingPriority(.required, for: .horizontal)
    }

    required init?(coder: NSCoder) { fatalError() }

    private func items() -> [UIMenuElement] {
        let s = session, after = s.insertAfter
        guard s.isEditable else { return [] }
        var items: [UIMenuElement] = [
            UIAction(title: Strings.blankPage, image: UIImage(systemName: "doc.badge.plus")) { _ in s.insertBlankPage() },
            UIAction(title: Strings.insertFile, image: UIImage(systemName: "doc.badge.ellipsis")) { _ in
                s.fileAfter = after
                s.insertLine = after
                s.choosingFile = true
            },
        ]
        if s.onScan != nil {
            items.append(UIAction(title: Strings.scanPages, image: UIImage(systemName: "doc.viewfinder")) { [weak self] _ in
                s.scanAfter = after
                self?.scan()
            })
        }
        return [UIMenu(title: Strings.insertAfterPage(after + 1), options: .displayInline, children: items)]
    }

    override func contextMenuInteraction(_ i: UIContextMenuInteraction, willDisplayMenuFor c: UIContextMenuConfiguration, animator: (any UIContextMenuInteractionAnimating)?) {
        super.contextMenuInteraction(i, willDisplayMenuFor: c, animator: animator)
        session.insertLine = session.insertAfter
    }

    override func contextMenuInteraction(_ i: UIContextMenuInteraction, willEndFor c: UIContextMenuConfiguration, animator: (any UIContextMenuInteractionAnimating)?) {
        super.contextMenuInteraction(i, willEndFor: c, animator: animator)
        // A blank page is in by then; the scanner covers the pages. A file's line stays till it's in.
        let s = session
        let clear = { if !s.choosingFile, s.insertLocked == nil { s.insertLine = nil } }
        if let animator { animator.addCompletion(clear) } else { clear() }
    }
}

/// Insert ▸ From file…: the picker (PDFs), then an encrypted one's password.
struct InsertFileFlow: ViewModifier {
    @Bindable var session: ReaderSession
    @State private var password = ""

    func body(content: Content) -> some View {
        content
            .fileImporter(isPresented: $session.choosingFile, allowedContentTypes: FileName.openPdfTypes, allowsMultipleSelection: false) { r in
                if case let .success(urls) = r, let url = urls.first { session.insertFile(url, after: session.fileAfter) } else { session.insertLine = nil }
            } onCancellation: {
                session.insertLine = nil
            }
            .alert(session.insertLocked.map { Strings.passwordTitle($0.url.lastPathComponent) } ?? "", isPresented: Binding(get: { session.insertLocked != nil }, set: { if !$0 { session.insertLocked = nil } }), presenting: session.insertLocked) { l in
                SecureField(Strings.password, text: $password)
                Button(Strings.cancel, role: .cancel) {
                    password = ""
                    session.insertLine = nil
                }
                // The open-document prompt's word, as Android's (it reuses that prompt).
                Button(Strings.open) {
                    let p = password
                    password = ""
                    session.insertFile(l.url, after: l.after, password: p)
                }
            } message: { l in
                Text(l.wrong ? Strings.passwordWrong : Strings.passwordBody)
            }
    }
}

/// Select, and Done while selecting: pages picked for their commands.
struct SelectButton: View {
    @Bindable var session: ReaderSession
    /// Its height where it's tapped (the iPad sidebar's row; the sheet's bar sizes its own).
    var height: CGFloat?

    var body: some View {
        if session.isEditable {
            Button {
                var t = Transaction()
                t.disablesAnimations = true
                withTransaction(t) { session.selectingPages.toggle() }
            } label: {
                Text(session.selectingPages ? Strings.done : Strings.select)
                    .frame(minHeight: height)
                    .contentShape(.rect)
            }
            .fontWeight(session.selectingPages ? .semibold : .regular)
            .accessibilityIdentifier("select-pages")
        }
    }
}

/// The selected pages' commands, under the thumbnails: Rotate (a quarter turn clockwise), Extract
/// (a new PDF, put where the reader picks), Delete, in the danger colour (not there with every page
/// picked: a document keeps a page), and More: Rotate left and Duplicate pages. Each is one step to
/// undo. Inserts are the header's +.
struct PageActions: View {
    let session: ReaderSession

    var body: some View {
        let pages = session.selectedPages.sorted()
        if session.isEditable {
            HStack(spacing: 0) {
                BarButton(Strings.rotate, "rotate.right") { session.rotatePages(pages, by: 90) }
                BarButton(Strings.extract, "doc.badge.arrow.up") { session.extractPages(pages) }
                if pages.count < session.document.pageCount {
                    Button { session.deletePages(pages) } label: { BarLabel(Strings.delete, "trash", danger: true) }
                }
                Menu {
                    Button(Strings.rotateLeft, systemImage: "rotate.left") { session.rotatePages(pages, by: -90) }
                    Button(Strings.duplicatePages, systemImage: "plus.square.on.square") { session.duplicatePages(pages) }
                } label: {
                    BarLabel(Strings.more, "ellipsis.circle")
                }
                .menuOrder(.fixed)
                .accessibilityIdentifier("pages-more")
            }
            .padding(.horizontal, 6)
            .frame(height: ToolBar.height)
            .contentShape(.capsule)
            .surface(in: .capsule)
            .padding(.horizontal, 16)
        }
    }
}

/// Extract's new file, offered to put where the reader picks.
struct ExtractedMover: ViewModifier {
    @Bindable var session: ReaderSession

    func body(content: Content) -> some View {
        content.fileMover(isPresented: Binding(get: { session.extracted != nil }, set: { if !$0 { session.extracted = nil } }), file: session.extracted) { _ in }
    }
}

/// The thumbnails; `current` (the page the reader is on) is ringed and kept in view. Selecting,
/// a tap picks pages instead of going there; `picked`, the pages picked; `line`, an insert's gap
/// (after that page); `sidebar`, the iPad's sidebar's larger thumbnails, as many to a row as fit.
struct ThumbnailGrid: UIViewControllerRepresentable {
    @Environment(\.pageTheme) private var pageTheme
    let session: ReaderSession
    let current: Int
    var selecting = false
    var picked: Set<Int> = []
    var line: Int?
    var sidebar = false
    let pick: (Int) -> Void
    func makeUIViewController(context: Context) -> ThumbnailController { ThumbnailController(session: session, theme: pageTheme, sidebar: sidebar, pick: pick) }
    func updateUIViewController(_ c: ThumbnailController, context: Context) {
        c.setPageTheme(pageTheme)
        c.setCurrent(current)
        c.setSelecting(selecting)
        c.setPicked(picked)
        c.setLine(line)
    }
}

@MainActor
final class ThumbnailController: UICollectionViewController {
    private let session: ReaderSession
    private let pick: (Int) -> Void
    private let store = TileStore(budget: 24 << 20, workers: 2, name: "thumbnails")
    private var current: Int
    private var pageTheme: PageTheme
    /// A thumbnail's width: the sheet's, or the sidebar's (one to a row in its default 280 points,
    /// two from 324, three from 476).
    private let width: CGFloat
    static let sheetWidth: CGFloat = 104
    static let sidebarWidth: CGFloat = 140
    private let sidebar: Bool
    /// Select as asked (applied once the view is in, if asked before).
    private var selectingWanted = false
    /// An insert's gap, in the text colour, after page `lineAfter`.
    private let line = UIView()
    private var lineAfter: Int?

    init(session: ReaderSession, theme: PageTheme, sidebar: Bool = false, pick: @escaping (Int) -> Void) {
        self.pageTheme = theme
        self.session = session
        self.sidebar = sidebar
        self.pick = pick
        current = session.currentPage
        width = sidebar ? Self.sidebarWidth : Self.sheetWidth
        let layout = UICollectionViewFlowLayout()
        layout.itemSize = CGSize(width: width, height: width * 1.414 + 24)
        layout.minimumInteritemSpacing = 12
        layout.minimumLineSpacing = 16
        layout.sectionInset = UIEdgeInsets(top: 16, left: 16, bottom: 24, right: 16)
        super.init(collectionViewLayout: layout)
    }

    required init?(coder: NSCoder) { fatalError() }

    deinit { store.shutdown() }

    override func viewDidLoad() {
        super.viewDidLoad()
        collectionView.backgroundColor = .clear
        // The sheet's thumbnails fade into its foot rather than being cut at its corners.
        if !sidebar { collectionView.bottomEdgeEffect.style = .soft }
        collectionView.allowsMultipleSelectionDuringEditing = true
        collectionView.allowsFocus = true
        collectionView.register(ThumbnailCell.self, forCellWithReuseIdentifier: "t")
        // A long press opens a page's menu; moving from the lift drags (the picked pages, selecting).
        installsStandardGestureForInteractiveMovement = false
        collectionView.dragInteractionEnabled = true
        collectionView.dragDelegate = self
        collectionView.dropDelegate = self
        line.backgroundColor = .label
        line.layer.cornerRadius = 1.5
        line.layer.zPosition = 1
        line.isHidden = true
        line.isUserInteractionEnabled = false
        collectionView.addSubview(line)
        let secondary = UITapGestureRecognizer()
        secondary.buttonMaskRequired = .secondary
        secondary.cancelsTouchesInView = false
        secondary.delegate = self
        collectionView.addGestureRecognizer(secondary)
        store.onReady = { [weak self] batch in
            guard let self else { return }
            for (key, image) in batch where key.theme == self.pageTheme && key.rev == self.session.revision(of: key.page) {
                (self.collectionView.cellForItem(at: IndexPath(item: key.page, section: 0)) as? ThumbnailCell)?.set(image, page: key.page)
            }
        }
        NotificationCenter.default.addObserver(self, selector: #selector(redrawn(_:)), name: .pagesRedrawn, object: session)
        NotificationCenter.default.addObserver(self, selector: #selector(trim), name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        NotificationCenter.default.addObserver(self, selector: #selector(trim), name: UIApplication.didEnterBackgroundNotification, object: nil)
    }

    /// An edit redrew pages: those on screen are rendered again, each showing its old image until
    /// the new one is in.
    @objc private func redrawn(_ n: Notification) {
        guard let pages = n.userInfo?["pages"] as? Set<Int> else { return }
        if n.userInfo?["moved"] as? Bool == true {
            // Pages added, removed, turned or reordered: every thumbnail made again, those on screen
            // keeping their images until the new ones are in; the selection as the session has it.
            // The same number of pages (turned, reordered): the cells on screen made again in place
            // (a reload as a dragged thumbnail lands would be lost).
            reloading = true
            if collectionView.numberOfItems(inSection: 0) == session.document.pageCount {
                collectionView.reconfigureItems(at: collectionView.indexPathsForVisibleItems)
            } else {
                collectionView.reloadData()
            }
            collectionView.layoutIfNeeded()
            reloading = false
            for ip in collectionView.indexPathsForSelectedItems ?? [] where !session.selectedPages.contains(ip.item) {
                collectionView.deselectItem(at: ip, animated: false)
            }
            for p in session.selectedPages where p < session.document.pageCount {
                collectionView.selectItem(at: IndexPath(item: p, section: 0), animated: false, scrollPosition: [])
            }
            return
        }
        for ip in collectionView.indexPathsForVisibleItems where pages.contains(ip.item) { request(ip.item) }
    }

    func setPageTheme(_ theme: PageTheme) {
        guard theme != pageTheme else { return }
        pageTheme = theme
        guard isViewLoaded else { return }
        store.cancel { $0.theme == theme }
        store.purge { $0.theme == theme }
        collectionView.reloadData()
        if isEditing { setPicked(session.selectedPages) }
    }

    private func key(_ page: Int) -> TileStore.Key {
        Tiles.previewKey(page, rev: session.revision(of: page), theme: pageTheme)
    }

    /// The thumbnails are being made again after pages moved (cells keep what they show till then).
    private var reloading = false

    /// Select on or off: a tap picks pages.
    func setSelecting(_ on: Bool) {
        selectingWanted = on
        guard isViewLoaded, isEditing != on else { return }
        isEditing = on
        if !on { for ip in collectionView.indexPathsForSelectedItems ?? [] { collectionView.deselectItem(at: ip, animated: false) } }
        for case let cell as ThumbnailCell in collectionView.visibleCells { cell.setSelecting(on) }
        if on { setPicked(session.selectedPages) }
    }

    /// The picks as the session has them (Select all, an outline section, a menu's Select); the
    /// first in view when the picks start.
    func setPicked(_ picked: Set<Int>) {
        guard isViewLoaded, isEditing else { return }
        let shown = Set((collectionView.indexPathsForSelectedItems ?? []).map(\.item))
        guard shown != picked else { return }
        let count = session.document.pageCount
        for p in shown.subtracting(picked) { collectionView.deselectItem(at: IndexPath(item: p, section: 0), animated: false) }
        for p in picked.subtracting(shown) where p < count { collectionView.selectItem(at: IndexPath(item: p, section: 0), animated: false, scrollPosition: []) }
        if shown.isEmpty, let first = picked.min(), first < count, !collectionView.indexPathsForVisibleItems.contains(IndexPath(item: first, section: 0)) {
            collectionView.scrollToItem(at: IndexPath(item: first, section: 0), at: .centeredVertically, animated: false)
        }
    }

    /// Draws an insert's gap after page `after` (nil: none), brought into view.
    func setLine(_ after: Int?) {
        guard isViewLoaded, lineAfter != after else { return }
        lineAfter = after
        placeLine()
        if let after, after < session.document.pageCount {
            collectionView.scrollToItem(at: IndexPath(item: after, section: 0), at: [], animated: false)
        }
    }

    /// The line between the page and the next on its row (at its trailing side when last on a row).
    private func placeLine() {
        let count = session.document.pageCount
        guard let a = lineAfter, a < count, let f = collectionView.layoutAttributesForItem(at: IndexPath(item: a, section: 0))?.frame else {
            line.isHidden = true
            return
        }
        var x = f.maxX + 6
        if a + 1 < count, let n = collectionView.layoutAttributesForItem(at: IndexPath(item: a + 1, section: 0))?.frame, abs(n.minY - f.minY) < 1 { x = (f.maxX + n.minX) / 2 }
        line.frame = CGRect(x: x - 1.5, y: f.minY, width: 3, height: f.height - 24)
        line.isHidden = false
    }

    override func viewWillLayoutSubviews() {
        super.viewWillLayoutSubviews()
        guard sidebar, let layout = collectionViewLayout as? UICollectionViewFlowLayout else { return }
        // The sidebar's rows, as many thumbnails as fit (one at its default width), centred with
        // the sheet's gap between them rather than spread to its edges as it's dragged wider.
        let w = collectionView.bounds.width, gap = layout.minimumInteritemSpacing
        let n = max(1, ((w - 32 + gap) / (width + gap)).rounded(.down))
        let side = max(16, ((w - n * width - (n - 1) * gap) / 2).rounded(.down))
        guard layout.sectionInset.left != side else { return }
        layout.sectionInset.left = side
        layout.sectionInset.right = side
    }

    override func viewDidLayoutSubviews() {
        super.viewDidLayoutSubviews()
        if lineAfter != nil { placeLine() }
    }

    /// Only the thumbnails on screen stay.
    @objc private func trim() {
        let shown = Set(collectionView.indexPathsForVisibleItems.map { key($0.item) })
        store.purge { shown.contains($0) }
    }

    /// Rings `page` instead, and scrolls to it, at once, if it's out of view.
    func setCurrent(_ page: Int) {
        guard page != current, isViewLoaded else { return }
        let old = current
        current = page
        for ip in collectionView.indexPathsForVisibleItems where ip.item == old || ip.item == page {
            (collectionView.cellForItem(at: ip) as? ThumbnailCell)?.setCurrent(ip.item == page)
        }
        let ip = IndexPath(item: page, section: 0)
        if let cell = collectionView.cellForItem(at: ip), collectionView.bounds.inset(by: collectionView.adjustedContentInset).contains(cell.frame) { return }
        collectionView.scrollToItem(at: ip, at: .centeredVertically, animated: false)
    }

    override func viewWillAppear(_ animated: Bool) {
        super.viewWillAppear(animated)
        if selectingWanted != isEditing { setSelecting(selectingWanted) }
        collectionView.layoutIfNeeded()
        let first = isEditing ? session.selectedPages.min().map { min($0, session.document.pageCount - 1) } : nil
        collectionView.scrollToItem(at: IndexPath(item: first ?? session.currentPage, section: 0), at: .centeredVertically, animated: false)
    }

    override func collectionView(_ cv: UICollectionView, numberOfItemsInSection section: Int) -> Int { session.document.pageCount }

    override func collectionView(_ cv: UICollectionView, cellForItemAt ip: IndexPath) -> UICollectionViewCell {
        let cell = cv.dequeueReusableCell(withReuseIdentifier: "t", for: ip) as! ThumbnailCell
        let page = ip.item
        let size = session.sizes[page]
        let fit = min(width / size.width, width * 1.414 / size.height)
        cell.show(page: page, size: CGSize(width: size.width * fit, height: size.height * fit), current: page == current, theme: pageTheme, keepImage: reloading)
        cell.setSelecting(cv.isEditing)
        if let image = store.cached(key(page)) {
            cell.set(image, page: page)
        } else {
            request(page)
        }
        return cell
    }

    /// Page `page`'s thumbnail, rendered from the document as edited, under its revision.
    private func request(_ page: Int) {
        let size = session.sizes[page]
        let fit = min(width / size.width, width * 1.414 / size.height)
        let s = fit * (view.window?.screen.scale ?? 3)
        // Whole pixels: a part-covered last pixel carries the paper colour (a hairline).
        let rect = CGRect(x: 0, y: 0, width: (size.width * s).rounded(.down), height: (size.height * s).rounded(.down))
        let doc = session.pagesDocument, k = key(page)
        store.request(k, priority: Double(abs(page - current))) {
            doc.render(page: page, scale: s, rect: rect, cancel: $0, theme: k.theme)
        }
    }

    override func collectionView(_ cv: UICollectionView, didSelectItemAt ip: IndexPath) {
        if cv.isEditing {
            session.selectedPages.insert(ip.item)
            return
        }
        cv.deselectItem(at: ip, animated: false)
        pick(ip.item)
    }

    override func collectionView(_ cv: UICollectionView, didDeselectItemAt ip: IndexPath) {
        session.selectedPages.remove(ip.item)
    }

    // The pointer's Shift- and Command-click and a two-finger drag pick several pages, Select on.
    override func collectionView(_ cv: UICollectionView, shouldBeginMultipleSelectionInteractionAt ip: IndexPath) -> Bool { session.isEditable }

    override func collectionView(_ cv: UICollectionView, didBeginMultipleSelectionInteractionAt ip: IndexPath) {
        session.selectingPages = true
        setSelecting(true)
    }

    // MARK: Page menu

    /// A long press: the page's menu under its preview. Selecting, the menu is the picked pages',
    /// the pressed page joining them first (touch adds to the picks; it never replaces them).
    override func collectionView(_ cv: UICollectionView, contextMenuConfigurationForItemsAt ips: [IndexPath], point: CGPoint) -> UIContextMenuConfiguration? {
        guard session.isEditable, let page = ips.first?.item else { return nil }
        return UIContextMenuConfiguration(identifier: page as NSNumber, previewProvider: nil) { [weak self] _ in self?.menu(page) }
    }

    override func collectionView(_ cv: UICollectionView, contextMenuConfiguration c: UIContextMenuConfiguration, highlightPreviewForItemAt ip: IndexPath) -> UITargetedPreview? {
        (cv.cellForItem(at: ip) as? ThumbnailCell).map { UITargetedPreview(view: $0.paperView) }
    }

    override func collectionView(_ cv: UICollectionView, contextMenuConfiguration c: UIContextMenuConfiguration, dismissalPreviewForItemAt ip: IndexPath) -> UITargetedPreview? {
        (cv.cellForItem(at: ip) as? ThumbnailCell).map { UITargetedPreview(view: $0.paperView) }
    }

    /// Titled "Page 4" or "3 pages": Rotate right, Rotate left, Duplicate, Extract…, Select (not
    /// selecting), then Delete in red (not there for every page). The bar's commands, all in one list.
    /// The pointer's secondary click has the desktop's rule: on a page not picked, it becomes the
    /// only one picked.
    private func menu(_ page: Int) -> UIMenu {
        let s = session
        if secondaryClick, !(collectionView.isEditing && s.selectedPages.contains(page)) {
            s.selectingPages = true
            s.selectedPages = [page]
            setSelecting(true)
        }
        let selecting = collectionView.isEditing
        if selecting { join(page) }
        let pages = selecting ? s.selectedPages.sorted() : [page]
        var items: [UIMenuElement] = [
            UIAction(title: Strings.rotateRight, image: UIImage(systemName: "rotate.right")) { _ in s.rotatePages(pages, by: 90) },
            UIAction(title: Strings.rotateLeft, image: UIImage(systemName: "rotate.left")) { _ in s.rotatePages(pages, by: -90) },
            UIAction(title: Strings.duplicatePages, image: UIImage(systemName: "plus.square.on.square")) { _ in s.duplicatePages(pages) },
            UIAction(title: Strings.extractMore, image: UIImage(systemName: "doc.badge.arrow.up")) { _ in s.extractPages(pages) },
        ]
        if !selecting {
            items.append(UIAction(title: Strings.select, image: UIImage(systemName: "checkmark.circle")) { _ in
                s.selectingPages = true
                s.selectedPages = [page]
            })
        }
        if pages.count < s.document.pageCount {
            items.append(UIMenu(options: .displayInline, children: [
                UIAction(title: Strings.delete, image: UIImage(systemName: "trash"), attributes: .destructive) { _ in s.deletePages(pages) },
            ]))
        }
        return UIMenu(title: pages.count == 1 ? Strings.page(pages[0] + 1) : Strings.pageCount(pages.count), children: items)
    }

    /// The press under way is the pointer's secondary button (seen as it starts, before the menu's
    /// asked for).
    private var secondaryAt: TimeInterval = 0
    private var secondaryClick: Bool { ProcessInfo.processInfo.systemUptime - secondaryAt < 0.6 }

    /// Selecting, page `page` picked too.
    private func join(_ page: Int) {
        guard !session.selectedPages.contains(page) else { return }
        session.selectedPages.insert(page)
        collectionView.selectItem(at: IndexPath(item: page, section: 0), animated: false, scrollPosition: [])
    }
}

extension ThumbnailController: UIGestureRecognizerDelegate {
    func gestureRecognizer(_ g: UIGestureRecognizer, shouldReceive event: UIEvent) -> Bool {
        if event.buttonMask.contains(.secondary) { secondaryAt = ProcessInfo.processInfo.systemUptime }
        return true
    }

    func gestureRecognizer(_ g: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer) -> Bool { true }
}

// MARK: Dragging to reorder

extension ThumbnailController: UICollectionViewDragDelegate, UICollectionViewDropDelegate {
    /// Moving from the lift: the page, or selecting, every picked page (the pressed one joining).
    func collectionView(_ cv: UICollectionView, itemsForBeginning drag: UIDragSession, at ip: IndexPath) -> [UIDragItem] {
        guard session.isEditable else { return [] }
        let page = ip.item
        if cv.isEditing { join(page) }
        let pages = cv.isEditing ? session.selectedPages.sorted() : [page]
        drag.localContext = pages
        return pages.map { p in
            let item = UIDragItem(itemProvider: NSItemProvider())
            item.localObject = p
            if p != page, let cell = cv.cellForItem(at: IndexPath(item: p, section: 0)) as? ThumbnailCell, let snap = cell.paperView.snapshotView(afterScreenUpdates: false) {
                item.previewProvider = { UIDragPreview(view: snap) }
            }
            return item
        }
    }

    func collectionView(_ cv: UICollectionView, dragPreviewParametersForItemAt ip: IndexPath) -> UIDragPreviewParameters? {
        guard let cell = cv.cellForItem(at: ip) as? ThumbnailCell else { return nil }
        let p = UIDragPreviewParameters()
        p.visiblePath = UIBezierPath(rect: cell.paperView.frame)
        return p
    }

    func collectionView(_ cv: UICollectionView, canHandle drop: UIDropSession) -> Bool { session.isEditable && drop.localDragSession?.localContext is [Int] }

    func collectionView(_ cv: UICollectionView, dropSessionDidUpdate drop: UIDropSession, withDestinationIndexPath ip: IndexPath?) -> UICollectionViewDropProposal {
        guard session.isEditable, drop.localDragSession?.localContext is [Int] else { return UICollectionViewDropProposal(operation: .forbidden) }
        return UICollectionViewDropProposal(operation: .move, intent: .insertAtDestinationIndexPath)
    }

    /// The pages put where they're dropped, in their order: one step to undo. One page moves
    /// in place at once (the cell where it lands); several as the edit lands.
    func collectionView(_ cv: UICollectionView, performDropWith c: UICollectionViewDropCoordinator) {
        guard session.isEditable, let pages = c.session.localDragSession?.localContext as? [Int] else { return }
        let count = session.document.pageCount
        let to = c.destinationIndexPath.map { min($0.item, count - 1) } ?? count - pages.count
        if pages.count == 1, let item = c.items.first, let from = item.sourceIndexPath, from.item != to {
            let dest = IndexPath(item: to, section: 0)
            cv.performBatchUpdates { cv.moveItem(at: from, to: dest) }
            c.drop(item.dragItem, toItemAt: dest)
        }
        session.movePages(pages, to: to)
    }
}

private final class ThumbnailCell: UICollectionViewCell {
    private let paper = UIView()
    private let image = CALayer()
    private let number = UILabel()
    /// Selecting, a picked page's mark (the accent).
    private let check = UIImageView(image: UIImage(systemName: "checkmark.circle.fill"))
    private var page = -1
    private var selecting = false
    private var current = false
    /// The page itself (the menu's preview, a drag's).
    var paperView: UIView { paper }

    override var isSelected: Bool {
        didSet { if isSelected != oldValue { mark() } }
    }

    override init(frame: CGRect) {
        super.init(frame: frame)
        paper.layer.shadowColor = UIColor.black.cgColor
        paper.layer.shadowOpacity = 0.12
        paper.layer.shadowRadius = 2
        paper.layer.shadowOffset = CGSize(width: 0, height: 1)
        image.isOpaque = true
        paper.layer.addSublayer(image)
        // The reader's text size, up to what the strip under the page holds (the cell says its page).
        number.font = UIFontMetrics(forTextStyle: .caption1).scaledFont(for: .monospacedDigitSystemFont(ofSize: 12, weight: .regular))
        number.adjustsFontForContentSizeCategory = true
        number.maximumContentSizeCategory = .extraExtraLarge
        number.textColor = .secondaryLabel
        number.textAlignment = .center
        contentView.addSubview(paper)
        contentView.addSubview(number)
        ThemeColor.observe(self) { [unowned self] in
            check.tintColor = Palette.accent
            mark()
        }
        check.backgroundColor = .white
        check.layer.cornerRadius = 11
        check.isHidden = true
        contentView.addSubview(check)
        isAccessibilityElement = true
        accessibilityTraits = .button
    }

    required init?(coder: NSCoder) { fatalError() }

    func show(page: Int, size: CGSize, current: Bool, theme: PageTheme, keepImage: Bool = false) {
        self.page = page
        let w = contentView.bounds.width
        // On whole pixels: an edge between two blends the image with the paper under it.
        let k = max(traitCollection.displayScale, 1)
        let snap = { (v: CGFloat) in (v * k).rounded() / k }
        let frame = CGRect(x: snap((w - size.width) / 2), y: snap(contentView.bounds.height - 24 - size.height), width: snap(size.width), height: snap(size.height))
        let kept = keepImage && paper.bounds.size == frame.size
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        paper.backgroundColor = theme.paperColor
        paper.frame = frame
        paper.layer.shadowPath = UIBezierPath(rect: paper.bounds).cgPath
        image.frame = paper.bounds
        if !kept {
            image.contents = nil
            image.backgroundColor = nil
        }
        check.frame = CGRect(x: paper.frame.maxX - 26, y: paper.frame.maxY - 26, width: 22, height: 22)
        CATransaction.commit()
        setCurrent(current)
        number.frame = CGRect(x: 0, y: contentView.bounds.height - 20, width: w, height: 20)
        number.text = "\(page + 1)"
        accessibilityLabel = Strings.page(page + 1)
    }

    func setCurrent(_ current: Bool) {
        self.current = current
        mark()
    }

    func setSelecting(_ on: Bool) {
        selecting = on
        mark()
    }

    /// The current page ringed; selecting, a picked page ringed in the accent, with its mark.
    private func mark() {
        let picked = selecting && isSelected
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        paper.layer.borderColor = picked ? Palette.accent.resolvedColor(with: traitCollection).cgColor : Palette.current.resolvedColor(with: traitCollection).cgColor
        paper.layer.borderWidth = picked ? 3 : current ? 2 : 0
        check.isHidden = !picked
        CATransaction.commit()
        accessibilityTraits = picked || (!selecting && current) ? [.button, .selected] : .button
    }

    func set(_ r: RenderedImage, page: Int) {
        guard page == self.page else { return }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        image.contents = r.image
        image.backgroundColor = r.solid
        CATransaction.commit()
    }
}