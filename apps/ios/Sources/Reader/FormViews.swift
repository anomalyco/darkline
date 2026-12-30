import SwiftUI

/// The bar over the keyboard while a field is typed in on the page: the previous and next fields,
/// and Done (the text is typed in the field itself, FieldEditor); while the field's scripts refuse
/// what's typed, Cancel too, which puts it back as it was.
struct FieldBar: View {
    let session: ReaderSession

    var body: some View {
        // More fields read: previous and next may show.
        let _ = session.fieldsRead
        let previous = session.neighbour(-1), next = session.neighbour(1)
        let refused = session.typing.flatMap { session.scripts.error(for: $0.field.name) } != nil
        HStack(spacing: 2) {
            step(Strings.previousField, "chevron.up", previous)
            step(Strings.nextField, "chevron.down", next)
            Spacer(minLength: 0)
            if refused {
                Button(Strings.cancel) { session.cancelTyping() }
                    .foregroundStyle(.primary)
                    .accessibilityIdentifier("field-cancel")
                    .frame(minWidth: 44, minHeight: 44)
                    .padding(.horizontal, 10)
            }
            // The trailing item in the primary style (the theme colour, its ink on it), as the bars' Done.
            Button { session.commitTyping(key: 0) { session.endTyping() } } label: {
                Text(Strings.done)
                    .fontWeight(.semibold)
                    .onPrimaryInk()
                    .padding(.horizontal, 14)
                    .frame(minWidth: 44, minHeight: 44)
                    .contentShape(.capsule)
            }
            .buttonStyle(.plain)
            .primaryBackground(in: .capsule)
            .accessibilityIdentifier("field-done")
        }
        .padding(4)
        .surface(in: .capsule)
        .padding(.horizontal, 8)
    }

    /// The previous or next field; hidden (not greyed) when there's none, keeping its place.
    private func step(_ label: String, _ symbol: String, _ to: (page: Int, field: DocumentEdit.Field)?) -> some View {
        Button { if let to { session.focus(to.field, page: to.page, key: 3) } } label: {
            Image(systemName: symbol).frame(width: 44, height: 44).contentShape(.rect)
        }
        .foregroundStyle(.primary)
        .opacity(to == nil ? 0 : 1)
        .allowsHitTesting(to != nil)
        .accessibilityHidden(to == nil)
        .accessibilityLabel(label)
    }
}

/// Typing in a text field where it is on the page: a native text view over the field (a text
/// field; a text view for several lines), in the scroll view, following scroll and zoom, its text
/// as the field's appearance draws it (crates/ops forms.rs, text_content): the size the core sets
/// it at (forms::text_size); its colour and alignment; turned with the page; a comb's
/// characters one a cell. The phone's own cursor, selection, autocorrection, dictation and
/// composition work in it. Under it, the field's box as the page is without annotations (no old
/// value showing through), with the fields' tint; till that's drawn, paper with the tint covers a
/// value. A field left keeps its text view, as typed, until the page's tiles show
/// what was sent, and it goes with them, in the same transaction: no blank, no double text.
@MainActor
final class FieldEditor: NSObject, UITextFieldDelegate, UITextViewDelegate {
    /// One field's text view, over the field, on the field's box without annotations (bare; paper
    /// till that's drawn).
    @MainActor
    final class Editor {
        let entry: FieldEntry
        let box = UIView()
        let paper = UIView()
        let bare = UIView()
        /// The scale (pixels a page point) bare was drawn at.
        var bareScale: CGFloat = 0
        var bareRender: Cancel?
        let input: UIView & UITextInput
        /// The size its text is shown at, in screen points.
        var shown: CGFloat = 0
        /// The page's revision that shows what was sent (a field left).
        var until: Int?
        /// What its scripts refused, under the field: the warning circle and the words, in the
        /// danger colour (DESIGN.md: errors), on the base surface so they read over the page.
        var error: UIView?
        /// Where the error is (under the field, else over it or beside it) and whether as wide as
        /// the view: what brings it into view with the field (bringIntoView).
        var errorPlace = ErrorPlace.below
        var errorWide = false
        /// A field sized to fit: its text's size as the core last measured it, for that text, and the
        /// text being measured now (`FieldEditor.textSize`).
        var measured: (text: String, size: CGFloat)?
        var measuring: String?

