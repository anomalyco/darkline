import SwiftUI

/// Aa: reading mode's size (from the system's text size, then smaller or larger), Serif or Sans,
/// and the theme (Auto, Light, Sepia, Dark). Each change shows at once in the flow behind it,
/// which keeps its place.
struct ReadingPanel: View {
    @Binding var style: ReadingStyle

    var body: some View {
        VStack(spacing: 16) {
            HStack(spacing: 12) {
                Image(systemName: "textformat.size.smaller").accessibilityHidden(true)
                Slider(value: Binding(get: { Double(style.step) }, set: { style.step = Int($0.rounded()) }),
                       in: Double(ReadingStyle.steps.lowerBound)...Double(ReadingStyle.steps.upperBound), step: 1)
                    .accessibilityLabel(Strings.textSize)
                    .accessibilityValue(style.step == 0 ? Strings.sizeFromSystem : (style.step > 0 ? "+" : "") + "\(style.step)")
                Image(systemName: "textformat.size.larger").accessibilityHidden(true)
            }
            .foregroundStyle(.secondary)
            Picker(selection: $style.sans) {
                Text(Strings.serif).font(.custom("Charter-Roman", size: 17, relativeTo: .body)).tag(false)
                Text(Strings.sans).tag(true)
            } label: { EmptyView() }
                .pickerStyle(.segmented)
            // Four in a row, or two by two where four don't fit (a large text size, a long word).
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    ForEach(ReadingStyle.Theme.allCases, id: \.self) { t in themeButton(t) }
                }
                Grid(horizontalSpacing: 8, verticalSpacing: 8) {
                    GridRow { themeButton(.auto); themeButton(.light) }
                    GridRow { themeButton(.sepia); themeButton(.dark) }
                }
            }
            .accessibilityElement(children: .contain)
            Text(Strings.sizeFromSystem)
                .font(.footnote)
                .foregroundStyle(.secondary)
                .multilineTextAlignment(.center)
                .fixedSize(horizontal: false, vertical: true)
        }
        .padding(20)
        .frame(minWidth: 300, idealWidth: 340)
        .fixedSize(horizontal: false, vertical: true)
    }

    private func name(_ t: ReadingStyle.Theme) -> String {
        switch t {
        case .auto: Strings.themeAuto
        case .light: Strings.appearanceLight
        case .sepia: Strings.sepia
        case .dark: Strings.appearanceDark
        }
    }

    /// A theme: its paper with its ink (Auto half each), ringed in the accent when chosen.
    private func themeButton(_ t: ReadingStyle.Theme) -> some View {
        let on = style.theme == t
        let light = ReadingStyle.Colors.light, dark = ReadingStyle.Colors.dark, sepia = ReadingStyle.Colors.sepia
        let ink = t == .dark ? dark.ink : t == .sepia ? sepia.ink : light.ink
        let word = Text(name(t)).font(.subheadline).lineLimit(2).multilineTextAlignment(.center)
        return Button { style.theme = t } label: {
            word
                .foregroundStyle(Color(ink))
                // Auto: the word in each half's own ink (its part over the dark half light), as
                // legible as the others.
                .overlay {
                    if t == .auto {
                        word.foregroundStyle(Color(dark.ink)).mask { HStack(spacing: 0) { Color.clear; Color.black } }
                            .accessibilityHidden(true)
                    }
                }
                .frame(maxWidth: .infinity, minHeight: 44)
                .background {
                    switch t {
                    case .auto: LinearGradient(stops: [.init(color: Color(light.background), location: 0.5), .init(color: Color(dark.background), location: 0.5)], startPoint: .leading, endPoint: .trailing)
                    case .light: Color(light.background)
                    case .sepia: Color(sepia.background)
                    case .dark: Color(dark.background)
                    }
                }
                .clipShape(.rect(cornerRadius: 10))
                .overlay(WithThemeColor { c in RoundedRectangle(cornerRadius: 10).strokeBorder(on ? Color(Palette.accent(c)) : Color(.separator), lineWidth: on ? 2 : 1) })
                .contentShape(.rect)
                // Auto's halves light then dark in every language.
                .environment(\.layoutDirection, .leftToRight)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(name(t))
        .accessibilityAddTraits(on ? .isSelected : [])
    }
}

/// Aa for a reflowable book: text size, typeface, line spacing, margins, alignment, hyphenation
/// and keeping the book's own styles, with Reset while anything differs from the defaults. Every
/// choice shows at once on the pages behind it and is kept for the next book.
struct BookTextPanel: View {
    @Binding var style: BookTextStyle
    var rtl: Bool = false

    var body: some View {
        VStack(spacing: 12) {
            size
            picker(Strings.readingFace, selection: $style.face) {
                ForEach(BookTextStyle.Face.allCases, id: \.self) { v in Text(v.title).tag(v) }
            }
            .accessibilityIdentifier("book-face")
            picker(Strings.bookLineSpacing, selection: $style.spacing) {
                ForEach(BookTextStyle.Spacing.allCases, id: \.self) { v in Text(v.title).tag(v) }
            }
            .accessibilityIdentifier("book-spacing")
            picker(Strings.sizeModeMargins, selection: $style.margins) {
                ForEach(BookTextStyle.Margins.allCases, id: \.self) { v in Text(v.title).tag(v) }
            }
            .accessibilityIdentifier("book-margins")
            picker(Strings.bookAlignment, selection: $style.align) {
                ForEach(BookTextStyle.Alignment.allCases, id: \.self) { v in Text(v.title(rtl: rtl)).tag(v) }
            }
            .accessibilityIdentifier("book-alignment")
            Toggle(isOn: $style.hyphenate) {
                Text(Strings.bookHyphenate)
                    .frame(minHeight: 44)
            }
            .controlTint()
            .accessibilityIdentifier("book-hyphenate")
            Toggle(isOn: $style.keepStyles) {
                Text(Strings.bookKeepStyles)
                    .frame(minHeight: 44)
            }
            .controlTint()
            .accessibilityIdentifier("book-keep-styles")
            if !style.isDefault {
                Button(Strings.resetToDefault) { style = BookTextStyle() }
                    .frame(minHeight: 44)
                    .accessibilityIdentifier("book-reset")
            }
        }
        .padding(20)
        .frame(minWidth: 300, idealWidth: 340)
        .fixedSize(horizontal: false, vertical: true)
    }

