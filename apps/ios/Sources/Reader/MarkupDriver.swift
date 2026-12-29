import UIKit

/// The markup tools on the page surface. While drawing, a drag (one finger, or the Pencil; two
/// fingers scroll) draws live in the page as the input comes, every coalesced touch, the predicted
/// ones at its tip, and is committed on lift; the live drawing stays until the page's new tiles
/// cover it, so nothing blinks. While reading the Pencil draws with Draw's tool, fingers scroll.
/// A tap picks the annotation under it, else the image, with no mode: a frame with handles to
/// move and resize it, and a menu to recolour an annotation, change its text, or delete it; Add's
/// note or text box goes where the next tap is.
@MainActor
final class MarkupDriver: NSObject, @preconcurrency UIEditMenuInteractionDelegate {
    private unowned let host: ReaderController
    private var session: ReaderSession { host.session }
    private let draw = DrawGesture()
    private let frame = AnnotationFrame()
    private var menu: UIEditMenuInteraction!

    /// The stroke or shape being drawn: its page, its tool, its points (page points) and
    /// pressures, and its live drawing in the page.
    private var drawing: (page: Int, tool: MarkupTool, points: [(CGPoint, CGFloat)], layer: CAShapeLayer)?
    private var predicted: [(CGPoint, CGFloat)] = []

    /// What a tap picked: an annotation, or an image the page draws.
    enum Pick {
        case annotation(DocumentEdit.Annotation)
        case image(DocumentEdit.PageImage)

        var rect: CGRect {
            switch self {
            case let .annotation(a): a.rect
            case let .image(i): i.rect
            }
        }
    }

    /// What's picked, and the rectangle it's being dragged to (page points).
    private(set) var picked: (page: Int, item: Pick)?
    private var dragRect: CGRect?
    /// The picked stamp's angle, shape, opacity and whether it can be kept (read as it's picked).
    private var stamp: DocumentEdit.StampInfo?

    init(host: ReaderController) {
        self.host = host
        super.init()
    }

