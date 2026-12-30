import SwiftUI

/// The document's layers (optional content groups) as its `/Order` nests them: each group's eye
/// switches it at once, the pages following; a radio-button group's eye is ringed (turning one on
/// turns its siblings off); a `/Locked` group shows a lock in place of its eye; a heading only
/// groups what's under it. A chevron folds what's under a row, at once (no motion: DESIGN.md).
/// Switching a group never switches those under it (`/Order` is only how they're shown). Reset
/// layers shows once any group differs from the document's own configuration.
struct LayersList: View {
    let session: ReaderSession
    /// The rows (indices in the snapshot) whose children are folded away.
    @State private var folded: Set<Int>

    /// More rows than this (a drawing's hundreds of layers) start with the top-level groups folded.
    private static let foldPast = 200

    init(session: ReaderSession) {
        self.session = session
        let rows = session.layerSnapshot?.rows ?? []
        _folded = State(initialValue: rows.count > Self.foldPast ? Set(rows.indices.filter { rows[$0].depth == 0 && rows[$0].hasChildren }) : [])
    }

    var body: some View {
        let snapshot = session.layerSnapshot
        let rows = snapshot?.rows ?? []
        let numbers = Self.numbers(rows)
        let disclosure = rows.contains { $0.hasChildren }
        VStack(spacing: 0) {
            // A fixed height whether Reset shows or not: the rows never move under a finger.
            HStack {
                Spacer()
                if let snapshot, !snapshot.isDefault {
                    Button(Strings.layersReset) { session.resetLayers() }
                        .frame(minHeight: 44)
                        .accessibilityIdentifier("layers-reset")
                }
            }
            .padding(.horizontal, 16)
            .frame(height: 44)
            List(Self.visible(rows, folded: folded), id: \.self) { i in
                LayerRowView(row: rows[i], name: Self.name(rows[i], number: numbers[i]), disclosure: disclosure, folded: folded.contains(i), fold: { fold(i) }, toggle: {
                    session.setLayerVisible(id: rows[i].id, visible: !rows[i].isVisible)
                })
                // In line with Reset above them and the outline's and notes' rows; over the sidebar's ground.
                .listRowInsets(EdgeInsets(top: 0, leading: 16, bottom: 0, trailing: 16))
                .listRowBackground(Color.clear)
            }
            .listStyle(.plain)
            .scrollContentBackground(.hidden)
            .scrollEdgeEffectStyle(.soft, for: .bottom)
            .transaction { $0.disablesAnimations = true }
        }
        .accessibilityIdentifier("layers-list")
    }

    /// Folds or unfolds row `i`'s children, at once.
    private func fold(_ i: Int) {
        var t = Transaction()
        t.disablesAnimations = true
        withTransaction(t) {
            if folded.contains(i) { folded.remove(i) } else { folded.insert(i) }
        }
    }

    /// The rows shown: those with no folded row above them (parents come before their children).
    static func visible(_ rows: [LayerRow], folded: Set<Int>) -> [Int] {
        var hidden = [Bool](repeating: false, count: rows.count)
        var out: [Int] = []
        out.reserveCapacity(rows.count)
        for (i, r) in rows.enumerated() {
            let p = r.parent
            if p >= 0, p < i, hidden[p] || folded.contains(p) {
                hidden[i] = true
            } else {
                out.append(i)
            }
        }
        return out
    }

    /// Each group's place among the groups, from 1 (headings have none): an unnamed one's name.
    static func numbers(_ rows: [LayerRow]) -> [Int] {
        var n = 0
        return rows.map { r in
            if r.isLabel { return 0 }
            n += 1
            return n
        }
    }

    static func name(_ row: LayerRow, number: Int) -> String {
        row.name.trimmingCharacters(in: .whitespacesAndNewlines).isEmpty ? Strings.layerUnnamed("\(number)") : row.name
    }
}