        init(entry: FieldEntry, input: UIView & UITextInput) {
            self.entry = entry
            self.input = input
        }
    }

    enum ErrorPlace { case below, above, beside }

    /// The core's margin inside a field's box (forms.rs's PAD), in page points.
    private static let pad: CGFloat = 2

    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    private var live: Editor?
    private var leaving: [Editor] = []
    /// Zoomed in for this field already (once a field), and the zoom under way.
    private weak var zoomedFor: FieldEntry?
    private var zooming = false

    init(host: ReaderController) {
        self.host = host
    }

    /// Types in `entry`'s field: its text view takes the keyboard from the one before (which
    /// stays, as typed, until it's sent and shown).
    func begin(_ entry: FieldEntry) {
        let old = live
        let e = make(entry)
        live = e
        zooming = false
        host.addOverPages(e.box)
        recolour(e)
        old?.input.unmarkText()
        e.input.becomeFirstResponder()
        if let old {
            showError(nil, on: old)
            retire(old)
        }
        bringIntoView()
    }

    /// Typing ends: the keyboard goes; the text view stays until what's sent shows.
    func end() {
        guard let e = live else { return }
        live = nil
        e.input.unmarkText()
        e.input.resignFirstResponder()
        showError(nil, on: e)
        retire(e)
    }

    /// The field typed in put back as it was (its error's Cancel), before it ends.
    func revert() {
        guard let e = live else { return }
        e.input.unmarkText()
        let old = e.entry.field.value
        if let t = e.input as? UITextField { t.text = old } else { (e.input as? UITextView)?.text = old }
        e.entry.text = old
    }

    /// The scripts' error for the field typed in, shown or gone.
    func errorChanged() {
        guard let e = live else { return }
        showError(session.scripts.error(for: e.entry.field.name), on: e)
    }

    /// `words` under the field (nil: none), brought into view with it above the keyboard; the
    /// field's outline is in the danger colour while they show (the page's, PageView.setFields).
    /// The editor stays open with what was typed.
    private func showError(_ words: String?, on e: Editor) {
        e.error?.removeFromSuperview()
        e.error = nil
        guard let words else { return }
        let danger = UIColor(resource: .danger)
        let icon = UIImageView(image: UIImage(systemName: "exclamationmark.circle"))
        icon.tintColor = danger
        icon.setContentHuggingPriority(.required, for: .horizontal)
        icon.setContentCompressionResistancePriority(.required, for: .horizontal)
        icon.preferredSymbolConfiguration = UIImage.SymbolConfiguration(textStyle: .subheadline)
        let label = UILabel()
        label.text = words
        label.font = .preferredFont(forTextStyle: .subheadline)
        label.adjustsFontForContentSizeCategory = true
        label.textColor = danger
        label.numberOfLines = 0
        let row = UIStackView(arrangedSubviews: [icon, label])
        row.spacing = 6
        row.alignment = .firstBaseline
        row.isLayoutMarginsRelativeArrangement = true
        row.directionalLayoutMargins = NSDirectionalEdgeInsets(top: 6, leading: 8, bottom: 6, trailing: 10)
        let card = UIView()
        card.backgroundColor = UIColor(resource: .bgBase)
        card.layer.cornerRadius = 8
        card.isUserInteractionEnabled = false
        card.isAccessibilityElement = true
        card.accessibilityLabel = words
        card.addSubview(row)
        e.error = card
        host.addOverPages(card)
        placeError(e)
        if e === live { bringIntoView() }
        UIAccessibility.post(notification: .announcement, argument: words)
    }

