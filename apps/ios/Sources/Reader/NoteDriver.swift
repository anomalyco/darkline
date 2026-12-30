import SwiftUI
import UIKit

/// Notes on the pages, as on the desktop: the core leaves them off the page (`READER_RENDER_NO_NOTES`)
/// and each is a marker of one size at any zoom, in the theme's colour, placed by the core so a
/// markup's comment never covers text (beside its line, else just outside the page, else a small
/// badge) and a sticky note stays where it was put. A tap on a marker opens its bubble: its words to
/// edit in place, its replies, its colour, Delete. A long press on a sticky note's marker drags it.
/// ⋯ ▸ Show notes hides every marker but the open one, remembered.
@MainActor
final class NoteDriver: NSObject, UIPopoverPresentationControllerDelegate {
    static let shownKey = "show-notes"
    /// A marker's sides on a phone's page (the desktop's are 20, 16 and 12); 44 points take a tap.
    static let sizes = NoteSizes()
    static let target: CGFloat = 44

    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    private(set) var shown = UserDefaults.standard.object(forKey: NoteDriver.shownKey) as? Bool ?? true
    /// The note whose bubble is open: its page and place in `/Annots`.
    private(set) var open: (page: Int, index: Int)?
    private var bubble: UIHostingController<NoteBubble>?
    private var model: NoteBubble.Model?
    /// What a page view's markers were last laid out for: unchanged during scrolling, so
    /// `layout` skips the core FFI call and view updates on every scroll frame.
    struct LayoutKey: Equatable {
        let page: Int
        let rev: Int
        let zoomQ: Int
        let roomQ: Int
        let theme: Int
        let shown: Bool
        let openIndex: Int?
    }

    /// Each page's notes as of its revision.
    private var cache: [Int: (rev: Int, notes: [PageNote])] = [:]
    private var themeVersion = 0

    init(host: ReaderController) {
        self.host = host
        super.init()
        ThemeColor.observe(self) { [weak self] in
            self?.themeVersion += 1
            self?.host.layoutNotes()
        }
    }

    /// Page `page`'s notes as edited now (the open one though it has no words yet).
    func notes(_ page: Int) -> [PageNote] {
        let rev = session.annotationsRevision(of: page), also = open.flatMap { $0.page == page ? $0.index : nil }
        if also == nil, let c = cache[page], c.rev == rev { return c.notes }
        let n = session.pagesDocument.notes(page: page, also: also)
        if also == nil { cache[page] = (rev, n) }
        return n
    }

    /// ⋯ ▸ Show notes.
    func setShown(_ on: Bool) {
        guard on != shown else { return }
        shown = on
        host.layoutNotes()
    }

    /// Page view `v`'s markers: `zoom` the scroll's (markers keep their size against it), `screen`
    /// screen points a page point, `room` screen points free beside the page.
    func layout(_ v: PageView, zoom: CGFloat, screen: CGFloat, room: CGFloat) {
        let page = v.page
        let rev = session.annotationsRevision(of: page)
        let openIndex = open.flatMap { $0.page == page ? $0.index : nil }
        let zoomQ = Int((screen * 100).rounded())
        let roomQ = Int(room.rounded())
        if let prev = v.noteLayoutKey, prev.page == page, prev.rev == rev, prev.openIndex == openIndex {
            if prev.zoomQ == -1 { return }
            if prev.zoomQ == zoomQ, prev.roomQ == roomQ, prev.shown == shown, prev.theme == themeVersion { return }
        }
        let list = notes(page)
        guard !list.isEmpty, zoom > 0 else {
            v.setMarkers([], zoom: zoom, driver: self)
            if list.isEmpty {
                v.noteLayoutKey = LayoutKey(page: page, rev: rev, zoomQ: -1, roomQ: 0, theme: 0, shown: true, openIndex: openIndex)
            }
            return
        }
        let placed = session.pagesDocument.noteMarkers(page: page, zoom: screen, room: room, sizes: Self.sizes)
        let items: [PageView.Marker] = placed.compactMap { m in
            guard let n = list.first(where: { $0.index == m.index }) else { return nil }
            let isOpen = openIndex == m.index
            guard shown || isOpen else { return nil }
            let f = CGRect(x: m.frame.minX / zoom, y: m.frame.minY / zoom, width: m.frame.width / zoom, height: m.frame.height / zoom)
            return PageView.Marker(index: m.index, frame: f, name: n.markerName, sticky: n.sticky)
        }
        v.setMarkers(items, zoom: zoom, driver: self)
        v.noteLayoutKey = LayoutKey(page: page, rev: rev, zoomQ: zoomQ, roomQ: roomQ, theme: themeVersion, shown: shown, openIndex: openIndex)
    }

