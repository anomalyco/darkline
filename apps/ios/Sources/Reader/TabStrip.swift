import SwiftUI
import UniformTypeIdentifiers

/// The iPad's reader: the active tab's document, under the strip of the window's tabs once there
/// are two or more (with one, the reader is as it was before tabs). One screen goes on from tab to
/// tab (rebuilding it, its bars and sidebar, took about 100 ms a switch), its pages swapped for the
/// tab's own, kept while it's loaded (`TabSurface`), so switching shows its page as it was, at once.
struct TabbedReader: View {
    @Bindable var tabs: WindowTabs
    let window: WindowModel
    @Environment(\.openWindow) private var openWindow
    @State private var size = CGSize.zero
    @State private var renamingGroup: GroupRenameRequest?

    /// The vertical rail needs an iPad held sideways, at least 840 points wide and wider than tall.
    private var verticalEligible: Bool { size.width >= 840 && size.width > size.height }
    private var railShown: Bool { verticalEligible && tabs.strip.layout.vertical && tabs.stripShown }

    private var layout: some View {
        HStack(spacing: 0) {
            if railShown {
                VerticalTabRail(tabs: tabs, renameGroup: { renamingGroup = GroupRenameRequest(group: $0) }) { id in
                    tabs.moveToNewWindow(id) { openWindow(value: $0) }
                }
            }
            content
        }
        // Under the top bar, which stays where it is as the strip comes and goes; with the rail beside
        // the pages, the strip is not on top.
        .safeAreaInset(edge: .top, spacing: 0) {
            if !railShown, tabs.stripShown {
                TabStrip(tabs: tabs, renameGroup: { renamingGroup = GroupRenameRequest(group: $0) }) { id in
                    tabs.moveToNewWindow(id) { openWindow(value: $0) }
                }
            }
        }
    }

    var body: some View {
        layout
            .onGeometryChange(for: CGSize.self) { $0.size } action: { size = $0 }
            .sheet(item: $renamingGroup) { RenameGroupSheet(request: $0, tabs: tabs) }
            .fileImporter(isPresented: $tabs.picking, allowedContentTypes: FileName.openDocumentTypes) { r in
                if case let .success(url) = r { window.open(url: url) } else { tabs.openGroup = nil }
            }
            // Closing a tab with unsaved changes (×, ⌘W, Close other tabs once a tab, Back with one):
            // the question Back asks on the phone.
            .alert(Strings.saveChanges(tabs.asking.map(tabs.title) ?? ""), isPresented: Binding(get: { tabs.asking != nil }, set: { _ in })) {
                Button(Strings.save) { tabs.answer(.save) }
                    .accessibilityIdentifier("close-save")
                Button(Strings.dontSave, role: .destructive) { tabs.answer(.dontSave) }
                    .accessibilityIdentifier("close-dont-save")
                Button(Strings.cancel, role: .cancel) { tabs.answer(.cancel) }
                    .accessibilityIdentifier("close-cancel")
            } message: {
                Text(Strings.saveChangesAbout)
            }
            // Left by Back (its swipe too), not covered by the scanner: as the tabs decide.
            .onDisappear { if !tabs.shown { tabs.left() } }
    }

    @ViewBuilder private var content: some View {
        if let s = tabs.current {
            ReaderScreen(session: s, tabs: tabs, tabsOnTop: !railShown)
        } else if let f = tabs.currentFailure, let id = tabs.strip.active {
            CantOpenView(failure: f) { window.open(url: $0, tab: id) }
                .focusedSceneValue(\.tabs, tabs)
        } else {
            // A tab's document opening (first shown since a restore): the canvas, its title in the bar.
            Color(Palette.canvas)
                .ignoresSafeArea()
                .navigationTitle(tabs.strip.active.map(tabs.title) ?? "")
                .navigationBarTitleDisplayMode(.inline)
                .focusedSceneValue(\.tabs, tabs)
        }
    }
}

extension FocusedValues {
    /// The focused window's tabs (the iPad's reader), for the View menu's tab commands.
    @Entry var tabs: WindowTabs?
}

/// The window's tabs, one row under the top bar (Safari's separate tab bar): each a document's
/// icon, its speaker while it plays or is muted (a tap mutes or unmutes it), and its title; the
/// active one has its × (a stray tap on another never closes it), an edited one a dot, and a
/// hairline between two inactive ones. They share the width from 220 down to 120 points (the
/// active one keeps 200, room for its title beside its icon and ×), then the row scrolls, the
/// active tab kept whole in the middle of it (never under its faded edges, All tabs or +), and All
/// tabs lists them. + opens a PDF in a new tab; touch and hold it for Recently Closed. Touch and
/// hold a tab for its menu; and drag to move it.
struct TabStrip: View {
    static let height: CGFloat = 44
    private static let widest: CGFloat = 220
    private static let narrowest: CGFloat = 120
    private static let activeNarrowest: CGFloat = 200
    /// A scroll edge's fade, kept clear of the tabs at either end.
    private static let fade: CGFloat = 16
    @Bindable var tabs: WindowTabs
    let renameGroup: (Tabs.View.Group) -> Void
    let moveToNewWindow: (UInt64) -> Void
    @State private var width: CGFloat = 0
    @State private var dragging: UInt64?

