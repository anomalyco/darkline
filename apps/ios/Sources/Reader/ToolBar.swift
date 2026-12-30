import SwiftUI

/// The phone's bar under the pages: Pages, Highlight, Draw, Sign and Add, each its word under its
/// icon. While drawing, the Draw pill takes its place at the same height, so nothing moves.
struct ToolBar: View {
    @Bindable var session: ReaderSession
    let pages: () -> Void

    /// The bar's and the pill's height: a 44-point target and its word, in the glass.
    static let height: CGFloat = 60
    /// How far the items sit in from the capsule's edge, all round (DESIGN.md, Bars and pills): items
    /// `height - 2 * inset` tall, every shape in it a capsule, so concentric with it.
    static let inset: CGFloat = 4
    static let item = height - 2 * inset

    var body: some View {
        HStack(spacing: 0) {
            BarButton(Strings.pages, "square.grid.2x2", action: pages)
                .accessibilityIdentifier("tool-pages")
            // A read-only document has no editing tools: never offer buttons that can do nothing.
            if session.isEditable {
                BarButton(Strings.highlight, "highlighter", on: session.highlighting) { session.toggleHighlight() }
                BarButton(Strings.draw, "pencil.tip.crop.circle") { session.draw(true) }
                    .accessibilityIdentifier("tool-draw")
                BarButton(Strings.sign, "signature") { session.sign() }
                // Its menu is made once the first page is in (building a menu costs the first page
                // time): until then the same button, looking the same.
                if session.firstPageIn {
                    Menu { AddItems(session: session) } label: { BarLabel(Strings.add, "plus.circle") }
                        .menuOrder(.fixed)
                } else {
                    BarButton(Strings.add, "plus.circle") {}
                }
            }
        }
        .padding(.horizontal, Self.inset)
        .frame(height: Self.height)
        .contentShape(.capsule)
        .surface(in: .capsule, darkTint: Surface.dockTint)
        .padding(.horizontal, 16)
    }
}

/// Add's menu: what's put on a page (the phone's Add; the iPad's ⋯).
struct AddItems: View {
    let session: ReaderSession

    var body: some View {
        Button(Strings.note, systemImage: "note.text") { session.place(.note) }
        Button(Strings.textBox, systemImage: "character.textbox") { session.place(.textBox) }
        Button(Strings.image, systemImage: "photo") { session.endTools(); session.imagePicking = true }
        Button(Strings.stamps, systemImage: "seal") { session.openStamps() }
        Button(Strings.watermark, systemImage: "drop") { session.endTools(); session.stamping = StampEntry() }
        Button(Strings.scanPages, systemImage: "doc.viewfinder") { session.onScan?() }
    }
}

/// Drawing, the only mode: Pen, Rectangle and Arrow, the colour, Undo, and Done, in the bar's
/// place (the phone) or under the pages (the iPad). Undo keeps its place when there's nothing to
/// undo (hidden, not greyed), so the pill doesn't change.
struct DrawPill: View {
    @Bindable var session: ReaderSession

    var body: some View {
        HStack(spacing: 0) {
            ForEach([MarkupTool.ink, .rectangle, .arrow], id: \.self) { t in
                BarButton(t.name, t.symbol, on: session.tool == t) { session.drawWith(t) }
            }
            Menu {
                ForEach(Palette.Markup.allCases) { c in
                    Button { session.toolColour = c } label: {
                        Label { Text(c.name) } icon: { Image(uiImage: Self.swatch(c.color)) }
                    }
                }
            } label: {
                BarLabel(Strings.colour) {
                    Circle()
                        .fill(Color(session.toolColour.color))
                        .overlay(Circle().strokeBorder(.primary.opacity(0.25), lineWidth: 1))
                        .frame(width: 20, height: 20)
                }
            }
            .menuOrder(.fixed)
            .accessibilityValue(session.toolColour.name)
            BarButton(Strings.undo, "arrow.uturn.backward") { session.undo() }
                .opacity(session.editState.canUndo ? 1 : 0)
                .allowsHitTesting(session.editState.canUndo)
                .accessibilityHidden(!session.editState.canUndo)
            // An item like the rest: the items' height, a concentric capsule, in the primary style.
            Button { session.draw(false) } label: {
                Text(Strings.done)
                    .fontWeight(.semibold)
                    .onPrimaryInk()
                    .padding(.horizontal, 14)
                    .frame(height: ToolBar.item)
                    .contentShape(.capsule)
            }
            .buttonStyle(.plain)
            .primaryBackground(in: .capsule)
            .fixedSize()
            .layoutPriority(1)
            .accessibilityIdentifier("draw-done")
        }
        .padding(.horizontal, ToolBar.inset)
        .frame(height: ToolBar.height)
        .contentShape(.capsule)
        .surface(in: .capsule)
        .padding(.horizontal, 16)
    }