    /// The error 4 points under the field's box as it shows on screen (over it, or 8 after it,
    /// `errorPlace`), at least 240 points wide (the view's width, `errorWide`), under some of the
    /// field and 16 from the view's sides where it can be. Its place and width change only in
    /// bringIntoView, never as the pages scroll or zoom.
    private func placeError(_ e: Editor) {
        guard let card = e.error, let row = card.subviews.first else { return }
        let r = host.rectInScroll(e.entry.field.rect, page: e.entry.page), view = visible
        var width = max(min(e.errorWide ? view.width : max(r.width, 240), view.width), 1)
        if e.errorPlace == .beside { width = max(view.maxX - r.maxX - 8, 1) }
        let size = row.systemLayoutSizeFitting(CGSize(width: width, height: UIView.layoutFittingCompressedSize.height), withHorizontalFittingPriority: .required, verticalFittingPriority: .fittingSizeLevel)
        let lo = min(r.minX, r.maxX - width), hi = max(r.minX, r.maxX - width)
        let x = min(max(min(max(r.minX, view.minX), view.maxX - width), lo), hi)
        switch e.errorPlace {
        case .below: card.frame = CGRect(x: x, y: r.maxY + 4, width: width, height: size.height)
        case .above: card.frame = CGRect(x: x, y: r.minY - 4 - size.height, width: width, height: size.height)
        case .beside: card.frame = CGRect(x: r.maxX + 8, y: r.minY, width: width, height: size.height)
        }
        row.frame = card.bounds
    }

    /// The scroll view's bounds within its safe area, 16 in from its sides.
    private var visible: CGRect {
        let scroll = host.scrollView
        return scroll.bounds.inset(by: scroll.safeAreaInsets).insetBy(dx: 16, dy: 0)
    }

    /// Room for the bar over the keyboard (FieldBar) and some to spare: its items 44 points high,
    /// or a line of its words where the text is larger, inset 4 in its capsule, 8 over the
    /// keyboard, and 12 between it and the field.
    var bar: CGFloat { max(44, UIFont.preferredFont(forTextStyle: .body).lineHeight) + 4 * 2 + 8 + 12 }

    /// `entry`'s text was sent, the page's revision `revision` showing it (nil: nothing was, or
    /// it failed: the page shows what it did).
    func sent(_ entry: FieldEntry, revision: Int?) {
        guard let i = leaving.firstIndex(where: { $0.entry === entry }) else { return }
        guard let revision else { return leaving.remove(at: i).box.removeFromSuperview() }
        leaving[i].until = revision
        host.settleNow(entry.page)
    }

    /// Page `page`'s tiles of `revision` are in: the text views of what they show go.
    func settled(page: Int, revision: Int) {
        leaving.removeAll { e in
            guard e.entry.page == page, let u = e.until, u <= revision else { return false }
            e.box.removeFromSuperview()
            return true
        }
    }

    /// A touch in a text view of ours (its own: the cursor, a selection).
    func owns(_ v: UIView) -> Bool {
        live.map { v.isDescendant(of: $0.box) } ?? false
    }

    /// Over their fields, as the pages scroll and zoom.
    func place() {
        if let live {
            place(live)
            placeError(live)
        }
        for e in leaving { place(e) }
    }

