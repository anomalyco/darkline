import UIKit

/// One page on the canvas: paper with a shadow, its preview stretched over it, sharp tiles on
/// top, then search hits and the selection. Layers change without implicit animation: everything
/// appears complete on the next frame. For VoiceOver it's a container: the page's name as a
/// heading, then its lines (the core's text), links and form fields in reading order.
@MainActor
final class PageView: UIView {
    private(set) var page = -1
    private var pageTheme: PageTheme = .original
    let previewLayer = CALayer()
    /// The preview is in (pixels, or a blank page's colour), and the page's revision it shows.
    private(set) var hasPreview = false
    private(set) var previewRev = 0
    /// Tiles shown, by key; those of an earlier zoom stay below until the new ones cover the view.
    var tiles: [TileStore.Key: CALayer] = [:]
    private let hitsLayer = CAShapeLayer()
    private let currentHitLayer = CAShapeLayer()
    private let selectionLayer = CAShapeLayer()
    /// The form's fields to fill, and the one typed in.
    private let fieldsLayer = CAShapeLayer()
    private let focusLayer = CAShapeLayer()
    /// The field typed in has what's typed refused by its scripts: its outline in the danger colour.
    private var refused = false
    /// Page points to this view's points.
    private(set) var scale: CGFloat = 1

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = Palette.paper
        layer.shadowColor = UIColor.black.cgColor
        layer.shadowOpacity = 0.12
        layer.shadowRadius = 3
        layer.shadowOffset = CGSize(width: 0, height: 1)
        previewLayer.contentsGravity = .resize
        // Paper and pixels are opaque: nothing under them is blended.
        previewLayer.isOpaque = true
        previewLayer.zPosition = 0
        focusLayer.fillColor = nil
        ThemeColor.observe(self) { [unowned self] in recolour() }
        focusLayer.lineWidth = 2
        for (l, z) in [(fieldsLayer, 9.0), (hitsLayer, 10.0), (currentHitLayer, 11.0), (selectionLayer, 12.0), (focusLayer, 12.5)] as [(CALayer, CGFloat)] {
            l.zPosition = z
            l.actions = ["path": NSNull()]
        }
        for l in [previewLayer, fieldsLayer, hitsLayer, currentHitLayer, selectionLayer, focusLayer] { layer.addSublayer(l) }
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { fatalError() }

    private func recolour() {
        let dark = pageTheme.isDark
        hitsLayer.fillColor = (dark ? Palette.hit.withAlphaComponent(0.22) : Palette.hit).cgColor
        currentHitLayer.fillColor = (dark ? Palette.currentHit.withAlphaComponent(0.32) : Palette.currentHit).cgColor
        for o in overlays { o.recolour(o.layer) }
        selectionLayer.fillColor = (dark ? Palette.darkPageAccent.withAlphaComponent(0.32) : Palette.selection).cgColor
        fieldsLayer.fillColor = (dark ? Palette.darkPageAccent.withAlphaComponent(0.12) : Palette.field).cgColor
        focusLayer.strokeColor = focusColour.cgColor
    }

    private func clearPixels() {
        previewLayer.contents = nil
        previewLayer.backgroundColor = nil
        hasPreview = false
        previewRev = 0
        for l in tiles.values { l.removeFromSuperlayer() }
        tiles = [:]
    }

    /// A pooled view may still have the same page's preview in the other colours.
    func setPageTheme(_ theme: PageTheme) {
        guard theme != pageTheme else { return }
        pageTheme = theme
        without {
            backgroundColor = theme.paperColor
            clearPixels()
            recolour()
        }
    }

    func show(page: Int, frame: CGRect, scale: CGFloat, count: Int) {
        let changed = page != self.page
        self.page = page
        self.scale = scale
        without {
            self.frame = frame
            layer.shadowPath = UIBezierPath(rect: bounds).cgPath
            previewLayer.frame = bounds
            mediaHostView?.frame = bounds
            if changed {
                clearMedia()
                for m in markers { m.removeFromSuperview() }
                markers = []
                noteLayoutKey = nil
                for b in modelBadges { b.removeFromSuperview() }
                modelBadges = []
                modelLayoutKey = nil
                for o in overlays { o.layer.removeFromSuperlayer() }
                overlays = []
                clearPixels()
                hitsLayer.path = nil
                fieldsLayer.path = nil
                focusLayer.path = nil
                currentHitLayer.path = nil
                selectionLayer.path = nil
            }
        }
        accessibilityIdentifier = "page-\(page)"
        if changed || heading.accessibilityLabel == nil {
            heading.accessibilityLabel = Strings.pageOfCount(page + 1, count)
            described = false
            reading = []
        }
        heading.accessibilityFrameInContainerSpace = bounds
    }