    var body: some View {
        let all = tabs.strip.tabs
        let room = width - Self.height * 2 - 8, n = CGFloat(max(all.count, 1))
        let even = min(Self.widest, room / n)
        let activeWidth = max(even, Self.activeNarrowest)
        let rest = n > 1 ? (room - activeWidth) / (n - 1) : even
        let overflow = rest < Self.narrowest
        let tabWidth = even >= Self.activeNarrowest ? even : max(rest, Self.narrowest)
        let active = all.firstIndex { $0.id == tabs.strip.active }
        HStack(spacing: 0) {
            ScrollViewReader { proxy in
                ScrollView(.horizontal) {
                    HStack(spacing: 0) {
                        ForEach(Array(all.enumerated()), id: \.element.id) { i, t in
                            TabItem(tab: t, index: i, count: all.count, active: i == active, tabs: tabs,
                                    group: t.group.flatMap { gid in tabs.strip.groups.first { $0.id == gid } },
                                    renameGroup: renameGroup, moveToNewWindow: moveToNewWindow)
                                .frame(width: i == active ? activeWidth : tabWidth)
                                // Between two inactive tabs, their boundary.
                                .overlay(alignment: .leading) {
                                    if i > 0, i != active, i - 1 != active { Rectangle().fill(.separator).frame(width: 1, height: 20) }
                                }
                                .id(t.id)
                                .onDrag {
                                    dragging = t.id
                                    return NSItemProvider(object: String(t.id) as NSString)
                                }
                                .onDrop(of: [.plainText], delegate: Reorder(target: i, tabs: tabs, dragging: $dragging))
                        }
                    }
                    .padding(.leading, overflow ? 0 : 4)
                }
                .scrollIndicators(.hidden)
                .scrollDisabled(!overflow)
                .contentMargins(.horizontal, overflow ? Self.fade : 0, for: .scrollContent)
                // A scroll edge fades the tabs rather than cutting them.
                .mask {
                    HStack(spacing: 0) {
                        LinearGradient(colors: [.clear, .black], startPoint: .leading, endPoint: .trailing).frame(width: overflow ? Self.fade : 0)
                        Color.black
                        LinearGradient(colors: [.black, .clear], startPoint: .leading, endPoint: .trailing).frame(width: overflow ? Self.fade : 0)
                    }
                }
                // The active tab in the middle, whole: as it's picked (the strip, All tabs, the keys,
                // wrapping round), moved, or the strip comes back or changes width.
                .onAppear { reveal(proxy) }
                .onChange(of: Focus(active: tabs.strip.active, index: active, width: width, overflow: overflow)) { _, _ in reveal(proxy) }
            }
            if overflow { allTabs }
            layoutButton
            newTab
        }
        .padding(.trailing, 4)
        .frame(height: Self.height)
        .frame(maxWidth: .infinity)
        .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { width = $0 }
        .surface(in: Rectangle())
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.tabs)
        .accessibilityAddTraits(.isTabBar)
        .accessibilityIdentifier("tab-strip")
    }

    private struct Focus: Equatable {
        let active: UInt64?
        let index: Int?
        let width: CGFloat
        let overflow: Bool
    }

    /// Once the row is laid out (a strip just made has no tabs' places yet).
    private func reveal(_ proxy: ScrollViewProxy) {
        guard let a = tabs.strip.active else { return }
        DispatchQueue.main.async { proxy.scrollTo(a, anchor: .center) }
    }

    /// Switch between the horizontal strip and the vertical rail (the rail itself when there is room).
    private var layoutButton: some View {
        let vertical = tabs.strip.layout.vertical
        return Button { tabs.setLayout(vertical: !vertical) } label: {
            Image(systemName: vertical ? "rectangle.split.2x1" : "rectangle.split.1x2")
                .frame(width: Self.height, height: Self.height)
                .contentShape(.rect)
        }
        .contentShape(.hoverEffect, .capsule)
        .hoverEffect(.highlight)
        .accessibilityLabel(vertical ? TabText.switchHorizontalTabs : TabText.switchVerticalTabs)
        .accessibilityIdentifier("tab-layout")
    }

    /// + : a PDF in a new tab; touch and hold, Recently Closed.
    @ViewBuilder private var newTab: some View {
        let closed = tabs.closedTitles
        Menu {
            if !closed.isEmpty {
                Section(Strings.recentlyClosed) {
                    ForEach(Array(closed.enumerated()), id: \.offset) { i, title in
                        Button(title) { tabs.reopen(i) }
                    }
                }
            }
        } label: {
            Image(systemName: "plus").frame(width: Self.height, height: Self.height).contentShape(.rect)
        } primaryAction: {
            tabs.pickDocument()
        }
        .menuOrder(.fixed)
        .contentShape(.hoverEffect, .capsule)
        .hoverEffect(.highlight)
        .accessibilityLabel(Strings.newTab)
        .accessibilityIdentifier("tab-new")
    }

    /// All tabs (only when they don't fit): every title, the active one checked, a speaker by those
    /// playing or muted.
    private var allTabs: some View {
        Menu {
            Picker(selection: Binding(get: { tabs.strip.active }, set: { if let id = $0 { tabs.select(id) } })) {
                ForEach(tabs.strip.tabs, id: \.id) { t in
                    Label(t.title, systemImage: TabVisual.symbol(t.audio)).tag(Optional(t.id))
                }
            } label: { EmptyView() }
                .pickerStyle(.inline)
        } label: {
            Image(systemName: "square.on.square").frame(width: Self.height, height: Self.height).contentShape(.rect)
        }
        .contentShape(.hoverEffect, .capsule)
        .hoverEffect(.highlight)
        .accessibilityLabel(Strings.allTabs)
        .accessibilityIdentifier("tab-all")
    }
}