    func install(in view: UIView, scroll: UIScrollView) {
        draw.addTarget(self, action: #selector(drew(_:)))
        draw.isEnabled = false
        scroll.addGestureRecognizer(draw)
        frame.isHidden = true
        frame.onDrag = { [weak self] in self?.dragged($0, $1, $2) }
        frame.onTurn = { [weak self] in self?.turned($0, $1) }
        frame.onAction = { [weak self] in self?.act($0) ?? false }
        frame.onTap = { [weak self] in self?.tappedPicked($0) }
        view.addSubview(frame)
        menu = UIEditMenuInteraction(delegate: self)
        frame.addInteraction(menu)
    }

    /// Draw on or off, another tool picked up, or Highlight on or off.
    func changed(scroll: UIScrollView) {
        let finger = session.tool?.draws ?? false
        // While reading the Pencil draws (Highlight's drag takes it while that's on).
        draw.isEnabled = finger || !session.highlighting
        draw.allowedTouchTypes = (finger ? [UITouch.TouchType.direct, .pencil] : [.pencil]).map { NSNumber(value: $0.rawValue) }
        scroll.panGestureRecognizer.minimumNumberOfTouches = finger || session.highlighting ? 2 : 1
        if session.tool != nil || session.highlighting { unpick() }
    }

    // MARK: Drawing

    @objc private func drew(_ g: DrawGesture) {
        switch g.state {
        case .began:
            unpick()
            guard let (page, p) = host.pagePoint(nearest: g.location(in: host.view)), let v = host.pageView(page) else { return g.cancel() }
            let tool = session.tool.flatMap { $0.draws ? $0 : nil } ?? session.drawTool
            let l = CAShapeLayer()
            let style = (session.colours[tool] ?? .red).style(.ink)
            l.zPosition = 13
            l.actions = ["path": NSNull()]
            l.fillColor = nil
            if tool == .textBox {
                l.lineDashPattern = [4, 3]
                l.lineWidth = 1
            } else if tool != .ink {
                l.lineWidth = 2 * v.scale
                l.lineCap = .round
                l.lineJoin = .round
            }
            v.addOverlay(l) { [weak host] layer in
                guard let host else { return }
                if tool == .textBox {
                    layer.strokeColor = (host.pageTheme.isDark ? Palette.darkPageAccent : Palette.handle).cgColor
                    return
                }
                let (r, g, b) = host.editorInk((style.red, style.green, style.blue))
                let ink = UIColor(red: CGFloat(r), green: CGFloat(g), blue: CGFloat(b), alpha: 1).cgColor
                if tool == .ink { layer.fillColor = ink } else { layer.strokeColor = ink }
            }
            drawing = (page, tool, [(p, g.pressure)], l)
        case .changed:
            guard drawing != nil else { return }
            for (pt, pressure) in g.take() { add(pt, pressure) }
            predicted = g.predicted.compactMap { pt, pressure in pagePoint(pt).map { ($0, pressure) } }
            redrawLive()
        case .ended:
            for (pt, pressure) in g.take() { add(pt, pressure) }
            predicted = []
            redrawLive()
            commit()
        default:
            if let d = drawing { d.layer.removeFromSuperlayer() }
            drawing = nil
        }
    }

    /// A point of the drawing, in its page's points: within the page (a stroke belongs to the page it
    /// started on, however far the finger goes).
    private func pagePoint(_ inView: CGPoint) -> CGPoint? {
        guard let d = drawing, let v = host.pageView(d.page) else { return nil }
        let p = host.view.convert(inView, to: v)
        let w = v.bounds.width / v.scale, h = v.bounds.height / v.scale
        return CGPoint(x: min(max(p.x / v.scale, 0), w), y: min(max(p.y / v.scale, 0), h))
    }

    private func add(_ inView: CGPoint, _ pressure: CGFloat) {
        guard let p = pagePoint(inView) else { return }
        drawing?.points.append((p, pressure))
    }

    /// The live drawing: ink as an outline whose width follows the pressure, a shape from the first
    /// point to the last, a text box's area dashed.
    private func redrawLive() {
        guard let d = drawing, let v = host.pageView(d.page), let first = d.points.first else { return }
        let k = v.scale
        let pts = (d.points + predicted).map { (CGPoint(x: $0.0.x * k, y: $0.0.y * k), $0.1) }
        let last = pts.last!.0, a = CGPoint(x: first.0.x * k, y: first.0.y * k)
        let path: CGPath
        switch d.tool {
        case .ink: path = Ink.outline(pts, width: CGFloat(Self.inkWidth) * k)
        case .rectangle, .textBox: path = CGPath(rect: CGRect(x: min(a.x, last.x), y: min(a.y, last.y), width: abs(last.x - a.x), height: abs(last.y - a.y)), transform: nil)
        case .arrow: path = Ink.arrow(from: a, to: last, head: 10 * k)
        case .note: return
        }
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        d.layer.path = path
        CATransaction.commit()
    }

    nonisolated static let inkWidth: Float = 3

    private func commit() {
        guard let d = drawing, d.points.count > 0 else { return }
        drawing = nil
        let page = d.page, layer = d.layer, colour = session.colours[d.tool] ?? .red
        let a = d.points.first!.0, b = d.points.last!.0
        let change: @Sendable (DocumentEdit) throws -> DocumentEdit.Change
        switch d.tool {
        case .ink:
            let stroke = d.points
            change = { try $0.addInk(page: page, strokes: [stroke], style: colour.style(.ink, width: Self.inkWidth)) }
        case .rectangle: change = { try $0.addShape(page: page, .rectangle, from: a, to: b, style: colour.style(.rectangle)) }
        case .arrow: change = { try $0.addShape(page: page, .arrow, from: a, to: b, style: colour.style(.arrow)) }
        case .textBox:
            // Typed where it sits: the width dragged (a short drag is a tap's box, growing).
            layer.removeFromSuperlayer()
            session.tool = nil
            host.textBox.begin(page: page, at: a, toX: abs(b.x - a.x) >= 12 ? b.x : nil)
            return
        case .note: return
        }
        // The live drawing stays until the page's new revision covers it.
        session.edit(change) { [weak self] r in
            guard let self, let v = self.host.pageView(page) else { return layer.removeFromSuperlayer() }
            if case .success = r {
                v.keepOverlay(layer, until: self.session.revision(of: page))
                self.host.settleNow(page)
            } else {
                layer.removeFromSuperlayer()
            }
        }
    }

    // MARK: Tapping

    /// A tap on the pages: the annotation under it picked; else `otherwise` (a link, the bars),
    /// or, when it is not on a link (`hasLink`), the image under it (not one that fills most of
    /// the page: a scan's page or a background, where a tap shows and hides the bars).
    func tap(_ inView: CGPoint, hasLink: Bool = false, otherwise: @escaping @MainActor () -> Void) {
        guard let (page, p) = host.pagePoint(nearest: inView), let editing = session.editing else { return otherwise() }
        let area = pageBounds(page).width * pageBounds(page).height
        editing.run({ e -> Pick? in
            if let id = e.hit(page: page, at: p), let a = e.annotations(page: page).first(where: { $0.id == id }) { return .annotation(a) }
            if !hasLink, let i = e.image(page: page, at: p), i.rect.width * i.rect.height < area * Self.backdrop { return .image(i) }
            return nil
        }) { [weak self] r in
            guard let self else { return }
            if case let .success(item?) = r { self.pick(page, item) } else { otherwise() }
        }
    }

    /// An image covering this much of its page or more is the page's backdrop (a scan): not picked by a tap.
    nonisolated private static let backdrop: CGFloat = 0.8

    /// Add's note where the tap is, its text typed next; or a text box typed where it sits, the
    /// caret there. The pages go back to reading.
    func place(_ tool: MarkupTool, at inView: CGPoint) {
        session.tool = nil
        guard let (page, p) = host.pagePoint(nearest: inView) else { return }
        if tool == .note {
            session.textEntry = TextEntry(.note(page: page, at: p))
        } else {
            host.textBox.begin(page: page, at: p, toX: nil)
        }
    }

    /// Annotation `id` of `page` picked (a text box just typed in), as it is now.
    func pick(page: Int, id: UInt64) {
        guard let editing = session.editing else { return }
        editing.run({ $0.annotations(page: page).first { $0.id == id } }) { [weak self] r in
            guard let self, case let .success(a?) = r else { return }
            self.pick(page, .annotation(a))
        }
    }

    /// The picked annotation tapped again at `inView`: a text box is typed in, the caret there.
    private func tappedPicked(_ inView: CGPoint) {
        guard let (page, item) = picked, case let .annotation(a) = item, a.kind == .textBox, a.restylable,
              let (_, p) = host.pagePoint(nearest: inView) else { return }
        unpick()
        host.textBox.begin(editing: a, page: page, at: p)
    }

    /// A picked text box set again at its width in `size` and `color` (as tall as its lines; one its
    /// text wraps nowhere in growing with it, up to the page's edge), one step to undo.
    private func restyleBox(_ a: DocumentEdit.Annotation, page: Int, size: CGFloat, color: (Float, Float, Float)) {
        let pageW = pageBounds(page).width, text = a.text, rect = a.rect, old = CGFloat(a.style.width), id = a.id
        let style = DocumentEdit.Style(red: color.0, green: color.1, blue: color.2, opacity: a.style.opacity, width: Float(size))
        session.edit({ e in
            let grows = TextBoxSet.make(text: text, rect: rect, size: old, color: color, scale: 0)?.wrapsNowhere ?? false
            let room = grows ? CGRect(x: rect.minX, y: rect.minY, width: max(pageW - 8 - rect.minX, size * 2), height: rect.height) : rect
            let r = TextBoxSet.make(text: text, rect: room, size: size, color: color, scale: 0)?.fitted(room, grows: grows, size: size) ?? rect
            return try e.setTextBox(page: page, id: id, rect: r, text: text, style: style)
        }) { [weak self] _ in self?.refresh() }
    }

    /// The topmost annotation of `kind` on `page` picked (a signature just placed), and brought into view.
    func pickNewest(page: Int, kind: DocumentEdit.Kind) {
        guard let editing = session.editing else { return }
        editing.run({ $0.annotations(page: page).last { $0.kind == kind } }) { [weak self] r in
            guard let self, case let .success(a?) = r else { return }
            self.host.reveal(a.rect, page: page)
            self.pick(page, .annotation(a))
        }
    }

    /// The topmost image an editor added to `page` picked (one just put there), to move.
    func pickNewestImage(page: Int) {
        guard let editing = session.editing else { return }
        editing.run({ $0.images(page: page).last { $0.added } }) { [weak self] r in
            guard let self, case let .success(i?) = r else { return }
            self.host.reveal(i.rect, page: page)
            self.pick(page, .image(i))
        }
    }

    /// A tap on a signature field outside markup mode: the signature in it picked, if it has one;
    /// else `otherwise`.
    func pickSignature(at p: CGPoint, page: Int, otherwise: @escaping @MainActor () -> Void) {
        guard let editing = session.editing else { return otherwise() }
        editing.run({ e -> DocumentEdit.Annotation? in
            guard let id = e.hit(page: page, at: p) else { return nil }
            return e.annotations(page: page).first { $0.id == id && $0.kind == .signature }
        }) { [weak self] r in
            if case let .success(a?) = r { self?.pick(page, .annotation(a)) } else { otherwise() }
        }
    }

    private func pick(_ page: Int, _ item: Pick) {
        picked = (page, item)
        stamp = nil
        frame.stampName = nil
        switch item {
        case let .annotation(a):
            frame.resizable = a.resizable
            frame.movable = a.movable
            frame.turnable = a.turnable
            if a.turnable {
                frame.stampName = Strings.stampsNamed(a.text.replacingOccurrences(of: " · ", with: ", "))
                // Its menu once what it can do is known (Save to my stamps for one's own).
                session.editing?.run({ $0.stampInfo(page: page, id: a.id) }) { [weak self] r in
                    if case let .success(info) = r { self?.stamp = info }
                    self?.showMenu()
                }
            }
        case let .image(i):
            frame.resizable = i.movable
            frame.movable = i.movable
            frame.turnable = false
        }
        frame.isHidden = false
        if case let .annotation(a) = item, a.kind == .textBox { host.textBox.prepareDrag(a, page: page) } else { host.textBox.cancelDrag() }
        place()
        if frame.stampName != nil {
            UIAccessibility.post(notification: .layoutChanged, argument: frame)
        } else {
            showMenu()
        }
    }

    func unpick() {
        host.textBox.cancelDrag()
        picked = nil
        dragRect = nil
        frame.isHidden = true
        menu?.dismissMenu()
    }

    /// What's picked as it is now (after a change), or let go if it's gone (an undo).
    func refresh() {
        guard let (page, item) = picked, let editing = session.editing else { return }
        editing.run({ e -> Pick? in
            switch item {
            case let .annotation(a): e.annotations(page: page).first { $0.id == a.id }.map { .annotation($0) }
            case let .image(i): e.images(page: page).first { $0.index == i.index }.map { .image($0) }
            }
        }) { [weak self] r in
            guard let self else { return }
            if case let .success(n?) = r {
                self.picked = (page, n)
                if case let .annotation(a) = n, a.kind == .textBox, self.dragRect == nil { self.host.textBox.prepareDrag(a, page: page) }
                self.place()
            } else {
                self.unpick()
            }
        }
        if case let .annotation(a) = item, a.turnable {
            editing.run({ $0.stampInfo(page: page, id: a.id) }) { [weak self] r in
                if case let .success(info) = r { self?.stamp = info }
            }
        }
    }

    /// The frame over what's picked (or where it's being dragged), in the view.
    func place() {
        guard let (page, item) = picked else { return }
        frame.place(host.rectInView(dragRect ?? item.rect, page: page).insetBy(dx: -6, dy: -6))
    }

    /// The frame dragged: moved (its middle) or resized (a corner); committed when let go.
    private func dragged(_ corner: AnnotationFrame.Grip, _ delta: CGPoint, _ ended: Bool) {
        guard let (page, item) = picked, let v = host.pageView(page) else { return }
        menu.dismissMenu()
        let k = v.scale * host.scrollView.zoomScale
        let d = PageLayout.deltaToPage(CGPoint(x: delta.x / k, y: delta.y / k), rotation: host.pageRotation)
        let dx = d.x, dy = d.y
        let start = item.rect
        var r = start
        // The frame's grips are in the displayed, rotated page; the rectangle is in page space.
        var corner = corner
        switch PageLayout.normalizedRotation(host.pageRotation) {
        case 90:
            corner = switch corner {
            case .topLeft: .bottomLeft
            case .topRight: .topLeft
            case .bottomRight: .topRight
            case .bottomLeft: .bottomRight
            case .middle, .turn: corner
            }
        case 180:
            corner = switch corner {
            case .topLeft: .bottomRight
            case .topRight: .bottomLeft
            case .bottomRight: .topLeft
            case .bottomLeft: .topRight
            case .middle, .turn: corner
            }
        case 270:
            corner = switch corner {
            case .topLeft: .topRight
            case .topRight: .bottomRight
            case .bottomRight: .bottomLeft
            case .bottomLeft: .topLeft
            case .middle, .turn: corner
            }
        default:
            break
        }
        switch corner {
        case .middle: r = r.offsetBy(dx: dx, dy: dy)
        case .topLeft: r = CGRect(x: r.minX + dx, y: r.minY + dy, width: r.width - dx, height: r.height - dy)
        case .topRight: r = CGRect(x: r.minX, y: r.minY + dy, width: r.width + dx, height: r.height - dy)
        case .bottomLeft: r = CGRect(x: r.minX + dx, y: r.minY, width: r.width - dx, height: r.height + dy)
        case .bottomRight: r = CGRect(x: r.minX, y: r.minY, width: r.width + dx, height: r.height + dy)
        case .turn: return
        }
        // Within its page (an image within the room its clip leaves it): moved, the whole of it;
        // resized, cut to it.
        var bounds = pageBounds(page)
        let keepsShape: Bool
        switch item {
        case let .annotation(a): keepsShape = a.kind == .signature || a.kind == .stamp
        case let .image(i):
            keepsShape = true
            bounds = bounds.intersection(i.room)
        }
        if keepsShape, corner != .middle {
            // A signature or a picture keeps its shape: the corner across from the one held stays,
            // the size following the drag's longer way, as far as there's room.
            let k = start.width / max(start.height, 1)
            let left = corner == .topLeft || corner == .bottomLeft, top = corner == .topLeft || corner == .topRight
            let anchor = CGPoint(x: left ? start.maxX : start.minX, y: top ? start.maxY : start.minY)
            let roomW = left ? anchor.x - bounds.minX : bounds.maxX - anchor.x
            let roomH = top ? anchor.y - bounds.minY : bounds.maxY - anchor.y
            let w = max(12, min(max(r.width, r.height * k), roomW, roomH * k)), h = w / k
            r = CGRect(x: left ? anchor.x - w : anchor.x, y: top ? anchor.y - h : anchor.y, width: w, height: h)
        }
        r = r.standardized
        if corner == .middle {
            r.origin.x = min(max(r.minX, bounds.minX), bounds.maxX - r.width)
            r.origin.y = min(max(r.minY, bounds.minY), bounds.maxY - r.height)
        } else if !keepsShape {
            r = r.intersection(bounds)
        }
        guard !r.isNull, r.width >= 4, r.height >= 4 else { return }
        // A text box's text goes with its frame; by a corner, its frame as tall as its lines.
        let box: Bool
        if case let .annotation(a) = item, a.kind == .textBox { box = true } else { box = false }
        if box, let h = host.textBox.drag(to: r, corner: corner != .middle) { r.size.height = h }
        dragRect = r
        place()
        guard ended else { return }
        let to = r
        let change: @Sendable (DocumentEdit) throws -> DocumentEdit.Change
        switch item {
        case let .annotation(a):
            let id = a.id
            if box, corner != .middle {
                // A text box made wider or narrower: set again at that width, as tall as its lines.
                let text = a.text, style = a.style, size = CGFloat(a.style.width), c = (a.style.red, a.style.green, a.style.blue)
                change = { e in
                    let r = TextBoxSet.make(text: text, rect: to, size: size, color: c, scale: 0)?.fitted(to, grows: false, size: size) ?? to
                    return try e.setTextBox(page: page, id: id, rect: r, text: text, style: style)
                }
            } else {
                change = { try $0.move(page: page, id: id, to: to) }
            }
        case let .image(i):
            let index = i.index
            change = { try $0.moveImage(page: page, index: index, to: to) }
        }
        if box { host.textBox.dropped(at: to, corner: corner != .middle) }
        session.edit(change) { [weak self] r in
            if box { self?.host.textBox.landed(page: page, ok: (try? r.get()) != nil) }
            self?.dragRect = nil
            self?.refresh()
            self?.showMenu()
        }
    }

    /// Page `page`, in its own points.
    private func pageBounds(_ page: Int) -> CGRect {
        CGRect(origin: .zero, size: session.sizes.indices.contains(page) ? session.sizes[page] : .zero)
    }

    private func showMenu() {
        guard !frame.isHidden else { return }
        // Above the frame, never over a small annotation (where it would take the drag that moves it).
        let c = UIEditMenuConfiguration(identifier: nil, sourcePoint: CGPoint(x: frame.bounds.midX, y: 0))
        c.preferredArrowDirection = .down
        menu.presentEditMenu(with: c)
    }

    func editMenuInteraction(_ interaction: UIEditMenuInteraction, menuFor configuration: UIEditMenuConfiguration, suggestedActions: [UIMenuElement]) -> UIMenu? {
        guard let (page, item) = picked else { return nil }
        var items: [UIMenuElement] = []
        let delete: @Sendable (DocumentEdit) throws -> DocumentEdit.Change
        switch item {
        case let .image(i):
            let index = i.index
            delete = { try $0.deleteImage(page: page, index: index) }
        case let .annotation(a):
            let box = a.kind == .textBox
            if a.restylable {
                let colours = Palette.Markup.allCases.map { c in
                    UIAction(title: c.name, image: Self.swatch(c.color)) { [weak self] _ in
                        var st = c.style(a.kind == .other ? .ink : a.kind, width: a.style.width)
                        st.opacity = a.style.opacity
                        let style = st
                        if box { return self?.restyleBox(a, page: page, size: CGFloat(a.style.width), color: (st.red, st.green, st.blue)) ?? () }
                        self?.session.edit({ try $0.restyle(page: page, id: a.id, style: style, text: nil) }) { _ in self?.refresh() }
                    }
                }
                items.append(UIMenu(title: Strings.colour, image: UIImage(systemName: "paintpalette"), children: colours))
            }
            if a.turnable {
                items.append(UIAction(title: Strings.stampsTurn, image: UIImage(systemName: "rotate.right")) { [weak self] _ in self?.turn(by: 90) })
                let now = stamp?.opacity ?? 1
                let levels = [0.25, 0.5, 0.75, 1.0].map { v in
                    UIAction(title: "\(Int(v * 100))%", state: abs(now - v) < 0.01 ? .on : .off) { [weak self] _ in
                        self?.session.edit({ try $0.stampOpacity(page: page, id: a.id, v) }) { _ in self?.refresh() }
                    }
                }
                items.append(UIMenu(title: Strings.stampsOpacity, image: UIImage(systemName: "slider.horizontal.3"), children: levels))
                if stamp?.keepable == true {
                    items.append(UIAction(title: Strings.stampsSaveMine, image: UIImage(systemName: "rectangle.stack.badge.plus")) { [weak self] _ in self?.keep() })
                }
            }
            // A text box's size, the box set again at it.
            if box, a.restylable {
                let sizes = TextBoxEditor.sizes.map { v in
                    UIAction(title: "\(Int(v))", state: abs(CGFloat(a.style.width) - v) < 0.01 ? .on : .off) { [weak self] _ in
                        self?.session.textBoxSize = v
                        self?.restyleBox(a, page: page, size: v, color: (a.style.red, a.style.green, a.style.blue))
                    }
                }
                items.append(UIMenu(title: Strings.textSize, image: UIImage(systemName: "textformat.size"), children: sizes))
            }
            if a.kind == .note || box {
                items.append(UIAction(title: Strings.editText, image: UIImage(systemName: "pencil")) { [weak self] _ in
                    guard let self else { return }
                    if box {
                        self.unpick()
                        self.host.textBox.begin(editing: a, page: page, at: nil)
                    } else {
                        self.session.textEntry = TextEntry(.change(page: page, annotation: a), text: a.text)
                    }
                })
            }
            let id = a.id
            delete = { try $0.delete(page: page, ids: [id]) }
        }
        // Destructive last, in red.
        items.append(UIMenu(options: .displayInline, children: [UIAction(title: Strings.delete, image: UIImage(systemName: "trash"), attributes: .destructive) { [weak self] _ in
            self?.unpick()
            self?.session.edit(delete)
        }]))
        return UIMenu(children: items)
    }

    // MARK: Stamps

    /// The picked stamp turned `by` degrees clockwise from where it stands, to a multiple of 15.
    private func turn(by degrees: Double) {
        guard let (page, item) = picked, case let .annotation(a) = item, a.turnable else { return }
        let to = (((stamp?.angle ?? 0) + degrees) / 15).rounded() * 15
        session.edit({ try $0.turnStamp(page: page, id: a.id, to: to) }) { [weak self] _ in
            self?.refresh()
            self?.showMenu()
        }
    }

    /// The round handle dragged `degrees` clockwise (every 15° when let go).
    private func turned(_ degrees: CGFloat, _ ended: Bool) {
        menu.dismissMenu()
        guard ended else { return }
        turn(by: Double(degrees))
    }

    private func keep() {
        guard let (page, item) = picked, case let .annotation(a) = item else { return }
        let handle = StampLibrary.shared.handle
        session.editing?.run({ try $0.keepStamp(handle, page: page, id: a.id) }) { [weak self] r in
            guard case .success = r else { return }
            StampLibrary.shared.changed()
            self?.session.show(hint: Strings.stampsSaved)
        }
    }

    /// A screen reader's action on the picked stamp.
    private func act(_ a: AnnotationFrame.Action) -> Bool {
        guard let (page, item) = picked else { return false }
        let r = item.rect, bounds = pageBounds(page)
        var to = r
        switch a {
        case .turnRight: turn(by: 15); return true
        case .turnLeft: turn(by: -15); return true
        case .left:
            let d = PageLayout.deltaToPage(CGPoint(x: -10, y: 0), rotation: host.pageRotation)
            to = r.offsetBy(dx: d.x, dy: d.y)
        case .right:
            let d = PageLayout.deltaToPage(CGPoint(x: 10, y: 0), rotation: host.pageRotation)
            to = r.offsetBy(dx: d.x, dy: d.y)
        case .up:
            let d = PageLayout.deltaToPage(CGPoint(x: 0, y: -10), rotation: host.pageRotation)
            to = r.offsetBy(dx: d.x, dy: d.y)
        case .down:
            let d = PageLayout.deltaToPage(CGPoint(x: 0, y: 10), rotation: host.pageRotation)
            to = r.offsetBy(dx: d.x, dy: d.y)
        case .bigger, .smaller:
            let k = a == .bigger ? 1.1 : 1 / 1.1
            to = CGRect(x: r.midX - r.width * k / 2, y: r.midY - r.height * k / 2, width: r.width * k, height: r.height * k)
        case .delete:
            guard case let .annotation(an) = item else { return false }
            unpick()
            session.edit({ try $0.delete(page: page, ids: [an.id]) })
            return true
        }
        to.origin.x = min(max(to.minX, bounds.minX), bounds.maxX - to.width)
        to.origin.y = min(max(to.minY, bounds.minY), bounds.maxY - to.height)
        guard case let .annotation(an) = item, to.width <= bounds.width, to.height <= bounds.height else { return false }
        let dest = to
        session.edit({ try $0.move(page: page, id: an.id, to: dest) }) { [weak self] _ in self?.refresh() }
        return true
    }

    /// A colour's swatch for a menu.
    private static func swatch(_ c: UIColor) -> UIImage {
        UIGraphicsImageRenderer(size: CGSize(width: 20, height: 20)).image { ctx in
            c.setFill()
            ctx.cgContext.fillEllipse(in: CGRect(x: 1, y: 1, width: 18, height: 18))
        }.withRenderingMode(.alwaysOriginal)
    }
}

/// A drag that draws: it starts on the first movement (a tap stays a tap), every touch the screen
/// coalesced kept (120 Hz and the Pencil's 240), the predicted ones offered for the tip, and the
/// Pencil's pressure (a finger presses fully).
final class DrawGesture: UIGestureRecognizer {
    private var pending: [(CGPoint, CGFloat)] = []
    private(set) var predicted: [(CGPoint, CGFloat)] = []
    private(set) var pressure: CGFloat = 1
    private var start: CGPoint = .zero

