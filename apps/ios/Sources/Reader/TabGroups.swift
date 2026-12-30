import SwiftUI
import UIKit
import UniformTypeIdentifiers

typealias TabText = Strings

/// The tab group colours, the core's light and dark RGB values in name order.
enum TabGroupPalette {
    private static let light: [UInt32] = [0x0D9488, 0x3B82F6, 0x8B5CF6, 0xEC4899, 0xEF4444, 0xF97316, 0xCA8A04, 0x16A34A]
    private static let dark: [UInt32] = [0x2DD4BF, 0x60A5FA, 0xA78BFA, 0xF472B6, 0xF87171, 0xFB923C, 0xFACC15, 0x4ADE80]

    static func index(_ i: Int) -> Int {
        let n = light.count
        return ((i % n) + n) % n
    }

    static func uiColor(_ i: Int) -> UIColor {
        let k = index(i)
        return UIColor { trait in
            let rgb = trait.userInterfaceStyle == .dark ? dark[k] : light[k]
            return UIColor(red: CGFloat(rgb >> 16 & 0xFF) / 255, green: CGFloat(rgb >> 8 & 0xFF) / 255, blue: CGFloat(rgb & 0xFF) / 255, alpha: 1)
        }
    }

    static func color(_ i: Int) -> Color { Color(uiColor: uiColor(i)) }

    static func name(_ i: Int) -> String {
        switch index(i) {
        case 0: TabText.groupTeal
        case 1: TabText.groupBlue
        case 2: TabText.groupPurple
        case 3: TabText.groupPink
        case 4: TabText.groupRed
        case 5: TabText.groupOrange
        case 6: TabText.groupYellow
        default: TabText.groupGreen
        }
    }

    static func title(_ g: Tabs.View.Group) -> String {
        let n = g.name.trimmingCharacters(in: .whitespacesAndNewlines)
        return n.isEmpty ? TabText.newTabGroup : n
    }

    static func swatch(_ i: Int) -> UIImage {
        let size = CGSize(width: 16, height: 16)
        let image = UIGraphicsImageRenderer(size: size).image { ctx in
            uiColor(i).resolvedColor(with: UITraitCollection.current).setFill()
            ctx.cgContext.fillEllipse(in: CGRect(x: 1, y: 1, width: 14, height: 14))
        }
        return image.withRenderingMode(.alwaysOriginal)
    }
}

/// The tab icon and spoken description shared by the horizontal strip and the vertical rail.
enum TabVisual {
    static func symbol(_ audio: Tabs.View.Audio?) -> String {
        switch audio {
        case .playing: "speaker.wave.2.fill"
        case .muted: "speaker.slash.fill"
        case nil: "doc"
        }
    }

    static func spoken(_ tab: Tabs.View.Tab, group: String? = nil) -> String {
        var words = [tab.title]
        if tab.edited { words.append(Strings.edited) }
        switch tab.audio {
        case .playing: words.append(Strings.tabPlaying)
        case .muted: words.append(Strings.tabMuted)
        case nil: break
        }
        if let group { words.append(group) }
        return words.joined(separator: ", ")
    }

    static func identifier(_ tab: Tabs.View.Tab) -> String {
        ["tab", tab.edited ? "edited" : nil, tab.audio?.rawValue].compactMap(\.self).joined(separator: ":")
    }
}

/// A group being renamed: a small sheet with its name field.
struct GroupRenameRequest: Identifiable {
    let id = UUID()
    let group: Tabs.View.Group
}