    static func swatch(_ c: UIColor) -> UIImage {
        UIGraphicsImageRenderer(size: CGSize(width: 20, height: 20)).image { ctx in
            c.setFill()
            ctx.cgContext.fillEllipse(in: CGRect(x: 1, y: 1, width: 18, height: 18))
        }.withRenderingMode(.alwaysOriginal)
    }
}


/// A bar's or pill's button: its icon with its word under it, on a tinted ground while it's on.
struct BarButton: View {
    let title: String
    let symbol: String
    var on = false
    let action: () -> Void

    init(_ title: String, _ symbol: String, on: Bool = false, action: @escaping () -> Void) {
        self.title = title
        self.symbol = symbol
        self.on = on
        self.action = action
    }

    var body: some View {
        Button(action: action) { BarLabel(title, symbol, on: on) }
            .accessibilityAddTraits(on ? .isSelected : [])
    }
}

/// An icon with its word under it, a whole cell to tap. Its word grows with the reader's text size;
/// at the accessibility sizes the icon stands alone, as the system's tab bars do (five fit in the
/// bar), and a long press shows the word large (the large content viewer).
struct BarLabel<Icon: View>: View {
    let title: String
    var on = false
    /// Destructive: in the danger colour.
    var danger = false
    @ViewBuilder let icon: Icon
    @Environment(\.dynamicTypeSize) private var typeSize

    init(_ title: String, on: Bool = false, danger: Bool = false, @ViewBuilder icon: () -> Icon) {
        self.title = title
        self.on = on
        self.danger = danger
        self.icon = icon()
    }

    var body: some View {
        // Redrawn when the theme colour changes.
        WithThemeColor { _ in label }
    }

    private var label: some View {
        VStack(spacing: 3) {
            icon.font(.system(size: 19)).frame(height: 24)
            if !typeSize.isAccessibilitySize {
                Text(title)
                    .font(.caption2)
                    .lineLimit(1)
                    .minimumScaleFactor(0.8)
            }
        }
        .foregroundStyle(danger ? AnyShapeStyle(Color(.danger)) : on ? AnyShapeStyle(Color(Palette.adaptiveAccent)) : AnyShapeStyle(.primary))
        .frame(minWidth: ToolBar.item, maxWidth: .infinity, minHeight: ToolBar.item)
        // While it's on, its cell's own capsule, concentric with the bar's, in the theme's accent
        // (DESIGN.md: the accent marks the active tool).
        .background(on ? Color(Palette.adaptiveAccent).opacity(0.14) : .clear, in: .capsule)
        .contentShape(.capsule)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(title)
        .accessibilityShowsLargeContentViewer { Label { Text(title) } icon: { icon } }
    }
}

extension BarLabel where Icon == Image {
    init(_ title: String, _ symbol: String, on: Bool = false, danger: Bool = false) {
        self.init(title, on: on, danger: danger) { Image(systemName: symbol) }
    }
}

/// A note's or text box's text: typed, then added to the page (or changed). The sheet stays,
/// saying why under the field, when the text can't be set (a text box's non-Latin letters).
struct TextEntrySheet: View {
    @Bindable var entry: TextEntry
    let session: ReaderSession
    @FocusState private var focused: Bool
    @Environment(\.dynamicTypeSize) private var typeSize

    private var adding: Bool {
        if case .change = entry.target { false } else { true }
    }

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    TextField(entry.isTextBox ? Strings.text : Strings.note, text: $entry.text, axis: .vertical)
                        .lineLimit(3...8)
                        .focused($focused)
                        .padding(12)
                        .background(.fill.tertiary, in: .rect(cornerRadius: 12))
                        .overlay {
                            if entry.problem != nil { RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.danger), lineWidth: 1) }
                        }
                    if let problem = entry.problem { InlineError(problem) }
                }
                .padding(16)
            }
            .scrollEdgeFade()
            .scrollBounceBehavior(.basedOnSize)
            .navigationTitle(entry.isTextBox ? Strings.textBox : Strings.note)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { session.textEntry = nil } }
                ToolbarItem(placement: .confirmationAction) {
                    Button { session.commit(entry) } label: {
                        // A try keeps the button's size, with a spinner for its label.
                        ZStack {
                            Text(adding ? Strings.add : Strings.done).opacity(entry.working ? 0 : 1)
                            if entry.working { ProgressView() }
                        }
                    }
                }
            }
        }
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large])
        .onAppear { focused = true }
    }
}