    // MARK: The bubble

    /// A marker tapped (or activated with VoiceOver).
    func tapped(page: Int, index: Int) { openBubble(page: page, index: index) }

    /// Note `index` of page `page`'s bubble, by its marker (else over its words), its words taking
    /// the keyboard.
    func openBubble(page: Int, index: Int) {
        closeBubble()
        open = (page, index)
        host.layoutNotes()
        guard let note = notes(page).first(where: { $0.index == index }), let v = host.pageView(page) else { open = nil; return }
        let m = NoteBubble.Model(note: note)
        let view = NoteBubble(model: m, pick: { [weak self] c in self?.recolour(c) }, delete: { [weak self] in self?.delete() }, done: { [weak self] in self?.closeBubble() })
        let c = UIHostingController(rootView: view)
        c.sizingOptions = .preferredContentSize
        c.modalPresentationStyle = .popover
        if let p = c.popoverPresentationController {
            if let mv = v.markerView(index) {
                p.sourceView = mv
                p.sourceRect = mv.bounds
            } else {
                p.sourceView = v
                p.sourceRect = note.rect.applying(.init(scaleX: v.scale, y: v.scale))
            }
            // A comment's opens under its line (or over it), as the desktop's.
            p.permittedArrowDirections = note.sticky ? .any : [.up, .down]
            p.delegate = self
        }
        model = m
        bubble = c
        host.present(c, animated: false)
    }

    /// The bubble closed (Done, a tap outside): its words kept if they changed.
    func closeBubble() {
        guard let c = bubble else { return }
        commitWords()
        bubble = nil
        c.dismiss(animated: false)
        open = nil
        model = nil
        host.layoutNotes()
    }

    func adaptivePresentationStyle(for controller: UIPresentationController, traitCollection: UITraitCollection) -> UIModalPresentationStyle { .none }

    func presentationControllerDidDismiss(_ presentationController: UIPresentationController) {
        commitWords()
        bubble = nil
        open = nil
        model = nil
        host.layoutNotes()
    }

    private func commitWords() {
        guard let m = model, m.words != m.note.words else { return }
        let words = m.words, page = m.note.page, index = m.note.index
        m.note = PageNote(page: page, index: index, kind: m.note.kind, rect: m.note.rect, colour: m.note.colour, words: words, author: m.note.author, modified: m.note.modified, quote: m.note.quote, replies: m.note.replies)
        change(page, index) { e, id, a in try e.restyle(page: page, id: id, style: a.style, text: words) }
    }

    private func recolour(_ c: Palette.Markup) {
        guard let m = model else { return }
        m.colour = c
        let page = m.note.page, index = m.note.index, kind = m.note.kind, words = m.words
        change(page, index) { e, id, a in
            let s = c.style(kind == .note ? .note : kind, width: a.style.width)
            return try e.restyle(page: page, id: id, style: DocumentEdit.Style(red: s.red, green: s.green, blue: s.blue, opacity: a.style.opacity, width: a.style.width), text: words)
        }
        m.note = PageNote(page: page, index: index, kind: kind, rect: m.note.rect, colour: nil, words: words, author: m.note.author, modified: m.note.modified, quote: m.note.quote, replies: m.note.replies)
    }

    private func delete() {
        guard let m = model else { return }
        let page = m.note.page, index = m.note.index
        model = nil
        closeBubble()
        change(page, index) { e, id, _ in try e.delete(page: page, ids: [id]) }
    }

    private struct Gone: Error {}

    /// An edit of note `index` of page `page`, by its id in the session and as it is there.
    private func change(_ page: Int, _ index: Int, _ f: @escaping @Sendable (DocumentEdit, UInt64, DocumentEdit.Annotation) throws -> DocumentEdit.Change) {
        session.edit({ e in
            guard let id = e.annotID(page: page, index: index), let a = e.annotations(page: page).first(where: { $0.id == id }) else { throw Gone() }
            return try f(e, id, a)
        })
    }

    // MARK: Making and moving