/// One layer's row: its place in the nesting, its chevron, its name (full ink when shown, faint
/// when hidden) and its eye or lock.
private struct LayerRowView: View {
    let row: LayerRow
    let name: String
    /// Some row has children: every row keeps the chevron's room, so names line up.
    let disclosure: Bool
    let folded: Bool
    let fold: () -> Void
    let toggle: () -> Void

    var body: some View {
        HStack(spacing: 0) {
            Color.clear.frame(width: CGFloat(min(row.depth, 10)) * 16, height: 1)
                .accessibilityHidden(true)
            if row.hasChildren {
                Button(action: fold) {
                    Image(systemName: folded ? "chevron.right" : "chevron.down")
                        .flipsForRightToLeftLayoutDirection(true)
                        .font(.footnote.weight(.semibold))
                        .foregroundStyle(.secondary)
                        .frame(width: 44, height: 44)
                        .contentShape(.rect)
                }
                .buttonStyle(.plain)
                .accessibilityLabel(name)
                .accessibilityAddTraits(row.isLabel ? .isHeader : [])
                .accessibilityIdentifier("layer-fold-\(row.id)")
            } else if disclosure {
                Color.clear.frame(width: 44, height: 44)
                    .accessibilityHidden(true)
            }
            if row.isLabel {
                heading
            } else if row.isLocked {
                locked
            } else {
                group
            }
        }
        .frame(minHeight: 44)
    }

    /// A heading from `/Order`: nothing to switch; a tap folds what's under it.
    private var heading: some View {
        Text(name)
            .font(.subheadline.weight(.semibold))
            .foregroundStyle(Color(uiColor: Palette.textMuted))
            .lineLimit(1)
            .truncationMode(.middle)
            .frame(maxWidth: .infinity, minHeight: 44, alignment: .leading)
            .contentShape(.rect)
            .onTapGesture { if row.hasChildren { fold() } }
            // The chevron says it once for VoiceOver.
            .accessibilityHidden(row.hasChildren)
            .accessibilityAddTraits(.isHeader)
    }

    /// A group the panel switches: the row and its eye both toggle it.
    private var group: some View {
        Button(action: toggle) {
            HStack(spacing: 8) {
                label
                Eye(shown: row.isVisible, radio: row.inRadioGroup)
            }
            .contentShape(.rect)
        }
        .buttonStyle(.plain)
        .accessibilityLabel(row.isVisible ? Strings.layerHide(name) : Strings.layerShow(name))
        .accessibilityHint(row.inRadioGroup ? Strings.layerRadioGroup : "")
        .accessibilityIdentifier("layer-\(row.id)")
    }

    /// A `/Locked` group: its lock in place of the eye; it shows the state links and bookmarks set.
    private var locked: some View {
        HStack(spacing: 8) {
            label
            Image(systemName: "lock.fill")
                .foregroundStyle(.secondary)
                .frame(width: 44, height: 44)
        }
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(name), \(Strings.layerLocked)")
        .accessibilityIdentifier("layer-\(row.id)")
    }

    private var label: some View {
        Text(name)
            .foregroundStyle(row.isVisible ? Color.primary : Color(uiColor: Palette.textFaint))
            .lineLimit(1)
            .truncationMode(.middle)
            .frame(maxWidth: .infinity, alignment: .leading)
    }
}

/// A group's eye, open when it shows; ringed when the group is one of a radio-button set (in the
/// accent when it's the one on).
private struct Eye: View {
    let shown: Bool
    let radio: Bool

    var body: some View {
        Image(systemName: shown ? "eye" : "eye.slash")
            .foregroundStyle(.secondary)
            .frame(width: 32, height: 32)
            .overlay {
                if radio {
                    WithThemeColor { c in
                        Circle().strokeBorder(shown ? Color(Palette.accent(c)) : Color(uiColor: Palette.borderStrong), lineWidth: shown ? 2 : 1)
                    }
                }
            }
            .frame(width: 44, height: 44)
    }
}