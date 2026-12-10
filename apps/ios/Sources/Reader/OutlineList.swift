import SwiftUI

/// The outline's entries, nested; their page numbers on the trailing side. A long press offers
/// Go to page 12 and Select pages 12–18 (the section's pages, picked for the Pages bar).
struct OutlineList: View {
    let session: ReaderSession
    let pick: (Destination) -> Void
    var select: ((ClosedRange<Int>) -> Void)?

    var body: some View {
        let sections = Self.sections(session.outline, pages: session.document.pageCount)
        List(session.outline, children: \.children) { item in
            Button {
                // A bookmark that switches layers does so first, then goes to its page if it has one.
                if let json = item.ocgAction { session.applySetOcgState(json: json) }
                if let d = item.destination { pick(d) }
            } label: {
                HStack {
                    Text(item.title).foregroundStyle(.primary)
                    Spacer()
                    if case let .page(p, _) = item.destination {
                        Text(verbatim: "\(p + 1)").monospacedDigit().foregroundStyle(.secondary)
                            .accessibilityLabel(Strings.page(p + 1))
                    }
                }
                .frame(minHeight: 44)
            }
            .contextMenu {
                if let d = item.destination, case let .page(p, _) = d {
                    Button(Strings.goToPageNumber(p + 1), systemImage: "arrow.turn.down.right") { pick(d) }
                    if let select, let r = sections[item.id] {
                        Button(r.count == 1 ? Strings.selectOnePage(r.lowerBound + 1) : Strings.selectPageRange(r.lowerBound + 1, r.upperBound + 1), systemImage: "checkmark.circle") { select(r) }
                    }
                }
            }
            // Over the sidebar's (and the sheet's) own ground, not a plain list's black rows.
            .listRowBackground(Color.clear)
        }
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        // Faded at the sheet's foot, not cut at its corners.
        .scrollEdgeEffectStyle(.soft, for: .bottom)
    }

    /// Each entry's pages: from its page to the page before the next entry at its level or above
    /// (its own page alone when that one starts on the same page or before), else to the last page.
    static func sections(_ outline: [OutlineItem], pages: Int) -> [Int: ClosedRange<Int>] {
        var flat: [(id: Int, page: Int, depth: Int)] = []
        func walk(_ items: [OutlineItem], _ depth: Int) {
            for i in items {
                if case let .page(p, _) = i.destination { flat.append((i.id, p, depth)) }
                walk(i.children ?? [], depth + 1)
            }
        }
        walk(outline, 0)
        var out: [Int: ClosedRange<Int>] = [:]
        for (k, e) in flat.enumerated() where e.page >= 0 && e.page < pages {
            let next = flat[(k + 1)...].first { $0.depth <= e.depth }?.page ?? pages
            out[e.id] = e.page...max(e.page, min(next, pages) - 1)
        }
        return out
    }
}
