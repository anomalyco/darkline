import SwiftUI

/// The iPad's sidebar: the pages as thumbnails or the outline, beside the pages. A tap goes there.
/// Select picks pages (or the pointer's Shift- and Command-click, or a two-finger drag) for Rotate,
/// Extract and Delete, in a bar at its foot; a long press opens a page's menu, and dragging from it
/// reorders; the keyboard deletes and turns them too. The + inserts after the last page picked
/// (else the current one).
struct DocumentSidebar: View {
    static let width: CGFloat = 300
    @Bindable var session: ReaderSession
    @SceneStorage("sidebar-tab") private var tab = SideTab.pages

    private var thumbnails: Bool { tab == .pages || (tab == .outline && session.outline.isEmpty) || (tab == .layers && !session.hasLayers) || session.selectingPages }

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 8) {
                if session.selectingPages {
                    SelectAllButton(session: session)
                    Text(session.selectedPages.isEmpty ? Strings.selectPages : Strings.pageCount(session.selectedPages.count))
                        .font(.headline)
                        .monospacedDigit()
                        .lineLimit(1)
                        .frame(maxWidth: .infinity)
                } else {
                    SideTabPicker(tab: $tab, outline: !session.outline.isEmpty, layers: session.hasLayers)
                }
                if thumbnails {
                    InsertMenu(session: session) { session.onScan?() }
                        .frame(width: 44, height: 44)
                    SelectButton(session: session).frame(minHeight: 44)
                }
            }
            .padding(.horizontal, 16)
            .padding(.vertical, 4)
            .frame(minHeight: 52)
            if thumbnails {
                ThumbnailGrid(session: session, current: session.currentPage, selecting: session.selectingPages, picked: session.selectedPages, line: session.insertLine) { session.go(to: .page($0, nil)) }
                    .ignoresSafeArea(edges: .bottom)
                    .safeAreaInset(edge: .bottom) {
                        if session.selectingPages, !session.selectedPages.isEmpty { PageActions(session: session).padding(.bottom, 8) }
                    }
            } else if tab == .notes {
                NotesList(session: session) { session.surface?.notes.reveal($0) }
            } else if tab == .layers {
                LayersList(session: session)
            } else {
                OutlineList(session: session, pick: { session.go(to: $0) }, select: { pages in
                    tab = .pages
                    session.pick(section: pages)
                })
            }
        }
        .background(Color(.secondarySystemBackground).ignoresSafeArea())
        // Layers kept from another document that has none: Pages, with its tab picked.
        .onAppear { if tab == .layers, !session.hasLayers { tab = .pages } }
        .modifier(ExtractedMover(session: session))
        .modifier(InsertFileFlow(session: session))
    }
}