    /// The points come since the last call.
    func take() -> [(CGPoint, CGFloat)] {
        defer { pending = [] }
        return pending
    }

    func cancel() { state = .cancelled }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        guard touches.count == 1, numberOfTouches <= 1, let t = touches.first else { state = .failed; return }
        start = t.location(in: view?.window)
        pending = [(t.location(in: view?.window), Self.pressure(t))]
        pressure = Self.pressure(t)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        guard let t = touches.first else { return }
        let coalesced = event.coalescedTouches(for: t) ?? [t]
        pending += coalesced.map { ($0.location(in: view?.window), Self.pressure($0)) }
        predicted = (event.predictedTouches(for: t) ?? []).map { ($0.location(in: view?.window), Self.pressure($0)) }
        if state == .possible {
            let p = t.location(in: view?.window)
            if t.type == .pencil || hypot(p.x - start.x, p.y - start.y) > 3 { state = .began }
        } else {
            state = .changed
        }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        if let t = touches.first { pending += (event.coalescedTouches(for: t) ?? [t]).map { ($0.location(in: view?.window), Self.pressure($0)) } }
        state = state == .possible ? .failed : .ended
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) { state = .cancelled }

    override func reset() {
        pending = []
        predicted = []
    }

    /// The points are in the window: the driver converts them (the view it's on scrolls).
    override func location(in view: UIView?) -> CGPoint {
        view?.convert(pending.last?.0 ?? start, from: self.view?.window) ?? start
    }

