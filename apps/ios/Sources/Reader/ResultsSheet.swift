import SwiftUI

/// Every match of the search, a row each: its page and the words around it, the match in bold.
/// A tap goes there. A page's text is read (off the main thread) when its first row shows; the rows
/// keep two lines' room meanwhile, so nothing moves as the words arrive.
struct ResultsSheet: View {
    let session: ReaderSession
    @State private var snippets = Snippets()
    @Environment(\.dismiss) private var dismiss

    var body: some View {
        NavigationStack {
            ScrollViewReader { proxy in
                List {
                    ForEach(session.results.indices, id: \.self) { r in
                        let page = session.results[r].page
                        ForEach(session.results[r].hits.indices, id: \.self) { h in
                            Button {
                                session.select(result: r, hit: h)
                                dismiss()
                            } label: {
                                ResultRow(page: page, text: snippets.text(page, h), current: session.currentID == "\(r)-\(h)")
                            }
                            .id("\(r)-\(h)")
                            .onAppear { snippets.load(page, hits: session.results[r].hits, document: session.document) }
                        }
                    }
                }
                .scrollEdgeEffectStyle(.soft, for: .vertical)
                .listStyle(.plain)
                .onAppear { if let id = session.currentID { proxy.scrollTo(id, anchor: .center) } }
            }
            .navigationTitle(Strings.matches)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar { ToolbarItem(placement: .confirmationAction) { Button(Strings.done) { dismiss() } } }
        }
        .presentationDetents([.medium, .large])
    }
}

private struct ResultRow: View {
    let page: Int
    let text: AttributedString?
    let current: Bool

    var body: some View {
        HStack(alignment: .firstTextBaseline, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(Strings.page(page + 1))
                    .font(.subheadline)
                    .monospacedDigit()
                    .foregroundStyle(.secondary)
                Text(text ?? "")
                    .foregroundStyle(.primary)
                    .lineLimit(2, reservesSpace: true)
            }
            Spacer(minLength: 0)
            if current {
                Image(systemName: "checkmark").foregroundStyle(.tint).accessibilityHidden(true)
            }
        }
        .frame(minHeight: 44)
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(current ? .isSelected : [])
    }
}

/// The words around each match, by page, read from the core's text once a page is wanted.
@MainActor
@Observable
final class Snippets {
    private var byPage: [Int: [AttributedString]] = [:]
    @ObservationIgnored private var loading: Set<Int> = []

    func text(_ page: Int, _ hit: Int) -> AttributedString? {
        guard let s = byPage[page], s.indices.contains(hit) else { return nil }
        return s[hit]
    }

    func load(_ page: Int, hits: [[CGRect]], document: PdfDocument) {
        guard byPage[page] == nil, !loading.contains(page) else { return }
        loading.insert(page)
        DispatchQueue.global(qos: .userInitiated).async {
            let t = document.text(page: page)
            let s = hits.map { Self.snippet(t, $0) }
            DispatchQueue.main.async { MainActor.assumeIsolated { self.byPage[page] = s } }
        }
    }

    /// Six words each side of the match's, the match's in bold. A word is the match's when its
    /// middle is in one of the match's rectangles (a neighbouring line's box may overlap them).
    nonisolated private static func snippet(_ t: PageText, _ rects: [CGRect]) -> AttributedString {
        let w = t.words
        let inHit = { (i: Int) in rects.contains { $0.contains(CGPoint(x: w[i].rect.midX, y: w[i].rect.midY)) } }
        guard let first = w.indices.first(where: inHit), let last = w.indices.last(where: inHit) else { return AttributedString() }
        let from = max(first - 6, 0), to = min(last + 6, w.count - 1)
        let flat = { (s: String) in s.replacingOccurrences(of: "\n", with: " ") }
        // Across a line's end the range's text has no space: one is put back.
        var before = flat(t.string(w[from].chars.lowerBound..<w[first].chars.lowerBound))
        if first > from, w[first - 1].line != w[first].line, !(before.last?.isWhitespace ?? true) { before += " " }
        var after = flat(t.string(w[last].chars.upperBound..<w[to].chars.upperBound))
        if to > last, w[last + 1].line != w[last].line, !(after.first?.isWhitespace ?? true) { after = " " + after }
        var out = AttributedString((from > 0 ? "…" : "") + before)
        var hit = AttributedString(flat(t.string(w[first].chars.lowerBound..<w[last].chars.upperBound)))
        hit.inlinePresentationIntent = .stronglyEmphasized
        out += hit
        out += AttributedString(after + (to < w.count - 1 ? "…" : ""))
        return out
    }
}