/// One tab: its icon (the speaker while it plays or is muted), title, edited dot, and (active) ×.
/// One element for VoiceOver: its title and state, its place, selected when active, and Close,
/// Mute or Unmute, Move left and Move right as its actions.
private struct TabItem: View {
    let tab: Tabs.View.Tab
    let index: Int
    let count: Int
    let active: Bool
    let tabs: WindowTabs
    let group: Tabs.View.Group?
    let renameGroup: (Tabs.View.Group) -> Void
    let moveToNewWindow: (UInt64) -> Void

    var body: some View {
        HStack(spacing: 0) {
            icon
            HStack(spacing: 5) {
                if let group {
                    Circle()
                        .fill(TabGroupPalette.color(group.color))
                        .frame(width: 7, height: 7)
                }
                Text(tab.title)
                    .font(.subheadline.weight(active ? .semibold : .regular))
                    .lineLimit(1)
                    .truncationMode(.middle)
                if tab.edited { Circle().frame(width: 7, height: 7) }
            }
            .foregroundStyle(active ? .primary : .secondary)
            .frame(maxWidth: .infinity, alignment: .leading)
            if active {
                Button { tabs.close(tab.id) } label: {
                    Image(systemName: "xmark").font(.footnote.weight(.semibold)).frame(width: TabStrip.height, height: TabStrip.height).contentShape(.rect)
                }
                .foregroundStyle(.secondary)
                .hoverEffect(.highlight)
                .accessibilityIdentifier("tab-close")
            }
        }
        .frame(height: TabStrip.height)
        // The active tab's highlight: its cell's concentric capsule, one inset (4) in.
        .background { if active { Capsule().fill(.primary.opacity(0.1)).padding(4) } }
        .contentShape(.rect)
        .onTapGesture { tabs.select(tab.id) }
        .contentShape(.hoverEffect, Capsule().inset(by: 4))
        .hoverEffect(.highlight)
        .contextMenu {
            TabContextMenu(tab: tab, index: index, count: count, tabs: tabs, rename: renameGroup, moveToNewWindow: moveToNewWindow)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(spoken)
        .accessibilityValue(Strings.tabOf(index + 1, count))
        .accessibilityAddTraits(active ? [.isButton, .isSelected] : .isButton)
        .accessibilityAction { tabs.select(tab.id) }
        .accessibilityAction(named: Strings.closeTab) { tabs.close(tab.id) }
        .accessibilityActions {
            if tab.audio != nil {
                Button(tab.audio == .muted ? Strings.unmuteTab : Strings.muteTab) { tabs.mute(tab.id, tab.audio != .muted) }
            }
            if index > 0 { Button(Strings.moveTabLeft) { tabs.move(tab.id, to: index - 1) } }
            if index < count - 1 { Button(Strings.moveTabRight) { tabs.move(tab.id, to: index + 1) } }
        }
        .accessibilityIdentifier(["tab", tab.edited ? "edited" : nil, tab.audio?.rawValue].compactMap(\.self).joined(separator: ":"))
    }

    /// The document's icon; while it plays or is muted, the speaker, a tap muting or unmuting it.
    @ViewBuilder private var icon: some View {
        let image = Image(systemName: TabVisual.symbol(tab.audio)).font(.footnote).frame(width: TabStrip.height, height: TabStrip.height).contentShape(.rect)
        if let audio = tab.audio {
            Button { tabs.mute(tab.id, audio != .muted) } label: { image }
                .foregroundStyle(.primary)
                .hoverEffect(.highlight)
                .accessibilityIdentifier(audio == .muted ? "tab-unmute" : "tab-mute")
        } else {
            image.foregroundStyle(.secondary)
        }
    }

    private var spoken: String {
        TabVisual.spoken(tab, group: group.map { TabGroupPalette.title($0) })
    }
}

/// A dragged tab takes the place of each tab it passes over.
private struct Reorder: DropDelegate {
    let target: Int
    let tabs: WindowTabs
    @Binding var dragging: UInt64?

    func dropEntered(info: DropInfo) {
        guard let id = dragging else { return }
        tabs.move(id, to: target)
    }

    func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .move) }

    func performDrop(info: DropInfo) -> Bool {
        dragging = nil
        return true
    }
}