struct RenameGroupSheet: View {
    let request: GroupRenameRequest
    let tabs: WindowTabs
    @Environment(\.dismiss) private var dismiss
    @State private var name: String
    @FocusState private var focused: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    init(request: GroupRenameRequest, tabs: WindowTabs) {
        self.request = request
        self.tabs = tabs
        _name = State(initialValue: request.group.name)
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 10) {
                    Text(TabText.tabGroupName)
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.secondary)
                    TextField(TabText.tabGroupName, text: $name)
                        .textFieldStyle(.roundedBorder)
                        .focused($focused)
                        .submitLabel(.done)
                        .onSubmit(commit)
                        .accessibilityIdentifier("tab-group-name-input")
                }
                .padding(16)
            }
            .scrollEdgeFade()
            .scrollBounceBehavior(.basedOnSize)
            .navigationTitle(TabText.renameTabGroup)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(Strings.cancel) { dismiss() }
                }
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.save) { commit() }
                        .accessibilityIdentifier("tab-group-name-save")
                }
            }
        }
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large])
        .onAppear { focused = true }
    }

    private func commit() {
        let trimmed = name.trimmingCharacters(in: .whitespacesAndNewlines)
        tabs.editGroup(request.group.id, name: trimmed.isEmpty ? request.group.name : trimmed)
        dismiss()
    }
}

/// A tab's context menu, shared by the strip and the rail: close, mute, group membership and actions,
/// the tab layout, and moving the tab to a window of its own.
struct TabContextMenu: View {
    let tab: Tabs.View.Tab
    let index: Int
    let count: Int
    let tabs: WindowTabs
    let rename: (Tabs.View.Group) -> Void
    let moveToNewWindow: (UInt64) -> Void

    var body: some View {
        Button(Strings.closeTab, systemImage: "xmark") { tabs.close(tab.id) }
            .accessibilityIdentifier("tab-menu-close")
        if count > 1 {
            Button(Strings.closeOtherTabs, systemImage: "xmark.square") { tabs.closeOthers(tab.id) }
                .accessibilityIdentifier("tab-menu-close-others")
        }
        if let audio = tab.audio {
            Button(audio == .muted ? Strings.unmuteTab : Strings.muteTab, systemImage: audio == .muted ? "speaker.wave.2" : "speaker.slash") { tabs.mute(tab.id, audio != .muted) }
                .accessibilityIdentifier(audio == .muted ? "tab-menu-unmute" : "tab-menu-mute")
        }
        Divider()
        groupItems
        Divider()
        layoutItems
        if UIApplication.shared.supportsMultipleScenes {
            Divider()
            Button(Strings.moveToNewWindow, systemImage: "macwindow.badge.plus") { moveToNewWindow(tab.id) }
                .accessibilityIdentifier("tab-menu-new-window")
        }
    }

    private var groups: [Tabs.View.Group] { tabs.strip.groups }
    private var currentGroup: Tabs.View.Group? {
        tab.group.flatMap { gid in groups.first { $0.id == gid } }
    }

    @ViewBuilder private var groupItems: some View {
        if let group = currentGroup {
            Button(TabText.openInGroup, systemImage: "plus.rectangle.on.folder") {
                tabs.pickDocument(in: group.id)
            }
            .accessibilityIdentifier("tab-menu-open-in-group")
            if groups.count > 1 {
                addToGroupMenu
            }
            Button(TabText.removeFromGroup, systemImage: "folder.badge.minus") { tabs.setGroup(tab.id, nil) }
                .accessibilityIdentifier("tab-menu-remove-group")
            Button(group.collapsed ? TabText.expandTabGroup : TabText.collapseTabGroup, systemImage: group.collapsed ? "chevron.down" : "chevron.right") {
                tabs.toggleGroup(group.id)
            }
            .accessibilityIdentifier("tab-menu-toggle-group")
            Button(TabText.renameTabGroup, systemImage: "pencil") { rename(group) }
                .accessibilityIdentifier("tab-menu-rename-group")
            Menu {
                colorItems(group)
            } label: {
                Label(TabText.changeGroupColor, systemImage: "paintpalette")
            }
            .accessibilityIdentifier("tab-menu-group-color")
            Button(TabText.ungroupTabs, systemImage: "rectangle.split.3x1") { tabs.ungroup(group.id) }
                .accessibilityIdentifier("tab-menu-ungroup")
            Divider()
            Button(role: .destructive) {
                tabs.closeGroup(group.id)
            } label: {
                Label(TabText.closeTabGroup, systemImage: "xmark")
            }
            .accessibilityIdentifier("tab-menu-close-group")
        } else {
            if !groups.isEmpty {
                addToGroupMenu
            }
            Button(TabText.addNewTabGroup, systemImage: "folder.badge.plus") { tabs.newGroup(tab.id) }
                .accessibilityIdentifier("tab-menu-new-group")
        }
    }