    /// A new size for the same page (the view was re-laid out): the tiles there stay, scaled, until
    /// the sharp ones for the new size cover them.
    func resize(frame: CGRect, scale: CGFloat) {
        let k = scale / self.scale
        self.scale = scale
        without {
            self.frame = frame
            layer.shadowPath = UIBezierPath(rect: bounds).cgPath
            previewLayer.frame = bounds
            mediaHostView?.frame = bounds
            mediaLayoutKey = nil
            for l in tiles.values {
                let f = l.frame
                l.frame = CGRect(x: f.minX * k, y: f.minY * k, width: f.width * k, height: f.height * k)
            }
        }
        heading.accessibilityFrameInContainerSpace = bounds
        for e in reading { e.accessibilityFrameInContainerSpace = e.pageRect.applying(.init(scaleX: scale, y: scale)) }
    }

    // MARK: VoiceOver

    /// The page's name for VoiceOver ("Page 3 of 12"), where the Pages rotor lands.
    var headingElement: UIAccessibilityElement { heading }

    private lazy var heading: UIAccessibilityElement = {
        let e = UIAccessibilityElement(accessibilityContainer: self)
        e.accessibilityTraits = .header
        return e
    }()
    private var reading: [PageElement] = []
    /// Its lines and links are set (they come from the core once VoiceOver needs them).
    private(set) var described = false

    /// A form field on the page, for VoiceOver: its current field record and what activating it
    /// does (nil for a read-only field).
    struct FormField {
        let field: DocumentEdit.Field
        let activate: (@MainActor () -> Void)?
    }

    /// The page's lines, links and form fields, in page points, for VoiceOver to read and follow.
    func describe(lines: [(String, CGRect)], links: [(String, CGRect, @MainActor () -> Void)], fields: [FormField] = []) {
        var all = lines.map { PageElement(self, label: $0.0, rect: $0.1, traits: .staticText, activate: nil) }
        all += links.map { PageElement(self, label: $0.0, rect: $0.1, traits: .link, activate: $0.2) }
        all += fields.map { item in
            let f = item.field
            return PageElement(self, label: Self.fieldLabel(f), value: Self.fieldValue(f), rect: f.rect,
                               traits: Self.fieldTraits(f), activate: item.activate)
        }
        // Reading order: top to bottom, a link or field where it falls among the lines.
        reading = all.sorted { ($0.pageRect.minY, $0.pageRect.minX) < ($1.pageRect.minY, $1.pageRect.minX) }
        for e in reading { e.accessibilityFrameInContainerSpace = e.pageRect.applying(.init(scaleX: scale, y: scale)) }
        described = true
    }

    /// A field's name for VoiceOver: its tooltip/label (already its name when it has none), else a
    /// kind name from the strings the app has.
    private static func fieldLabel(_ f: DocumentEdit.Field) -> String {
        if !f.label.isEmpty { return f.label }
        if !f.name.isEmpty { return f.name }
        switch f.kind {
        case .text: return Strings.text
        case .signature: return Strings.signHere
        case .choice: return Strings.choiceOther
        case .checkbox, .radio, .other: return String(describing: f.kind)
        }
    }

    /// A field's current value: checked state for boxes and radios, chosen option or typed text
    /// for choices and text fields (a password's text is never read out).
    private static func fieldValue(_ f: DocumentEdit.Field) -> String? {
        switch f.kind {
        case .checkbox, .radio:
            return f.checked ? Strings.on : Strings.off
        case .choice:
            let chosen = f.options.filter(\.selected).map { $0.text.isEmpty ? $0.export : $0.text }.filter { !$0.isEmpty }
            if !chosen.isEmpty { return chosen.joined(separator: ", ") }
            return f.value.isEmpty ? nil : f.value
        case .text:
            return f.password || f.value.isEmpty ? nil : f.value
        case .signature:
            return f.value.isEmpty ? nil : f.value
        case .other:
            return nil
        }
    }

    /// Read-only fields are static, dimmed text; editable fields (and push buttons) are buttons, with
    /// checked boxes and radios selected.
    private static func fieldTraits(_ f: DocumentEdit.Field) -> UIAccessibilityTraits {
        if f.readOnly || (f.kind == .other && !f.pushButton) {
            var traits: UIAccessibilityTraits = [.staticText, .notEnabled]
            if (f.kind == .checkbox || f.kind == .radio), f.checked { traits.insert(.selected) }
            return traits
        }
        var traits: UIAccessibilityTraits = .button
        if (f.kind == .checkbox || f.kind == .radio), f.checked { traits.insert(.selected) }
        return traits
    }

    /// Its lines and links are read again when VoiceOver next needs them (the layers changed).
    func forgetDescription() { described = false }