    private static func pressure(_ t: UITouch) -> CGFloat {
        guard t.type == .pencil, t.maximumPossibleForce > 0 else { return 1 }
        return min(max(t.force / t.maximumPossibleForce * 1.6, 0.15), 1)
    }
}

/// Paths for the live drawing.
enum Ink {
    /// An ink stroke's outline: each point widened across its direction by the pressure, joined
    /// smoothly (midpoint curves), with round ends.
    static func outline(_ pts: [(CGPoint, CGFloat)], width: CGFloat) -> CGPath {
        let path = CGMutablePath()
        guard let first = pts.first else { return path }
        if pts.count == 1 {
            let r = width * first.1 / 2
            path.addEllipse(in: CGRect(x: first.0.x - r, y: first.0.y - r, width: 2 * r, height: 2 * r))
            return path
        }
        var left: [CGPoint] = [], right: [CGPoint] = []
        for i in pts.indices {
            let a = pts[max(i - 1, 0)].0, b = pts[min(i + 1, pts.count - 1)].0
            var dx = b.x - a.x, dy = b.y - a.y
            let len = max(hypot(dx, dy), 0.0001)
            dx /= len
            dy /= len
            let r = width * pts[i].1 / 2
            left.append(CGPoint(x: pts[i].0.x - dy * r, y: pts[i].0.y + dx * r))
            right.append(CGPoint(x: pts[i].0.x + dy * r, y: pts[i].0.y - dx * r))
        }
        func smooth(_ p: [CGPoint], into path: CGMutablePath) {
            for i in 1..<p.count {
                let mid = CGPoint(x: (p[i - 1].x + p[i].x) / 2, y: (p[i - 1].y + p[i].y) / 2)
                path.addQuadCurve(to: mid, control: p[i - 1])
            }
            path.addLine(to: p[p.count - 1])
        }
        path.move(to: left[0])
        smooth(left, into: path)
        let end = pts[pts.count - 1]
        path.addArc(center: end.0, radius: width * end.1 / 2, startAngle: atan2(left.last!.y - end.0.y, left.last!.x - end.0.x), endAngle: atan2(right.last!.y - end.0.y, right.last!.x - end.0.x), clockwise: true)
        smooth(right.reversed(), into: path)
        path.addArc(center: first.0, radius: width * first.1 / 2, startAngle: atan2(right[0].y - first.0.y, right[0].x - first.0.x), endAngle: atan2(left[0].y - first.0.y, left[0].x - first.0.x), clockwise: true)
        path.closeSubpath()
        return path
    }