    /// Add note on a selection: one highlight carrying the note (as the desktop and Preview make
    /// it), its bubble open for the words.
    func addNote(_ selection: TextSelection, then: @escaping @MainActor () -> Void) {
        let style = session.marksColour.style(.highlight)
        session.edit({ try $0.mark(selection, .highlight, style) }) { [weak self] r in
            then()
            guard case .success = r, let self, let editing = self.session.editing else { return }
            editing.run({ $0.lastAdded().map { [$0.page, $0.index] } }) { [weak self] r in
                guard case let .success(a?) = r else { return }
                self?.openBubble(page: a[0], index: a[1])
            }
        }
    }

    /// A sticky note's marker dragged by `by` page points, let go.
    func move(page: Int, index: Int, by d: CGPoint) {
        guard d != .zero else { return host.layoutNotes() }
        change(page, index) { e, id, a in try e.move(page: page, id: id, to: a.rect.offsetBy(dx: d.x, dy: d.y)) }
    }

    /// A note picked in the Notes tab: the pages go to it and its bubble opens once the sheet is
    /// gone and its page is in.
    func reveal(_ n: PageNote, tries: Int = 30) {
        if tries == 30 { session.go(to: .page(n.page, CGPoint(x: 0, y: max(0, n.rect.minY - 80)))) }
        if free, host.pageView(n.page) != nil { return openBubble(page: n.page, index: n.index) }
        guard tries > 0 else { return }
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.1) { [weak self] in self?.reveal(n, tries: tries - 1) }
    }

    /// Nothing is presented over the pages (a sheet closing still is).
    private var free: Bool {
        guard let w = host.viewIfLoaded?.window, var top = w.rootViewController else { return false }
        while let p = top.presentedViewController { top = p }
        return !top.isBeingDismissed && host.view.isDescendant(of: top.view)
    }
}

/// A note's marker: a rounded square in the theme's colour with a white ring (apart from what's
/// under it), its icon in the colour's ink; a 44-point target. Drawn against the scroll's zoom so
/// it keeps one size.
final class NoteMarkerView: UIButton {
    private(set) var index = -1
    private(set) var sticky = false
    private let icon = UIImageView(image: UIImage(systemName: "text.bubble.fill"))
    private var zoom: CGFloat = 1
    private weak var driver: NoteDriver?
    private var dragged = CGPoint.zero

    override init(frame: CGRect) {
        super.init(frame: frame)
        icon.contentMode = .scaleAspectFit
        icon.isUserInteractionEnabled = false
        addSubview(icon)
        // Over the page's tiles, which are layers added after it.
        layer.zPosition = 10
        isAccessibilityElement = true
        accessibilityTraits = .button
        addTarget(self, action: #selector(pressed), for: .touchUpInside)
        let hold = UILongPressGestureRecognizer(target: self, action: #selector(held(_:)))
        hold.minimumPressDuration = 0.35
        addGestureRecognizer(hold)
    }

    required init?(coder: NSCoder) { fatalError() }

    func set(_ m: PageView.Marker, zoom: CGFloat, driver: NoteDriver) {
        index = m.index
        sticky = m.sticky
        self.zoom = zoom
        self.driver = driver
        frame = m.frame.offsetBy(dx: dragged.x, dy: dragged.y)
        let theme = ThemeColor.chosen
        backgroundColor = theme?.fill ?? Palette.contrast
        icon.tintColor = theme?.onFill ?? Palette.onContrast
        layer.cornerRadius = m.frame.width / 4
        layer.borderWidth = 1.5 / zoom
        layer.borderColor = UIColor.white.cgColor
        let s = m.frame.width * 0.6
        icon.frame = CGRect(x: (m.frame.width - s) / 2, y: (m.frame.height - s) / 2, width: s, height: s)
        accessibilityLabel = m.name
        gestureRecognizers?.forEach { $0.isEnabled = m.sticky }
    }

    /// 44 points around it take the tap, however small it's drawn.
    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        let grow = max(0, (NoteDriver.target / zoom - bounds.width) / 2)
        return bounds.insetBy(dx: -grow, dy: -grow).contains(point)
    }

    /// Its tap is its own, not the page's (the bars, a pick).
    override func gestureRecognizerShouldBegin(_ g: UIGestureRecognizer) -> Bool {
        g.view === self || !(g is UITapGestureRecognizer)
    }

    @objc private func pressed() {
        guard let page = (superview as? PageView)?.page else { return }
        driver?.tapped(page: page, index: index)
    }

    @objc private func held(_ g: UILongPressGestureRecognizer) {
        guard let pv = superview as? PageView else { return }
        switch g.state {
        case .began:
            dragged = .zero
            start = g.location(in: pv)
            UIImpactFeedbackGenerator(style: .light).impactOccurred()
        case .changed:
            let p = g.location(in: pv)
            let d = CGPoint(x: p.x - start.x, y: p.y - start.y)
            frame = frame.offsetBy(dx: d.x - dragged.x, dy: d.y - dragged.y)
            dragged = d
        case .ended:
            let d = dragged
            dragged = .zero
            driver?.move(page: pv.page, index: index, by: CGPoint(x: d.x / pv.scale, y: d.y / pv.scale))
        default:
            frame = frame.offsetBy(dx: -dragged.x, dy: -dragged.y)
            dragged = .zero
        }
    }

    private var start = CGPoint.zero
}

/// A note's bubble: who and when, the words a highlight covers, its words to edit in place, its
/// replies, its colour, Delete and Done.
struct NoteBubble: View {
    @Observable @MainActor final class Model {
        var note: PageNote
        var words: String
        var colour: Palette.Markup?
        init(note: PageNote) {
            self.note = note
            words = note.words
            colour = note.colour.flatMap { c in
                Palette.Markup.allCases.first { m in
                    let s = m.style(note.kind == .note ? .note : note.kind)
                    return abs(s.red - c.0) + abs(s.green - c.1) + abs(s.blue - c.2) < 0.08
                }
            }
        }
    }