    @ViewBuilder private var addToGroupMenu: some View {
        Menu {
            ForEach(groups) { g in
                Button {
                    tabs.setGroup(tab.id, g.id)
                } label: {
                    Label {
                        Text(TabGroupPalette.title(g))
                    } icon: {
                        Image(uiImage: TabGroupPalette.swatch(g.color))
                    }
                }
                .accessibilityIdentifier("tab-menu-to-group-\(g.id)")
            }
        } label: {
            Label(TabText.addToGroup, systemImage: "folder")
        }
        .accessibilityIdentifier("tab-menu-add-to-group")
    }

    @ViewBuilder private func colorItems(_ group: Tabs.View.Group) -> some View {
        ForEach(0..<8, id: \.self) { i in
            Button {
                tabs.editGroup(group.id, color: i)
            } label: {
                Label {
                    Text(TabGroupPalette.name(i))
                } icon: {
                    Image(uiImage: TabGroupPalette.swatch(i))
                }
            }
            .accessibilityIdentifier("tab-menu-group-color-\(i)")
        }
    }

    @ViewBuilder private var layoutItems: some View {
        let layout = tabs.strip.layout
        Button(layout.vertical ? TabText.switchHorizontalTabs : TabText.switchVerticalTabs, systemImage: layout.vertical ? "rectangle.split.2x1" : "rectangle.split.1x2") {
            tabs.setLayout(vertical: !layout.vertical)
        }
        .accessibilityIdentifier("tab-menu-layout")
        Button(layout.pinned ? TabText.collapseTabRail : TabText.expandTabRail, systemImage: layout.pinned ? "chevron.left" : "chevron.right") {
            tabs.setLayout(pinned: !layout.pinned)
        }
        .accessibilityIdentifier("tab-menu-rail")
    }
}

/// A group header's context menu: open in group, rename, colour, fold, ungroup and close.
struct GroupContextMenu: View {
    let group: Tabs.View.Group
    let tabs: WindowTabs
    let rename: (Tabs.View.Group) -> Void

    var body: some View {
        Button(TabText.openInGroup, systemImage: "plus.rectangle.on.folder") {
            tabs.pickDocument(in: group.id)
        }
        .accessibilityIdentifier("group-menu-open")
        Button(TabText.renameTabGroup, systemImage: "pencil") { rename(group) }
            .accessibilityIdentifier("group-menu-rename")
        Menu {
            ForEach(0..<8, id: \.self) { i in
                Button {
                    tabs.editGroup(group.id, color: i)
                } label: {
                    Label {
                        Text(TabGroupPalette.name(i))
                    } icon: {
                        Image(uiImage: TabGroupPalette.swatch(i))
                    }
                }
                .accessibilityIdentifier("group-color-\(i)")
            }
        } label: {
            Label(TabText.changeGroupColor, systemImage: "paintpalette")
        }
        .accessibilityIdentifier("group-menu-color")
        Button(group.collapsed ? TabText.expandTabGroup : TabText.collapseTabGroup, systemImage: group.collapsed ? "chevron.down" : "chevron.right") {
            tabs.toggleGroup(group.id)
        }
        .accessibilityIdentifier("group-menu-toggle")
        Divider()
        Button(TabText.ungroupTabs, systemImage: "rectangle.split.3x1") { tabs.ungroup(group.id) }
            .accessibilityIdentifier("group-menu-ungroup")
        Divider()
        Button(role: .destructive) {
            tabs.closeGroup(group.id)
        } label: {
            Label(TabText.closeTabGroup, systemImage: "xmark")
        }
        .accessibilityIdentifier("group-menu-close")
    }
}