    static func arrow(from a: CGPoint, to b: CGPoint, head: CGFloat) -> CGPath {
        let path = CGMutablePath()
        path.move(to: a)
        path.addLine(to: b)
        let angle = atan2(b.y - a.y, b.x - a.x)
        for s in [CGFloat.pi * 0.85, -CGFloat.pi * 0.85] {
            path.move(to: b)
            path.addLine(to: CGPoint(x: b.x + cos(angle + s) * head, y: b.y + sin(angle + s) * head))
        }
        return path
    }
}

/// The frame around a picked annotation: drag inside to move it, a corner to resize it.
final class AnnotationFrame: UIView {
    enum Grip { case middle, topLeft, topRight, bottomLeft, bottomRight, turn }
    /// What a screen reader does to a picked stamp.
    enum Action { case turnRight, turnLeft, left, right, up, down, bigger, smaller, delete }

    var onDrag: ((Grip, CGPoint, Bool) -> Void)?
    /// The round handle turned this many degrees clockwise; ended when let go.
    var onTurn: ((CGFloat, Bool) -> Void)?
    var onAction: ((Action) -> Bool)?
    /// A tap on what's framed, in the window's coordinates of the frame's superview.
    var onTap: ((CGPoint) -> Void)?
    var movable = true
    var resizable = true {
        didSet { for k in knobs { k.isHidden = !resizable } }
    }
    /// A stamp placed here: a round handle below it turns it.
    var turnable = false {
        didSet { knob.isHidden = !turnable; stem.isHidden = !turnable }
    }
    /// A picked stamp's name, for a screen reader (none: the frame isn't one of its elements).
    var stampName: String? {
        didSet {
            isAccessibilityElement = stampName != nil
            accessibilityLabel = stampName
            accessibilityCustomActions = stampName == nil ? nil : [
                (Strings.stampsTurnRight, Action.turnRight), (Strings.stampsTurnLeft, .turnLeft), (Strings.moveLeft, .left), (Strings.moveRight, .right),
                (Strings.stampsMoveUp, .up), (Strings.stampsMoveDown, .down), (Strings.stampsBigger, .bigger), (Strings.stampsSmaller, .smaller), (Strings.delete, .delete),
            ].map { name, a in UIAccessibilityCustomAction(name: name) { [weak self] _ in self?.onAction?(a) ?? false } }
        }
    }
    private let border = CAShapeLayer()
    private let stem = CAShapeLayer()
    private let knob = UIView(frame: CGRect(x: 0, y: 0, width: 18, height: 18))
    private var knobs: [UIView] = []
    private var grip = Grip.middle
    private var startPoint: CGPoint = .zero
    /// How far below the frame the round handle sits.
    private static let reach: CGFloat = 26