    /// The field typed in, and its error, in view above the keyboard and the bar: zoomed in first
    /// (the zoom's own motion), once a field, where its text would be under 14 points on screen,
    /// to 16.
    func bringIntoView() {
        guard let e = live, !zooming else { return }
        let f = e.entry.field, scroll = host.scrollView
        let onScreen = textSize(e, e.entry.text) * scale(e)
        if onScreen < 14, zoomedFor !== e.entry, scroll.zoomScale < scroll.maximumZoomScale - 0.01 {
            zoomedFor = e.entry
            zooming = true
            host.zoom(to: min(scroll.zoomScale * 16 / onScreen, scroll.maximumZoomScale), showing: f.rect, page: e.entry.page)
            return
        }
        guard let card = e.error else { return host.reveal(f.rect, page: e.entry.page, bar: bar) }
        // The error under the field where it's on the page and the pages can scroll the two above
        // the bar, else over it (a field at the page's foot), else as wide as the view (too little
        // height). Failing all (a phone on its side: the field alone about fills what the keyboard
        // leaves), beside it where there's room, else over it, the field kept in view. Of those, the
        // ones that cover none of the page's other fields first (Android's rule, and wider is fewer
        // lines): the next field's box stays readable where the page leaves room.
        let r = host.rectInScroll(f.rect, page: e.entry.page), page = host.pageInScroll(e.entry.page)
        let others = (session.fields(on: e.entry.page) ?? []).filter { $0.id != f.id }.map { host.rectInScroll($0.rect, page: e.entry.page) }
        let covers = { (place: ErrorPlace, wide: Bool) -> Bool in
            e.errorPlace = place
            e.errorWide = wide
            self.placeError(e)
            return others.contains { $0.intersects(card.frame) }
        }
        let places = [(ErrorPlace.below, false), (.above, false), (.below, true), (.above, true)]
        for (place, wide) in places.filter({ !covers($0.0, $0.1) }) + places.filter({ covers($0.0, $0.1) }) {
            e.errorPlace = place
            e.errorWide = wide
            placeError(e)
            if place == .above || card.frame.maxY <= page.maxY, host.canReveal(inScroll: r.union(card.frame), bar: bar) {
                return host.reveal(inScroll: r.union(card.frame), bar: bar)
            }
        }
        e.errorPlace = visible.maxX - r.maxX - 8 >= 240 ? .beside : .above
        placeError(e)
        host.reveal(f.rect, page: e.entry.page, bar: bar)
    }

    func zoomEnded() {
        if let live { drawBare(live) }
        guard zooming else { return }
        zooming = false
        bringIntoView()
    }

    func pageColoursChanged() {
        if let live { recolour(live) }
        for e in leaving { recolour(e) }
    }

    private func recolour(_ e: Editor) {
        e.input.tintColor = host.pageTheme.isDark ? Palette.darkPageAccent : Palette.handle
        e.paper.backgroundColor = host.pageTheme.paperColor
        e.paper.isHidden = e.entry.field.value.isEmpty
        e.bare.isHidden = true
        e.bareScale = 0
        e.shown = 0
        place(e)
        drawBare(e)
    }