/// What a vertical rail drag carries: a tab or a whole group.
enum RailDrag: Equatable {
    case tab(UInt64)
    case group(UInt64)
}

/// A tab or group dropped on a row in the vertical rail: tabs move to its place, groups move as a block.
private struct RailDrop: DropDelegate {
    let target: Int
    let tabs: WindowTabs
    @Binding var drag: RailDrag?

    func dropUpdated(info: DropInfo) -> DropProposal? { DropProposal(operation: .move) }

    // Passing over another course must not change membership or discard a one-tab group.
    // A folded header is one visible row; cross its entire run, never its hidden interior.
    func performDrop(info: DropInfo) -> Bool {
        guard let drag, tabs.strip.tabs.indices.contains(target) else { return false }
        defer { self.drag = nil }
        let rows = tabs.strip.tabs
        let folded = rows[target].group.flatMap { id in
            tabs.strip.groups.first { $0.id == id && $0.collapsed }
        }
        switch drag {
        case let .tab(id):
            guard let from = rows.firstIndex(where: { $0.id == id }) else { return false }
            let to = if let folded, from < target {
                rows.lastIndex { $0.group == folded.id } ?? target
            } else {
                target
            }
            tabs.move(id, to: to)
        case let .group(id):
            let members = rows.indices.filter { rows[$0].group == id }
            guard let first = members.first, !members.contains(target) else { return false }
            // MoveGroup takes an insertion index after draining the source range.
            let edge = rows[target].group.flatMap { destination in
                first < target ? rows.lastIndex { $0.group == destination } : rows.firstIndex { $0.group == destination }
            } ?? target
            tabs.moveGroup(id, to: first < target ? edge + 1 - members.count : edge)
        }
        return true
    }
}

/// The iPad's vertical tab rail: tabs grouped under their named, coloured headers; drag to reorder
/// a tab or move a group (taking the group of the tab it lands on), touch and hold for menus, and
/// drag the trailing edge to resize. Landscape at 840 wide or more (and wider than tall) shows it
/// when the layout asks for vertical tabs; other sizes fall back to the strip on top.
struct VerticalTabRail: View {
    @Bindable var tabs: WindowTabs
    let renameGroup: (Tabs.View.Group) -> Void
    let moveToNewWindow: (UInt64) -> Void
    @State private var liveWidth: CGFloat?
    @State private var drag: RailDrag?

    private var baseWidth: CGFloat { min(max(CGFloat(tabs.strip.layout.width), 180), 420) }
    private var collapsed: Bool { !tabs.strip.layout.pinned }
    private var shownWidth: CGFloat { collapsed ? 52 : (liveWidth ?? baseWidth) }

    private struct Row: Identifiable {
        enum Content {
            case group(Tabs.View.Group, Int)
            case tab(Tabs.View.Tab, Int)
        }
        let id: String
        let content: Content
    }

    private var rows: [Row] {
        let all = tabs.strip.tabs
        let groups = Dictionary(uniqueKeysWithValues: tabs.strip.groups.map { ($0.id, $0) })
        var seen = Set<UInt64>()
        var out: [Row] = []
        for (i, t) in all.enumerated() {
            if let gid = t.group, let g = groups[gid] {
                if seen.insert(gid).inserted {
                    out.append(Row(id: "g-\(gid)", content: .group(g, i)))
                }
                if !g.collapsed {
                    out.append(Row(id: "t-\(t.id)", content: .tab(t, i)))
                }
            } else {
                out.append(Row(id: "t-\(t.id)", content: .tab(t, i)))
            }
        }
        return out
    }