    @Bindable var model: Model
    let pick: (Palette.Markup) -> Void
    let delete: () -> Void
    let done: () -> Void
    @FocusState private var typing: Bool

    private var byline: String {
        [model.note.author, model.note.day.isEmpty ? nil : model.note.day].compactMap { $0 }.joined(separator: " · ")
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack {
                Text(byline).font(.footnote).foregroundStyle(.secondary)
                Spacer(minLength: 8)
                Button(Strings.done, action: done)
                    .buttonStyle(.borderedProminent)
                    .controlSize(.small)
                    .tint(Palette.primary(ThemeColor.chosen))
                    .foregroundStyle(Palette.onPrimary(ThemeColor.chosen))
                    .accessibilityIdentifier("note-done")
            }
            if let q = model.note.quote {
                Text(q).font(.footnote.weight(.medium)).lineLimit(2)
            }
            TextField(Strings.note, text: $model.words, axis: .vertical)
                .lineLimit(2...8)
                .focused($typing)
                .accessibilityIdentifier("note-words")
                .padding(8)
                .background(RoundedRectangle(cornerRadius: 8).strokeBorder(Color(uiColor: .separator)))
            ForEach(Array(model.note.replies.enumerated()), id: \.offset) { _, r in
                VStack(alignment: .leading, spacing: 2) {
                    let by = [r.author, PageNote.day(r.modified).isEmpty ? nil : PageNote.day(r.modified)].compactMap { $0 }.joined(separator: " · ")
                    if !by.isEmpty { Text(by).font(.caption).foregroundStyle(.secondary) }
                    Text(r.words).font(.subheadline)
                }
                .accessibilityElement(children: .combine)
            }
            HStack(spacing: 0) {
                ForEach(Palette.Markup.allCases) { c in
                    Button { pick(c) } label: {
                        Circle().fill(Color(uiColor: c.color)).frame(width: 22, height: 22)
                            .padding(3)
                            .overlay(Circle().strokeBorder(Color(uiColor: Palette.current), lineWidth: model.colour == c ? 2 : 0))
                            .frame(width: 44, height: 44)
                            .contentShape(.rect)
                    }
                    .buttonStyle(.plain)
                    .accessibilityLabel(c.name)
                    .accessibilityAddTraits(model.colour == c ? .isSelected : [])
                }
                Spacer(minLength: 0)
                Button(role: .destructive, action: delete) {
                    Image(systemName: "trash").frame(width: 44, height: 44).contentShape(.rect)
                }
                .accessibilityLabel(model.note.kind.removalLabel)
                .accessibilityIdentifier("note-delete")
            }
        }
        .padding(14)
        .frame(width: 336)
        .onAppear { typing = true }
    }
}
