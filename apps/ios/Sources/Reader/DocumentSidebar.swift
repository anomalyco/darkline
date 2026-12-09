import SwiftUI
import UIKit

/// The iPad's sidebar: the pages as thumbnails or the outline, beside the pages. A tap goes there.
/// Select picks pages (or the pointer's Shift- and Command-click, or a two-finger drag) for Rotate,
/// Extract and Delete, in a bar at its foot; a long press opens a page's menu, and dragging from it
/// reorders; the keyboard deletes and turns them too. The + inserts after the last page picked
/// (else the current one). Its trailing edge drags it wider (more thumbnails to a row) or narrower.
struct DocumentSidebar: View {
    /// One thumbnail to a row, as the desktop's sidebar, with room for the tabs' words.
    static let width: CGFloat = 280
    static let minWidth: CGFloat = 240
    /// Three thumbnails to a row (`ThumbnailController.sidebarWidth`).
    static let maxWidth: CGFloat = 520
    /// What the pages keep beside it, at the least: half an 11-inch iPad held upright.
    static let pagesRoom: CGFloat = 420
    /// The window's (scene's) width as dragged.
    static let widthKey = "sidebar-width"

    /// The width asked for (dragged, kept for the window) as it fits a screen `screen` wide.
    static func width(_ asked: Double, screen: CGFloat) -> CGFloat {
        let most = screen > 0 ? max(minWidth, min(maxWidth, screen - pagesRoom)) : maxWidth
        return min(max(CGFloat(asked), minWidth), most).rounded()
    }

    @Bindable var session: ReaderSession
    @SceneStorage("sidebar-tab") private var tab = SideTab.pages

    private var thumbnails: Bool { tab == .pages || (tab == .outline && session.outline.isEmpty) || (tab == .layers && !session.hasLayers) || session.selectingPages }

    var body: some View {
        VStack(spacing: 0) {
            // The tabs have the sidebar's whole width, whichever is picked; picking pages, their count
            // takes their place.
            Group {
                if session.selectingPages {
                    Text(session.selectedPages.isEmpty ? Strings.selectPages : Strings.pageCount(session.selectedPages.count))
                        .font(.headline)
                        .monospacedDigit()
                        .lineLimit(1)
                } else {
                    SideTabPicker(tab: $tab, outline: !session.outline.isEmpty, layers: session.hasLayers)
                        .controlSize(.large)
                }
            }
            .padding(.horizontal, 12)
            .frame(maxWidth: .infinity, minHeight: 52)
            if thumbnails {
                // The pages' own commands, over them as Notes has its search field.
                HStack(spacing: 8) {
                    if session.selectingPages { SelectAllButton(session: session) }
                    Spacer(minLength: 0)
                    InsertMenu(session: session) { session.onScan?() }
                        .frame(width: 44, height: 44)
                    SelectButton(session: session).frame(minHeight: 44)
                }
                .padding(.horizontal, 16)
                ThumbnailGrid(session: session, current: session.currentPage, selecting: session.selectingPages, picked: session.selectedPages, line: session.insertLine, sidebar: true) { session.go(to: .page($0, nil)) }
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

/// The sidebar's edge, over its hairline: a finger or the pointer (which shows the resize beam
/// there) drags it to `resize` the sidebar 1:1, landing at once (the pages re-laid out as it goes);
/// VoiceOver adjusts it a thumbnail's width at a time. `width`: the sidebar's, as shown.
struct SidebarEdge: UIViewRepresentable {
    let width: CGFloat
    let resize: (CGFloat) -> Void

    func makeUIView(context: Context) -> SidebarEdgeView { SidebarEdgeView() }

    func updateUIView(_ v: SidebarEdgeView, context: Context) {
        v.width = width
        v.resize = resize
    }
}

final class SidebarEdgeView: UIView, UIPointerInteractionDelegate {
    var width: CGFloat = 0
    var resize: (CGFloat) -> Void = { _ in }
    private var start: CGFloat = 0

    init() {
        super.init(frame: .zero)
        addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(dragged)))
        addInteraction(UIPointerInteraction(delegate: self))
        isAccessibilityElement = true
        accessibilityTraits = .adjustable
        accessibilityLabel = Strings.resizeSidebar
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Toward the pages is wider (right, or left in a right-to-left layout).
    private var outward: CGFloat { effectiveUserInterfaceLayoutDirection == .rightToLeft ? -1 : 1 }

    @objc private func dragged(_ g: UIPanGestureRecognizer) {
        if g.state == .began { start = width }
        resize(start + g.translation(in: window).x * outward)
    }

    override func accessibilityIncrement() { resize(width + 150) }
    override func accessibilityDecrement() { resize(width - 150) }

    func pointerInteraction(_ i: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        let s = UIPointerStyle(shape: .verticalBeam(length: 22), constrainedAxes: [])
        s.accessories = [.arrow(.left), .arrow(.right)]
        return s
    }
}