    var body: some View {
        let width = shownWidth
        VStack(spacing: 0) {
            if collapsed {
                HStack(spacing: 0) {
                    railButton("sidebar.leading", TabText.expandTabRail, "tab-rail-collapse") { tabs.setLayout(pinned: true) }
                }
                .frame(height: 44)
                .padding(.horizontal, 4)
                Spacer(minLength: 0)
            } else {
                header(width: width).padding(.trailing, 22)
                Divider()
                ScrollViewReader { proxy in
                    ScrollView {
                        LazyVStack(spacing: 0) {
                            ForEach(rows) { row in
                                switch row.content {
                                case let .group(g, index):
                                    groupHeader(g, index: index).padding(.trailing, 22)
                                case let .tab(t, index):
                                    tabRow(t, index: index).padding(.trailing, t.id == tabs.strip.active ? 22 : 8)
                                }
                            }
                        }
                        .padding(.vertical, 4)
                    }
                    .scrollEdgeFade()
                    .scrollIndicators(.automatic)
                    .onAppear { reveal(proxy) }
                    .onChange(of: Focus(active: tabs.strip.active, rows: rows.map(\.id), width: width)) { _, _ in reveal(proxy) }
                }
                Divider()
                footer(collapsed: false)
            }
        }
        .frame(width: width)
        .frame(maxHeight: .infinity)
        .background(Color(.secondarySystemBackground).ignoresSafeArea())
        .overlay(alignment: .trailing) {
            if !collapsed {
                RailEdge(width: baseWidth, resize: { v in
                    liveWidth = min(max(v, 180), 420)
                }, commit: { v in
                    let w = min(max(v, 180), 420)
                    liveWidth = nil
                    tabs.setLayout(width: Double(w))
                })
                .frame(width: 44)
                .contentShape(.rect)
                .overlay {
                    Rectangle()
                        .fill(.separator)
                        .frame(width: 1)
                        .allowsHitTesting(false)
                }
                // Centre the touch target on the logical divider, mirrored by SwiftUI.
                .padding(.trailing, -22)
            }
        }
        .zIndex(1)
        .onChange(of: tabs.strip.layout.width) { _, _ in liveWidth = nil }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.tabs)
        .accessibilityIdentifier("tab-rail")
    }

    private struct Focus: Equatable {
        let active: UInt64?
        let rows: [String]
        let width: CGFloat
    }

    /// Keeps the active tab in view as it is picked or the rail widens or shrinks.
    private func reveal(_ proxy: ScrollViewProxy) {
        guard let active = tabs.strip.active else { return }
        DispatchQueue.main.async { proxy.scrollTo("t-\(active)", anchor: .center) }
    }

    private func header(width: CGFloat) -> some View {
        HStack(spacing: 0) {
            railButton("rectangle.split.2x1", TabText.switchHorizontalTabs, "tab-layout") { tabs.setLayout(vertical: false) }
            if width >= 230 {
                Text(Strings.tabs)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(1)
                    .padding(.leading, 4)
            }
            Spacer(minLength: 0)
            railButton("folder.badge.plus", TabText.newTabGroup, "tab-new-group") {
                if let id = tabs.strip.active ?? tabs.strip.tabs.first?.id { tabs.newGroup(id) }
            }
            railButton("sidebar.leading", TabText.collapseTabRail, "tab-rail-collapse") { tabs.setLayout(pinned: false) }
        }
        .frame(height: 44)
        .padding(.horizontal, 2)
    }

    private func railButton(_ symbol: String, _ label: String, _ id: String, action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Image(systemName: symbol)
                .font(.body)
                .frame(width: 44, height: 44)
                .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(label)
        .accessibilityIdentifier(id)
    }

    private func footer(collapsed: Bool) -> some View {
        let closed = tabs.closedTitles
        return Menu {
            if !closed.isEmpty {
                Section(Strings.recentlyClosed) {
                    ForEach(Array(closed.enumerated()), id: \.offset) { i, title in
                        Button(title) { tabs.reopen(i) }
                    }
                }
            }
        } label: {
            if collapsed {
                Image(systemName: "plus")
                    .frame(width: 44, height: 44)
                    .contentShape(.rect)
            } else {
                Label(Strings.newTab, systemImage: "plus")
                    .font(.subheadline.weight(.medium))
                    .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
                    .padding(.horizontal, 12)
                    .contentShape(.rect)
            }
        } primaryAction: {
            tabs.pickDocument()
        }
        .menuOrder(.fixed)
        .frame(maxWidth: .infinity, minHeight: 44)
        .accessibilityLabel(Strings.newTab)
        .accessibilityIdentifier("tab-new")
    }

    @ViewBuilder private func groupHeader(_ g: Tabs.View.Group, index: Int) -> some View {
        let title = TabGroupPalette.title(g)
        HStack(spacing: 0) {
            HStack(spacing: 8) {
                Image(systemName: g.collapsed ? "chevron.forward" : "chevron.down")
                    .font(.caption.weight(.semibold))
                    .foregroundStyle(.secondary)
                    .frame(width: 16)
                Circle()
                    .fill(TabGroupPalette.color(g.color))
                    .frame(width: 10, height: 10)
                Text(title)
                    .font(.subheadline.weight(.semibold))
                    .lineLimit(1)
                    .truncationMode(.middle)
                Spacer(minLength: 0)
            }
            .padding(.leading, 8)
            .frame(maxWidth: .infinity, minHeight: 44)
            .contentShape(.rect)
            .onTapGesture { tabs.toggleGroup(g.id) }
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(g.collapsed ? TabText.expandTabGroup : TabText.collapseTabGroup)
            .accessibilityValue(title)
            .accessibilityAddTraits(.isButton)
            .accessibilityAction { tabs.toggleGroup(g.id) }
            .accessibilityIdentifier("group-\(g.id)")
            Menu {
                GroupContextMenu(group: g, tabs: tabs, rename: renameGroup)
            } label: {
                Image(systemName: "ellipsis")
                    .frame(width: 44, height: 44)
                    .contentShape(.rect)
            }
            .accessibilityLabel(Strings.more)
            .accessibilityIdentifier("group-menu-\(g.id)")
        }
        .frame(height: 44)
        .id("g-\(g.id)")
        .onDrag {
            drag = .group(g.id)
            return NSItemProvider(object: "g:\(g.id)" as NSString)
        }
        .onDrop(of: [.plainText], delegate: RailDrop(target: index, tabs: tabs, drag: $drag))
        .contextMenu { GroupContextMenu(group: g, tabs: tabs, rename: renameGroup) }
    }

    @ViewBuilder private func tabRow(_ tab: Tabs.View.Tab, index: Int) -> some View {
        let active = tab.id == tabs.strip.active
        let group = tab.group.flatMap { gid in tabs.strip.groups.first { $0.id == gid } }
        HStack(spacing: 0) {
            icon(tab)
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
                    Image(systemName: "xmark")
                        .font(.footnote.weight(.semibold))
                        .frame(width: 44, height: 44)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .foregroundStyle(.secondary)
                .accessibilityIdentifier("tab-close")
            }
        }
        .padding(.leading, group == nil ? 0 : 12)
        .frame(height: 44)
        .id("t-\(tab.id)")
        .background { if active { Capsule().fill(.primary.opacity(0.1)).padding(4) } }
        .contentShape(.rect)
        .onTapGesture { tabs.select(tab.id) }
        .contextMenu {
            TabContextMenu(tab: tab, index: index, count: tabs.strip.tabs.count, tabs: tabs, rename: renameGroup, moveToNewWindow: moveToNewWindow)
        }
        .onDrag {
            drag = .tab(tab.id)
            return NSItemProvider(object: String(tab.id) as NSString)
        }
        .onDrop(of: [.plainText], delegate: RailDrop(target: index, tabs: tabs, drag: $drag))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(TabVisual.spoken(tab, group: group.map { TabGroupPalette.title($0) }))
        .accessibilityValue(Strings.tabOf(index + 1, tabs.strip.tabs.count))
        .accessibilityAddTraits(active ? [.isButton, .isSelected] : .isButton)
        .accessibilityAction { tabs.select(tab.id) }
        .accessibilityAction(named: Strings.closeTab) { tabs.close(tab.id) }
        .accessibilityActions {
            if tab.audio != nil {
                Button(tab.audio == .muted ? Strings.unmuteTab : Strings.muteTab) { tabs.mute(tab.id, tab.audio != .muted) }
            }
            if index > 0 { Button(Strings.moveTabLeft) { tabs.move(tab.id, to: index - 1) } }
            if index < tabs.strip.tabs.count - 1 { Button(Strings.moveTabRight) { tabs.move(tab.id, to: index + 1) } }
        }
        .accessibilityIdentifier(TabVisual.identifier(tab))
    }

    @ViewBuilder private func icon(_ tab: Tabs.View.Tab) -> some View {
        let image = Image(systemName: TabVisual.symbol(tab.audio))
            .font(.footnote)
            .frame(width: 44, height: 44)
            .contentShape(.rect)
        if let audio = tab.audio {
            Button { tabs.mute(tab.id, audio != .muted) } label: { image }
                .buttonStyle(.plain)
                .foregroundStyle(.primary)
                .accessibilityIdentifier(audio == .muted ? "tab-unmute" : "tab-mute")
        } else {
            image.foregroundStyle(.secondary)
        }
    }

}