    private var size: some View {
        HStack(spacing: 12) {
            Button { style.step(-1) } label: {
                Image(systemName: "textformat.size.smaller")
                    .frame(width: 44, height: 44)
                    .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.readingSmaller)
            .accessibilityIdentifier("book-smaller")
            Spacer(minLength: 8)
            Text(Strings.readingPoints(Int(style.fontSize).formatted(.number.locale(Strings.locale))))
                .monospacedDigit()
                .font(.headline)
                .accessibilityIdentifier("book-size")
            Spacer(minLength: 8)
            Button { style.step(1) } label: {
                Image(systemName: "textformat.size.larger")
                    .frame(width: 44, height: 44)
                    .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.readingBigger)
            .accessibilityIdentifier("book-bigger")
        }
        .frame(minHeight: 44)
    }

    private func picker<Value: Hashable, Content: View>(_ title: String, selection: Binding<Value>, @ViewBuilder options: () -> Content) -> some View {
        HStack(spacing: 12) {
            Text(title)
            Spacer(minLength: 8)
            Picker(selection: selection) { options() } label: { Text(title) }
                .labelsHidden()
                .pickerStyle(.menu)
                .frame(minHeight: 44)
        }
        .frame(minHeight: 44)
    }
}

/// A document's headings as reading mode finds them (for a document without an outline): the
/// core's titles and headings, the document flowed a window at a time off the main thread, listed
/// as they're found; kept for the session, a pass stopped when Contents closes and taken up again.
@MainActor
@Observable
final class FlowHeadings {
    struct Item: Identifiable {
        let id: Int
        let level: Int
        let title: String
        let page: Int
        let y: CGFloat
    }

    private(set) var items: [Item] = []
    private(set) var done = false
    @ObservationIgnored private var next = 0
    @ObservationIgnored private var cancel: Cancel?
    private static let window = 24

    func resume(_ doc: FfiDocument) {
        guard !done, cancel == nil else { return }
        let c = Cancel()
        cancel = c
        step(doc, c)
    }

    func stop() {
        cancel?.cancel()
        cancel = nil
    }

    private func step(_ doc: FfiDocument, _ c: Cancel) {
        let first = next, n = doc.pageCount
        guard first < n else { done = true; cancel = nil; return }
        let count = min(Self.window, n - first)
        DispatchQueue.global(qos: .utility).async {
            let blocks = Flow.blocks(doc, first: first, count: count, cancel: c)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard !c.isCancelled, let blocks else { return }
                    for b in blocks {
                        let level: Int
                        switch b.kind {
                        case .title: level = 0
                        case let .heading(l): level = l
                        default: continue
                        }
                        let t = b.text.trimmingCharacters(in: .whitespacesAndNewlines)
                        guard !t.isEmpty else { continue }
                        self.items.append(Item(id: self.items.count, level: level, title: t, page: b.page, y: b.source.first?.rects.first?.minY ?? 0))
                    }
                    self.next = first + count
                    self.step(doc, c)
                }
            }
        }
    }
}

/// Contents while reading: the document's outline, or (none) the headings found in it; a tap goes
/// there in the flow.
struct ContentsSheet: View {
    let session: ReaderSession
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            Group {
                if !session.outline.isEmpty {
                    OutlineList(session: session) {
                        session.go(to: $0)
                        dismiss()
                    }
                } else {
                    headings
                }
            }
            .navigationTitle(Strings.contents)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button(Strings.done) { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
        .onAppear { if session.outline.isEmpty, let doc = session.pagesDocument as? FfiDocument { session.headings.resume(doc) } }
        .onDisappear { session.headings.stop() }
    }

    @ViewBuilder
    private var headings: some View {
        let h = session.headings
        if h.done, h.items.isEmpty {
            Text(Strings.noHeadings)
                .foregroundStyle(.secondary)
                .frame(maxWidth: .infinity, maxHeight: .infinity)
        } else {
            List {
                ForEach(h.items) { item in
                    Button {
                        session.go(to: .page(item.page, CGPoint(x: 0, y: item.y)))
                        dismiss()
                    } label: {
                        HStack {
                            Text(item.title)
                                .foregroundStyle(.primary)
                                .fontWeight(item.level <= 1 ? .semibold : .regular)
                                .padding(.leading, CGFloat(max(item.level - 1, 0)) * 16)
                            Spacer()
                            Text(verbatim: "\(item.page + 1)").monospacedDigit().foregroundStyle(.secondary)
                                .accessibilityLabel(Strings.page(item.page + 1))
                        }
                        .frame(minHeight: 44)
                    }
                }
                if !h.done {
                    ProgressView().frame(maxWidth: .infinity).listRowSeparator(.hidden)
                }
            }
            .listStyle(.plain)
        }
    }
}