    /// The field's box as the page is without annotations, at the scale now (again where it's grown
    /// since), drawn off the main thread from the document as edited; it takes the paper's place.
    private func drawBare(_ e: Editor) {
        let f = e.entry.field, page = e.entry.page
        let px = min(scale(e) * host.traitCollection.displayScale, 2048 / max(f.rect.width, f.rect.height, 1))
        guard px > e.bareScale * 1.25 else { return }
        e.bareScale = px
        let x0 = (f.rect.minX * px).rounded(.down), y0 = (f.rect.minY * px).rounded(.down)
        let rect = CGRect(x: x0, y: y0, width: (f.rect.maxX * px).rounded(.up) - x0, height: (f.rect.maxY * px).rounded(.up) - y0)
        let doc = session.pagesDocument, cancel = Cancel(), theme = host.pageTheme
        e.bareRender?.cancel()
        e.bareRender = cancel
        DispatchQueue.global(qos: .userInitiated).async {
            let image = doc.render(page: page, scale: px, rect: rect, cancel: cancel, annotations: false, theme: theme)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard let image, e.bareRender === cancel, e.box.superview != nil else { return }
                    e.bare.layer.contents = image.image
                    e.bare.backgroundColor = image.solid.map { UIColor(cgColor: $0) }
                    e.bare.isHidden = false
                    e.paper.isHidden = true
                }
            }
        }
    }

    // MARK: The text view

    private func make(_ entry: FieldEntry) -> Editor {
        let f = entry.field
        let input: UIView & UITextInput
        if f.multiline, !f.password {
            let v = UITextView()
            v.backgroundColor = .clear
            v.isScrollEnabled = false
            v.textContainer.lineFragmentPadding = 0
            v.text = entry.text
            v.delegate = self
            input = v
        } else {
            let t = PageTextField()
            t.borderStyle = .none
            t.backgroundColor = .clear
            t.isSecureTextEntry = f.password
            t.text = entry.text
            t.returnKeyType = session.neighbour(1) == nil ? .done : .next
            t.delegate = self
            t.addTarget(self, action: #selector(changed), for: .editingChanged)
            input = t
        }
        if f.comb {
            (input as? UITextField)?.autocorrectionType = .no
            (input as? UITextField)?.spellCheckingType = .no
        }
        input.accessibilityLabel = f.label
        input.accessibilityIdentifier = "field-input"
        let e = Editor(entry: entry, input: input)
        e.box.clipsToBounds = true
        // The field's box without annotations, with the fields' tint over it.
        e.bare.layer.contentsGravity = .resize
        let wash = UIView()
        wash.backgroundColor = Palette.field
        e.bare.addSubview(wash)
        e.box.addSubview(e.bare)
        e.box.addSubview(e.paper)
        e.box.addSubview(input)
        return e
    }

    /// The field's box, as its appearance has it (turned with its text), in page points.
    private func box(_ f: DocumentEdit.Field) -> CGSize {
        f.rotation % 180 == 90 ? CGSize(width: f.rect.height, height: f.rect.width) : f.rect.size
    }

    /// Screen points a page point, as the page is zoomed now.
    private func scale(_ e: Editor) -> CGFloat {
        host.rectInScroll(e.entry.field.rect, page: e.entry.page).width / max(e.entry.field.rect.width, 0.01)
    }

    private static func font(_ size: CGFloat, comb: Bool) -> UIFont {
        UIFont(name: comb ? "Courier" : "Helvetica", size: size) ?? .systemFont(ofSize: size)
    }

    /// The text's size in page points, as the core sets it in the field's appearance (its /DA size,
    /// else fitted to the box with the field's font): what's typed keeps its size as it's committed.
    /// A field sized to fit is measured by the core off the main thread (the call waits on the
    /// session behind a save or a reduce, and placing asks every frame of a scroll), kept with its
    /// text; till it's in, the size measured last (12 at first).
    private func textSize(_ e: Editor, _ text: String) -> CGFloat {
        let f = e.entry.field
        if f.fontSize > 0 { return f.fontSize }
        if let m = e.measured, m.text == text { return m.size }
        measure(e, text)
        return e.measured?.size ?? 12
    }

    private static let measuring = DispatchQueue(label: "field-measure", qos: .userInitiated)

    /// Measures `text` in `e`'s field off the main thread, then places the field again (and the
    /// first time brings it into view, which zooms by its size).
    private func measure(_ e: Editor, _ text: String) {
        // The session is open: the fields came from it.
        guard e.measuring != text, let edit = session.editing?.current else { return }
        e.measuring = text
        let widget = e.entry.field.widget
        Self.measuring.async { [weak self] in
            let s = edit.fieldTextSize(widget: widget, text)
            DispatchQueue.main.async {
                MainActor.assumeIsolated {
                    guard e.measuring == text else { return }
                    let first = e.measured == nil
                    e.measuring = nil
                    e.measured = (text, s > 0 ? s : 12)
                    guard let self, e.box.superview != nil else { return }
                    self.place()
                    if first, self.live === e { self.bringIntoView() }
                }
            }
        }
    }

    private func place(_ e: Editor) {
        let f = e.entry.field, b = box(f), r = host.rectInScroll(f.rect, page: e.entry.page)
        let k = r.width / max(f.rect.width, 0.01)
        e.box.transform = .identity
        e.box.bounds = CGRect(x: 0, y: 0, width: b.width * k, height: b.height * k)
        e.box.center = CGPoint(x: r.midX, y: r.midY)
        e.box.transform = CGAffineTransform(rotationAngle: CGFloat(f.rotation) * .pi / 180)
        e.paper.frame = e.box.bounds.insetBy(dx: k, dy: k)
        // The page as it is under the field: turned back from the box's turn.
        e.bare.transform = .identity
        e.bare.bounds = CGRect(x: 0, y: 0, width: f.rect.width * k, height: f.rect.height * k)
        e.bare.center = CGPoint(x: e.box.bounds.midX, y: e.box.bounds.midY)
        e.bare.transform = CGAffineTransform(rotationAngle: -CGFloat(f.rotation) * .pi / 180)
        e.bare.subviews.first?.frame = e.bare.bounds
        e.input.frame = e.box.bounds
        // The text's look; not while something's being composed (it would end the composition).
        let s = textSize(e, text(e)) * k
        let font = Self.font(s, comb: f.comb)
        let para = NSMutableParagraphStyle()
        para.alignment = f.comb ? .left : [.left, .center, .right][min(max(f.align, 0), 2)]
        let ink = host.editorInk((f.colour[0], f.colour[1], f.colour[2]))
        let colour = UIColor(red: CGFloat(ink.0), green: CGFloat(ink.1), blue: CGFloat(ink.2), alpha: 1)
        if let t = e.input as? PageTextField {
            var left = Self.pad * k, right = Self.pad * k, kern: CGFloat = 0
            if f.comb, f.maxLength > 0 {
                // Courier's characters are 0.6 em: each kerned to its cell, centred in it.
                let cell = b.width * k / CGFloat(f.maxLength)
                left = (cell - 0.6 * s) / 2
                kern = cell - 0.6 * s
                // To the box's edge and past it: the last cell's kerning, and the caret after it.
                right = -left - 2
            }
            // Its baseline where the core puts it, (h + 0.7 size) / 2 from the top: the line centred
            // in an area the box's height (a line's height only, the text view scrolls it away).
            let baseline = (b.height * k + 0.7 * s) / 2, h = max(b.height * k, font.lineHeight)
            let top = baseline - font.ascender - (h - font.lineHeight) / 2
            t.insets = UIEdgeInsets(top: top, left: left, bottom: b.height * k - top - h, right: right)
            if t.markedTextRange == nil, e.shown != s {
                t.font = font
                t.textColor = colour
                t.textAlignment = para.alignment
                if kern != 0 { t.defaultTextAttributes[.kern] = kern }
                e.shown = s
            }
            t.setNeedsLayout()
        } else if let v = e.input as? UITextView {
            // Lines 1.15 sizes apart, the first's baseline at the margin and 0.95 size down.
            let line = 1.15 * s
            para.minimumLineHeight = line
            para.maximumLineHeight = line
            v.textContainerInset = UIEdgeInsets(top: max(0, Self.pad * k + 0.95 * s - (line + font.descender)), left: Self.pad * k, bottom: 0, right: Self.pad * k)
            if v.markedTextRange == nil, e.shown != s {
                let a: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: colour, .paragraphStyle: para]
                v.typingAttributes = a
                v.textStorage.setAttributes(a, range: NSRange(location: 0, length: v.textStorage.length))
                e.shown = s
            }
        }
    }

    private func text(_ e: Editor) -> String {
        (e.input as? UITextField)?.text ?? (e.input as? UITextView)?.text ?? ""
    }

    /// What's typed, cut at the field's length once nothing's being composed.
    private func take(_ e: Editor) {
        guard e.input.markedTextRange == nil else { return }
        var t = text(e)
        let max = e.entry.field.maxLength
        if max > 0, t.count > max {
            t = String(t.prefix(max))
            if let f = e.input as? UITextField { f.text = t } else { (e.input as? UITextView)?.text = t }
        }
        e.entry.text = t
    }

    /// A text view let go of: what it holds is the field's text (its autocorrection and
    /// composition settled as it lost the keyboard); it waits to be sent.
    private func retire(_ e: Editor) {
        take(e)
        e.box.isUserInteractionEnabled = false
        leaving.append(e)
    }

    @objc private func changed() {
        guard let e = live else { return }
        let before = e.entry.text
        take(e)
        place(e)
        guard e.entry.text != before else { return }
        // Changed: its error goes; its keystroke script sees the change (a refused one goes back).
        session.scripts.clearError()
        let entry = e.entry, now = e.entry.text
        session.scripts.keystroke(entry.field, before: before, now: now) { [weak self] shown in
            guard let self, let e = self.live, e.entry === entry, entry.text == now, e.input.markedTextRange == nil else { return }
            if let t = e.input as? UITextField { t.text = shown } else { (e.input as? UITextView)?.text = shown }
            entry.text = shown
            self.place(e)
        }
    }

    func textViewDidChange(_ textView: UITextView) { changed() }

    /// Return: the next field, or (the last) done, once its scripts take what's typed.
    func textFieldShouldReturn(_ textField: UITextField) -> Bool {
        let session = self.session
        session.commitTyping(key: 2) {
            if let n = session.neighbour(1) { session.focus(n.field, page: n.page, key: 2) } else { session.endTyping() }
        }
        return false
    }
}