    override init(frame: CGRect) {
        super.init(frame: frame)
        border.fillColor = nil
        border.lineWidth = 1.5
        border.actions = ["path": NSNull()]
        layer.addSublayer(border)
        for _ in 0..<4 {
            let k = UIView(frame: CGRect(x: 0, y: 0, width: 12, height: 12))
            k.backgroundColor = .white
            k.layer.borderWidth = 1.5
            k.layer.cornerRadius = 6
            k.isUserInteractionEnabled = false
            addSubview(k)
            knobs.append(k)
        }
        stem.lineWidth = 1.5
        stem.actions = ["path": NSNull()]
        layer.addSublayer(stem)
        knob.backgroundColor = .white
        knob.layer.borderWidth = 1.5
        knob.layer.cornerRadius = 9
        knob.isUserInteractionEnabled = false
        knob.isHidden = true
        stem.isHidden = true
        addSubview(knob)
        ThemeColor.observe(self) { [unowned self] in
            border.strokeColor = Palette.handle.cgColor
            stem.strokeColor = Palette.handle.cgColor
            knob.layer.borderColor = Palette.handle.cgColor
            for k in knobs { k.layer.borderColor = Palette.handle.cgColor }
        }
        addGestureRecognizer(UIPanGestureRecognizer(target: self, action: #selector(pan(_:))))
        addGestureRecognizer(UITapGestureRecognizer(target: self, action: #selector(tap(_:))))
        isAccessibilityElement = false
    }

    required init?(coder: NSCoder) { fatalError() }

    @objc private func tap(_ g: UITapGestureRecognizer) {
        onTap?(g.location(in: superview))
    }

    /// Around `r` (in the superview), with 22 points to grab outside it (and room for the round
    /// handle below a stamp).
    func place(_ r: CGRect) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let below = turnable ? Self.reach + 10 : 0
        frame = CGRect(x: r.minX - 22, y: r.minY - 22, width: r.width + 44, height: r.height + 44 + below)
        let inner = CGRect(x: 22, y: 22, width: r.width, height: r.height)
        border.frame = bounds
        border.setAffineTransform(.identity)
        border.path = CGPath(rect: inner, transform: nil)
        knob.center = CGPoint(x: inner.midX, y: inner.maxY + Self.reach)
        let s = CGMutablePath()
        s.move(to: CGPoint(x: inner.midX, y: inner.maxY))
        s.addLine(to: CGPoint(x: inner.midX, y: inner.maxY + Self.reach - 9))
        stem.path = s
        let corners = [CGPoint(x: inner.minX, y: inner.minY), CGPoint(x: inner.maxX, y: inner.minY), CGPoint(x: inner.minX, y: inner.maxY), CGPoint(x: inner.maxX, y: inner.maxY)]
        for (k, c) in zip(knobs, corners) { k.center = c }
        CATransaction.commit()
    }

    /// The frame's own rectangle, the annotation's, inside it.
    private var inner: CGRect { CGRect(x: 22, y: 22, width: bounds.width - 44, height: bounds.height - 44 - (turnable ? Self.reach + 10 : 0)) }

    /// Degrees clockwise from where the drag began about the middle, every 15 (as the core
    /// takes them, the frame shown turned meanwhile).
    private func turning(_ p: CGPoint) -> CGFloat {
        let c = CGPoint(x: inner.midX, y: inner.midY)
        let a = atan2(p.y - c.y, p.x - c.x) - atan2(startPoint.y - c.y, startPoint.x - c.x)
        return ((a * 180 / .pi) / 15).rounded() * 15
    }

    @objc private func pan(_ g: UIPanGestureRecognizer) {
        let p = g.location(in: self)
        if g.state == .began, turnable, hypot(p.x - knob.center.x, p.y - knob.center.y) < 26 {
            startPoint = p
            grip = .turn
            return
        }
        if grip == .turn, g.state != .began {
            let d = turning(p)
            let c = CGPoint(x: inner.midX, y: inner.midY)
            border.setAffineTransform(CGAffineTransform(translationX: c.x - bounds.midX, y: c.y - bounds.midY).rotated(by: d * .pi / 180).translatedBy(x: bounds.midX - c.x, y: bounds.midY - c.y))
            let done = g.state == .ended || g.state == .cancelled
            onTurn?(d, g.state == .ended)
            if done { grip = .middle; border.setAffineTransform(.identity) }
            return
        }
        if g.state == .began {
            startPoint = p
            let inner = self.inner
            let near = { (c: CGPoint) in hypot(c.x - p.x, c.y - p.y) < 30 }
            // Well inside the annotation moves it, however small it is; near a corner resizes.
            let core = inner.insetBy(dx: 22 + min(14, inner.width / 4 - 6), dy: 22 + min(14, inner.height / 4 - 6))
            grip = !resizable || core.contains(p) ? .middle
                : near(CGPoint(x: inner.minX, y: inner.minY)) ? .topLeft
                : near(CGPoint(x: inner.maxX, y: inner.minY)) ? .topRight
                : near(CGPoint(x: inner.minX, y: inner.maxY)) ? .bottomLeft
                : near(CGPoint(x: inner.maxX, y: inner.maxY)) ? .bottomRight : .middle
            if grip == .middle, !movable { g.state = .cancelled }
            return
        }
        let t = g.translation(in: superview)
        onDrag?(grip, t, g.state == .ended)
    }
}