    override var accessibilityElements: [Any]? {
        get {
            // Its notes' markers and its media (a play badge, the video's controls, what couldn't
            // play) where they fall among the lines (top to bottom), by their place on the page.
            let s = max(scale, 0.01)
            var extra: [(y: CGFloat, x: CGFloat, element: Any)] = markers.map { ($0.frame.minY / s, $0.frame.minX / s, $0) }
            extra += modelBadges.map { ($0.frame.minY / s, $0.frame.minX / s, $0) }
            if let h = mediaHostView {
                for case let v as MediaAccessible in h.subviews { extra.append((v.pageRect.minY, v.pageRect.minX, v)) }
            }
            guard !extra.isEmpty else { return [heading] + reading }
            extra.sort { ($0.y, $0.x) < ($1.y, $1.x) }
            var out: [Any] = [heading], next = 0
            for e in reading {
                while next < extra.count, extra[next].y <= e.pageRect.minY {
                    out.append(extra[next].element)
                    next += 1
                }
                out.append(e)
            }
            return out + extra[next...].map(\.element)
        }
        set {}
    }

    // MARK: Media

    /// The page's media (`MediaDriver`), above the tiles (z 2) and below the fields, hits, markers
    /// and the selection (z 9 and up): made for a page that has some, never for one that hasn't.
    private(set) var mediaHostView: MediaHostView?
    var hasMediaHost: Bool { mediaHostView != nil }
    /// What its media were last laid out for.
    var mediaLayoutKey: MediaDriver.LayoutKey?

    var mediaHost: MediaHostView {
        if let h = mediaHostView { return h }
        let h = MediaHostView(frame: bounds)
        h.layer.zPosition = 3
        h.isAccessibilityElement = false
        addSubview(h)
        mediaHostView = h
        return h
    }

    /// Its media gone (the view shows another page, or this one has none now).
    func clearMedia() {
        mediaLayoutKey = nil
        guard let h = mediaHostView else { return }
        for v in h.subviews { v.removeFromSuperview() }
    }

    // MARK: Notes

    /// A note's marker (`NoteDriver`): its annotation's place, its frame in this view, its name.
    struct Marker {
        let index: Int
        let frame: CGRect
        let name: String
        let sticky: Bool
    }

    private var markers: [NoteMarkerView] = []
    var noteLayoutKey: NoteDriver.LayoutKey?

    func setMarkers(_ items: [Marker], zoom: CGFloat, driver: NoteDriver) {
        if markers.isEmpty, items.isEmpty { return }
        while markers.count > items.count { markers.removeLast().removeFromSuperview() }
        while markers.count < items.count {
            let v = NoteMarkerView(frame: .zero)
            addSubview(v)
            markers.append(v)
        }
        without {
            for (v, m) in zip(markers, items) { v.set(m, zoom: zoom, driver: driver) }
        }
    }

    func markerView(_ index: Int) -> NoteMarkerView? { markers.first { $0.index == index } }

    // MARK: 3D models

    /// What its 3D pills were last laid out for (`Model3DDriver`): unchanged while scrolling.
    struct ModelLayoutKey: Equatable {
        let page: Int
        let rev: Int
        let scaleQ: Int
        let zoomQ: Int
    }

    private var modelBadges: [Model3DBadge] = []
    var modelLayoutKey: ModelLayoutKey?
    var hasModelBadges: Bool { !modelBadges.isEmpty }

    /// A pill for each model (its place in `/Annots`, its box in this view's points); made only for
    /// a page that has models.
    func setModelBadges(_ items: [(annotIndex: Int, rect: CGRect)], zoom: CGFloat, driver: Model3DDriver) {
        if modelBadges.isEmpty, items.isEmpty { return }
        while modelBadges.count > items.count { modelBadges.removeLast().removeFromSuperview() }
        while modelBadges.count < items.count {
            let b = Model3DBadge(frame: .zero)
            addSubview(b)
            modelBadges.append(b)
        }
        without {
            for (b, m) in zip(modelBadges, items) { b.place(m.rect, annotIndex: m.annotIndex, zoom: zoom, driver: driver) }
        }
    }

    /// A marker or a 3D pill just outside the page takes its taps too, as do a clip's controls or its problem.
    override func point(inside point: CGPoint, with event: UIEvent?) -> Bool {
        super.point(inside: point, with: event) || markers.contains { $0.point(inside: convert(point, to: $0), with: event) }
            || modelBadges.contains { $0.point(inside: convert(point, to: $0), with: event) }
            || (mediaHostView?.point(inside: convert(point, to: mediaHostView), with: event) ?? false)
    }

    func setPreview(_ r: RenderedImage, rev: Int = 0) {
        previewRev = rev
        without {
            previewLayer.contents = r.image
            previewLayer.backgroundColor = r.solid
        }
        hasPreview = true
    }