/// A text field laid out as a field's appearance lays out its line: inset by `insets` (its
/// baseline where the core puts it).
private final class PageTextField: UITextField {
    var insets = UIEdgeInsets.zero

    override func textRect(forBounds bounds: CGRect) -> CGRect { bounds.inset(by: insets) }
    override func editingRect(forBounds bounds: CGRect) -> CGRect { bounds.inset(by: insets) }
    override func placeholderRect(forBounds bounds: CGRect) -> CGRect { bounds.inset(by: insets) }
}

/// A choice field's options: one chosen (the sheet closes) or several (Done); an editable combo
/// box takes text of its own too.
struct ChoiceSheet: View {
    let entry: FieldEntry
    let session: ReaderSession
    @State private var chosen: Set<Int>
    @State private var other: String

    init(entry: FieldEntry, session: ReaderSession) {
        self.entry = entry
        self.session = session
        let opts = entry.field.options
        _chosen = State(initialValue: Set(opts.indices.filter { opts[$0].selected }))
        _other = State(initialValue: opts.contains { $0.export == entry.field.value || $0.text == entry.field.value } ? "" : entry.field.value)
    }

    private var multiple: Bool { entry.field.multiSelect }

    var body: some View {
        NavigationStack {
            List {
                if entry.field.editable {
                    TextField(Strings.choiceOther, text: $other)
                        .submitLabel(.done)
                        .onSubmit {
                            session.chooseText(other)
                            session.choosing = nil
                        }
                        .frame(minHeight: 44)
                }
                ForEach(entry.field.options.indices, id: \.self) { i in
                    Button {
                        if multiple {
                            if chosen.contains(i) { chosen.remove(i) } else { chosen.insert(i) }
                        } else {
                            session.choose([i])
                            session.choosing = nil
                        }
                    } label: {
                        HStack {
                            Text(entry.field.options[i].text.isEmpty ? entry.field.options[i].export : entry.field.options[i].text)
                                .foregroundStyle(.primary)
                            Spacer()
                            if chosen.contains(i) { Image(systemName: "checkmark").foregroundStyle(.tint).accessibilityHidden(true) }
                        }
                        .frame(minHeight: 44)
                    }
                    .accessibilityAddTraits(chosen.contains(i) ? .isSelected : [])
                }
            }
            .scrollEdgeEffectStyle(.soft, for: .vertical)
            .navigationTitle(entry.field.label)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { session.choosing = nil } }
                if multiple {
                    ToolbarItem(placement: .confirmationAction) {
                        Button(Strings.done) {
                            session.choose(chosen.sorted())
                            session.choosing = nil
                        }
                    }
                }
            }
        }
        .presentationDetents([.medium, .large])
    }
}

/// Says, once a field of a certified document is touched, what filling does to its certification
/// (the desktop's words: level 1 allows no change at all).
struct CertifiedPill: View {
    let level: Int

    var body: some View {
        Label(level == 1 ? Strings.formCertifiedLocked : Strings.formCertified, systemImage: "checkmark.seal")
            .font(.footnote)
            .padding(.horizontal, 14)
            .padding(.vertical, 10)
            .frame(maxWidth: 520)
            .surface(in: .rect(cornerRadius: 18))
    }
}
