import SwiftUI

/// What the pages sheet and the iPad's sidebar show: the pages, the outline (Contents), the notes,
/// or the layers.
enum SideTab: String {
    case pages, outline, notes, layers
}

/// The tabs over the sheet's and the sidebar's lists: Pages, Contents (when there's an outline),
/// Notes and Layers (when the document has any).
struct SideTabPicker: View {
    @Binding var tab: SideTab
    let outline: Bool
    let layers: Bool
    /// The width the words take (the control as wide as they need, unseen), and the width there is.
    @State private var wordsWidth: CGFloat = 0
    @State private var room: CGFloat = 0

    /// Their words, or where one doesn't fit its equal share of the width, every tab's icon instead.
    /// Measured rather than a ViewThatFits of the two: a control picked by layout made a cycle in
    /// the view graph as a closing tab's pages gave up first responder (the app hung).
    var body: some View {
        picker(words: wordsWidth <= room)
            .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { room = $0 }
            .background {
                picker(words: true)
                    .fixedSize()
                    .hidden()
                    .onGeometryChange(for: CGFloat.self) { $0.size.width } action: { wordsWidth = $0 }
            }
    }

    private func picker(words: Bool) -> some View {
        Picker(selection: $tab) {
            item(Strings.pages, "doc.on.doc", words).tag(SideTab.pages)
            if outline { item(Strings.outline, "list.bullet.indent", words).tag(SideTab.outline) }
            item(Strings.notes, "text.bubble", words).tag(SideTab.notes)
            if layers { item(Strings.layers, "square.3.layers.3d", words).tag(SideTab.layers) }
        } label: { EmptyView() }
            .pickerStyle(.segmented)
    }

    @ViewBuilder private func item(_ name: String, _ icon: String, _ words: Bool) -> some View {
        if words { Text(name) } else { Image(systemName: icon).accessibilityLabel(name) }
    }
}
/// The document's notes by page, as the desktop's list: each one's kind, colour and day, the words a
/// highlight covers, its words and how many replies it has; a search field over them. A tap goes to
/// the note and opens its bubble.
struct NotesList: View {
    let session: ReaderSession
    let pick: (PageNote) -> Void
    @State private var notes: [PageNote]?
    @State private var query = ""

    private var shown: [PageNote] {
        let q = query.trimmingCharacters(in: .whitespaces).lowercased()
        guard !q.isEmpty else { return notes ?? [] }
        return (notes ?? []).filter { n in
            ([n.words, n.quote, n.author].compactMap { $0 } + n.replies.map(\.words)).contains { $0.lowercased().contains(q) }
        }
    }

    var body: some View {
        VStack(spacing: 0) {
            if let notes, !notes.isEmpty {
                search.padding(.horizontal, 16).padding(.vertical, 8)
            }
            if let notes {
                if notes.isEmpty {
                    placeholder(Strings.notesEmpty)
                } else if shown.isEmpty {
                    placeholder(Strings.notesNoMatch(query))
                } else {
                    List {
                        ForEach(Dictionary(grouping: shown, by: \.page).sorted { $0.key < $1.key }, id: \.key) { page, rows in
                            Section(Strings.page(page + 1)) {
                                ForEach(rows) { n in
                                    Button { pick(n) } label: { NoteRow(note: n) }
                                        .buttonStyle(.plain)
                                        // Over the sidebar's (and the sheet's) own ground.
                                        .listRowBackground(Color.clear)
                                }
                            }
                        }
                    }
                    .listStyle(.plain)
                    .scrollContentBackground(.hidden)
                    .scrollEdgeEffectStyle(.soft, for: .bottom)
                }
            } else {
                ProgressView().frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .task { await load() }
        .onReceive(NotificationCenter.default.publisher(for: .pagesRedrawn, object: session)) { _ in Task { await load() } }
    }

    private var search: some View {
        HStack(spacing: 6) {
            Image(systemName: "magnifyingglass").foregroundStyle(.secondary)
            TextField(Strings.searchNotes, text: $query)
                .textInputAutocapitalization(.never)
                .autocorrectionDisabled()
            if !query.isEmpty {
                Button { query = "" } label: { Image(systemName: "xmark.circle.fill").foregroundStyle(.secondary) }
                    .accessibilityLabel(Strings.clear)
            }
        }
        .padding(.horizontal, 10)
        .frame(minHeight: 36)
        .background(RoundedRectangle(cornerRadius: 10).fill(Color(.tertiarySystemFill)))
    }

    private func placeholder(_ s: String) -> some View {
        Text(s).foregroundStyle(.secondary).multilineTextAlignment(.center).padding(24).frame(maxWidth: .infinity, maxHeight: .infinity)
    }

    /// Every page's notes, read off the main thread (a long document's take a moment).
    private func load() async {
        let doc = session.pagesDocument
        notes = await Task.detached(priority: .userInitiated) { (0..<doc.pageCount).flatMap { doc.notes(page: $0) } }.value
    }
}

/// A note's row: its colour and kind, its day, the words it covers, its words, its replies' count.
private struct NoteRow: View {
    let note: PageNote

    private var kind: String {
        switch note.kind {
        case .highlight: Strings.highlight
        case .underline: Strings.underline
        case .strike: Strings.strikeThrough
        default: Strings.note
        }
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 4) {
            HStack(spacing: 6) {
                if let c = note.colour {
                    Circle().fill(Color(red: Double(c.0), green: Double(c.1), blue: Double(c.2))).frame(width: 8, height: 8)
                }
                Text(kind).font(.footnote).foregroundStyle(.secondary)
                Spacer()
                Text([note.author, note.day.isEmpty ? nil : note.day].compactMap { $0 }.joined(separator: " · ")).font(.footnote).foregroundStyle(.secondary)
            }
            if let q = note.quote {
                Text(q).font(.footnote.weight(.medium)).foregroundStyle(.secondary).lineLimit(2)
            }
            if !note.words.isEmpty {
                Text(note.words).font(.body).lineLimit(3)
            }
            if !note.replies.isEmpty {
                Text(Strings.noteReplies(note.replies.count)).font(.footnote).foregroundStyle(.secondary)
            }
        }
        .padding(.vertical, 4)
        .contentShape(Rectangle())
        .accessibilityElement(children: .combine)
        .accessibilityAddTraits(.isButton)
    }
}
