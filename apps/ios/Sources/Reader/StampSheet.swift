import SwiftUI

/// Add ▸ Watermark as the sheet has it, the desktop's Watermark: a watermark (large, faint, across the
/// middle at 45°) or a stamp at one of nine places, its text ({page}, {pages} and {file} filled in),
/// colour, size and opacity, on every page or those picked. Each style opens with the desktop's
/// look for it: a watermark 72 pt black at 25%, a stamp 36 pt red at 60% at the top right.
@MainActor
@Observable
final class StampEntry: Identifiable {
    var watermark = true {
        didSet { if watermark != oldValue { (size, opacity, colour) = watermark ? (72, 0.25, .black) : (36, 0.6, .red) } }
    }
    var text = ""
    /// READER_STAMP_TOP_LEFT…BOTTOM_RIGHT (0–8), a stamp's place.
    var place = 2
    var colour = Palette.Markup.black
    var size: Double = 72
    var opacity: Double = 0.25
    /// On the pages picked, not every page.
    var selectedOnly = false
    /// Why it couldn't be stamped, under the text.
    var problem: String?
    var working = false
}

/// The Stamp sheet: small (half height), its options as the desktop's dialog has them.
struct StampSheet: View {
    @Bindable var entry: StampEntry
    let session: ReaderSession
    @FocusState private var focused: Bool

    private static let places = [Strings.atTopLeft, Strings.atTop, Strings.atTopRight, Strings.atLeft, Strings.atCentre, Strings.atRight, Strings.atBottomLeft, Strings.atBottom, Strings.atBottomRight]

    var body: some View {
        NavigationStack {
            Form {
                Picker(selection: $entry.watermark) {
                    Text(Strings.watermark).tag(true)
                    Text(Strings.stamp).tag(false)
                } label: { EmptyView() }
                    .pickerStyle(.segmented)
                    .listRowBackground(Color.clear)
                    .listRowInsets(EdgeInsets())
                    .accessibilityIdentifier("stamp-style")
                Section {
                    TextField(Strings.stampText, text: $entry.text)
                        .focused($focused)
                        .autocorrectionDisabled()
                        .accessibilityIdentifier("stamp-text")
                    if let p = entry.problem {
                        Label(p, systemImage: "exclamationmark.circle")
                            .font(.subheadline)
                            .foregroundStyle(.red)
                            .fixedSize(horizontal: false, vertical: true)
                    }
                } footer: {
                    Text(Strings.stampTextHelp("{page}", "{pages}", "{file}"))
                }
                if !entry.watermark {
                    Section(Strings.stampPosition) { grid }
                }
                Section {
                    swatches
                    slider(Strings.stampSize, value: $entry.size, in: 12...144, shown: "\(Int(entry.size.rounded())) pt")
                    slider(Strings.stampOpacity, value: $entry.opacity, in: 0.1...1, shown: entry.opacity.formatted(.percent.precision(.fractionLength(0)).locale(Strings.locale)))
                }
                // Which pages, when some are picked (the iPad's sidebar).
                let picked = session.selectedPages.count
                if picked > 0, picked < session.document.pageCount {
                    Picker(selection: $entry.selectedOnly) {
                        Text(Strings.stampAllPages).tag(false)
                        Text(Strings.stampSelectedPages(picked)).tag(true)
                    } label: { EmptyView() }
                        .pickerStyle(.segmented)
                        .listRowBackground(Color.clear)
                        .listRowInsets(EdgeInsets())
                }
            }
            .navigationTitle(Strings.watermark)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { session.stamping = nil } }
                ToolbarItem(placement: .confirmationAction) {
                    Button { session.commit(entry) } label: {
                        // A try keeps the button's size, with a spinner for its label.
                        ZStack {
                            Text(Strings.addStamp).opacity(entry.working ? 0 : 1)
                            if entry.working { ProgressView() }
                        }
                    }
                    .accessibilityIdentifier("stamp-add")
                }
            }
        }
        .presentationDetents([.medium, .large])
        .onAppear { focused = true }
    }

    /// Where a stamp goes: a small page with nine places, the one picked in the accent.
    private var grid: some View {
        Grid(horizontalSpacing: 0, verticalSpacing: 0) {
            ForEach(0..<3) { row in
                GridRow {
                    ForEach(0..<3) { col in
                        let i = row * 3 + col, on = entry.place == i
                        Button { entry.place = i } label: {
                            WithThemeColor { c in Circle().fill(on ? Color(Palette.accent(c)) : Color.secondary.opacity(0.35)) }
                                .frame(width: on ? 12 : 8, height: on ? 12 : 8)
                                .frame(width: 44, height: 44)
                                .contentShape(.rect)
                        }
                        .buttonStyle(.plain)
                        .accessibilityLabel(Self.places[i])
                        .accessibilityAddTraits(on ? .isSelected : [])
                    }
                }
            }
        }
        .padding(4)
        .background(RoundedRectangle(cornerRadius: 6).strokeBorder(Color.secondary.opacity(0.4)))
        .frame(maxWidth: .infinity)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.stampPosition)
    }

    private var swatches: some View {
        HStack(spacing: 0) {
            ForEach(Palette.Markup.allCases) { c in
                let on = entry.colour == c
                Button { entry.colour = c } label: {
                    Circle()
                        .fill(Color(c.color))
                        .overlay(Circle().strokeBorder(.primary.opacity(on ? 0.9 : 0.2), lineWidth: on ? 2.5 : 1))
                        .frame(width: 26, height: 26)
                        .frame(maxWidth: .infinity, minHeight: 44)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(c.name)
                .accessibilityAddTraits(on ? .isSelected : [])
            }
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(Strings.colour)
    }

    private func slider(_ title: String, value: Binding<Double>, in range: ClosedRange<Double>, shown: String) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack {
                Text(title)
                Spacer()
                Text(verbatim: shown).monospacedDigit().foregroundStyle(.secondary)
            }
            Slider(value: value, in: range).accessibilityValue(shown)
        }
    }
}