    func addTile(_ key: TileStore.Key, image: RenderedImage, frame: CGRect, z: CGFloat) {
        guard tiles[key] == nil else { return }
        let l = CALayer()
        without {
            l.contents = image.image
            l.backgroundColor = image.solid
            l.frame = frame
            l.zPosition = z
            l.contentsGravity = .resize
            l.isOpaque = true
            l.magnificationFilter = .linear
            layer.addSublayer(l)
        }
        tiles[key] = l
    }

    /// Tiles under new keys (an edit's new revision, where it didn't redraw them); the rest keep
    /// theirs, shown until the new revision's cover them.
    func rekeyTiles(_ to: (TileStore.Key) -> TileStore.Key?) {
        for (k, l) in tiles {
            guard let n = to(k), n != k else { continue }
            tiles[k] = nil
            tiles[n] = l
        }
    }

    func removeTiles(where drop: (TileStore.Key) -> Bool) {
        let gone = tiles.filter { drop($0.key) }
        guard !gone.isEmpty else { return }
        without {
            for (k, l) in gone {
                l.removeFromSuperlayer()
                tiles[k] = nil
            }
        }
    }

    // MARK: Live drawing

    /// Drawings made before the core's own (a stroke as it's drawn), each kept until the page's
    /// revision with it is on screen.
    private var overlays: [(layer: CAShapeLayer, until: Int?, recolour: (CAShapeLayer) -> Void)] = []

    func addOverlay(_ l: CAShapeLayer, recolour: @escaping (CAShapeLayer) -> Void) {
        without {
            recolour(l)
            l.frame = bounds
            layer.addSublayer(l)
        }
        overlays.append((l, nil, recolour))
    }

    /// `l` stays until revision `rev` of the page is drawn.
    func keepOverlay(_ l: CALayer, until rev: Int) {
        if let i = overlays.firstIndex(where: { $0.layer === l }) { overlays[i].until = rev }
    }

    /// The page's revision `rev` is on screen: the drawings it now shows go.
    func dropOverlays(through rev: Int) {
        without {
            overlays.removeAll { o in
                guard let u = o.until, u <= rev else { return false }
                o.layer.removeFromSuperlayer()
                return true
            }
        }
    }

    func setHits(_ hits: [[CGRect]], current: Int?) {
        let all = UIBezierPath(), cur = UIBezierPath()
        for (i, h) in hits.enumerated() {
            for r in h { (i == current ? cur : all).append(UIBezierPath(rect: r.applying(.init(scaleX: scale, y: scale)).insetBy(dx: -1, dy: -1))) }
        }
        without {
            hitsLayer.path = hits.isEmpty ? nil : all.cgPath
            currentHitLayer.path = current == nil ? nil : cur.cgPath
        }
    }

    /// The fields to fill (page points), tinted, and the one typed in, outlined: in the danger
    /// colour, not the accent, while its scripts refuse what's typed (`refused`).
    func setFields(_ rects: [CGRect], focused: CGRect?, refused: Bool = false) {
        let p = CGMutablePath()
        for r in rects { p.addRect(r.applying(.init(scaleX: scale, y: scale))) }
        self.refused = refused
        without {
            fieldsLayer.path = rects.isEmpty ? nil : p
            focusLayer.strokeColor = focusColour.cgColor
            focusLayer.path = focused.map { CGPath(roundedRect: $0.applying(.init(scaleX: scale, y: scale)).insetBy(dx: -2, dy: -2), cornerWidth: 3, cornerHeight: 3, transform: nil) }
        }
    }

    /// The outline of the field typed in, in the paper's danger or focus colour.
    private var focusColour: UIColor {
        if refused { return UIColor(resource: .danger).resolvedColor(with: UITraitCollection(userInterfaceStyle: pageTheme.isDark ? .dark : .light)) }
        return pageTheme.isDark ? Palette.darkPageAccent : Palette.fieldFocus
    }

    func setSelection(_ rects: [CGRect]) {
        let p = UIBezierPath()
        for r in rects { p.append(UIBezierPath(rect: r.applying(.init(scaleX: scale, y: scale)))) }
        without { selectionLayer.path = rects.isEmpty ? nil : p.cgPath }
    }

    /// A line, a link or a form field of the page, for VoiceOver.
    private final class PageElement: UIAccessibilityElement {
        let pageRect: CGRect
        private let activate: (@MainActor () -> Void)?

        init(_ container: PageView, label: String, value: String? = nil, rect: CGRect, traits: UIAccessibilityTraits, activate: (@MainActor () -> Void)?) {
            pageRect = rect
            self.activate = activate
            super.init(accessibilityContainer: container)
            accessibilityLabel = label
            accessibilityValue = value
            accessibilityTraits = traits
        }

        override func accessibilityActivate() -> Bool {
            guard let activate else { return false }
            MainActor.assumeIsolated { activate() }
            return true
        }
    }

    private func without(_ f: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        f()
        CATransaction.commit()
    }
}