/// The rail's trailing edge: a 44-point touch target that resizes the rail as it is dragged, with
/// the pointer and VoiceOver adjusting it too.
private struct RailEdge: UIViewRepresentable {
    let width: CGFloat
    let resize: (CGFloat) -> Void
    let commit: (CGFloat) -> Void

    func makeUIView(context: Context) -> RailEdgeView {
        let v = RailEdgeView()
        v.width = width
        v.resize = resize
        v.commit = commit
        v.accessibilityLabel = TabText.resizeTabRail
        v.accessibilityIdentifier = "tab-rail-resize"
        return v
    }

    func updateUIView(_ v: RailEdgeView, context: Context) {
        v.width = width
        v.resize = resize
        v.commit = commit
        v.accessibilityLabel = TabText.resizeTabRail
        v.accessibilityIdentifier = "tab-rail-resize"
    }
}

private final class RailEdgeView: UIView, UIPointerInteractionDelegate {
    var width: CGFloat = 0
    var resize: (CGFloat) -> Void = { _ in }
    var commit: (CGFloat) -> Void = { _ in }
    private var start: CGFloat = 0
    private var latest: CGFloat = 0

    init() {
        super.init(frame: .zero)
        backgroundColor = .clear
        addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(dragged)))
        addInteraction(UIPointerInteraction(delegate: self))
        isAccessibilityElement = true
        accessibilityTraits = .adjustable
    }

    required init?(coder: NSCoder) { fatalError() }

    /// Toward the pages is wider: right in a left-to-right layout, left in a right-to-left one.
    private var outward: CGFloat { effectiveUserInterfaceLayoutDirection == .rightToLeft ? -1 : 1 }

    @objc private func dragged(_ g: UIPanGestureRecognizer) {
        switch g.state {
        case .began:
            start = width
            latest = start
        case .changed:
            latest = start + g.translation(in: window).x * outward
            resize(latest)
        case .ended:
            commit(latest)
        case .cancelled, .failed:
            commit(start)
        default: break
        }
    }

    override func accessibilityIncrement() { adjust(20) }
    override func accessibilityDecrement() { adjust(-20) }

    private func adjust(_ step: CGFloat) {
        let w = min(max(width + step, 180), 420)
        resize(w)
        commit(w)
    }

    func pointerInteraction(_ i: UIPointerInteraction, styleFor region: UIPointerRegion) -> UIPointerStyle? {
        let s = UIPointerStyle(shape: .verticalBeam(length: 22), constrainedAxes: [])
        s.accessories = [.arrow(.left), .arrow(.right)]
        return s
    }
}
