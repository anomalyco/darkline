import CoreGraphics
import Foundation
import ReaderFFI
import os

/// The Rust core through its C interface (crates/ffi, reader.h; `import ReaderFFI`). The core is
/// safe to call from several threads at once, so tiles render in parallel.
final class FfiDocument: PdfDocument, @unchecked Sendable {
    private let doc: OpaquePointer
    /// The core's handle (an editing session begins on it).
    var handle: OpaquePointer { doc }
    let pageCount: Int
    let pageSizes: [CGSize]
    /// The core has no title call yet: the file's name shows.
    let title: String? = nil
    private static let log = Logger(subsystem: Perf.subsystem, category: "core")

    /// Opens the file at `url`, with `password` for a protected one (the core keeps none).
    private let sizesExact: Bool
    let layoutHints: LayoutHints
    let isPdf: Bool
    let isEditable: Bool
    let canConvertToPdf: Bool
    let capabilities: UInt64
    let formatName: String

    init(url: URL, password: String?, start: Int) throws {
        var d: OpaquePointer?
        // The core reads the password during the call only; this copy is wiped after it.
        var secret = password.map { Array($0.utf8) }
        defer { if secret != nil { secret!.withUnsafeMutableBytes { _ = memset_s($0.baseAddress, $0.count, 0, $0.count) } } }
        let status = url.withUnsafeFileSystemRepresentation { path in
            guard secret != nil else { return reader_open_path(path, nil, 0, &d) }
            return secret!.withUnsafeBufferPointer { reader_open_path(path, $0.baseAddress, $0.count, &d) }
        }
        guard status == READER_STATUS_OK, let d else { throw FfiError(status) }
        doc = d
        pageCount = Int(reader_page_count(d))
        // Thrown before every stored property is set, so `deinit` won't close it: closed here.
        guard pageCount > 0 else {
            reader_close(d)
            throw FfiError(READER_STATUS_INVALID_PDF)
        }
        // A forged page count (millions of pages from a tiny file) refused before the sizes'
        // buffer is made for it, as the core refuses to fill one (READER_STATUS_LIMIT).
        guard pageCount <= Self.maxPages else {
            reader_close(d)
            throw FfiError(READER_STATUS_LIMIT)
        }
        // In one call; a long document's quickly, the pages around `start` exactly. `start` is
        // where it was left, which a file shorter now (another app saved it) may not have.
        let start = min(max(start, 0), pageCount - 1)
        let shown = (max(start - 2, 0)..<min(start + 6, pageCount)).map(UInt32.init)
        var sizes = [ReaderSize](repeating: ReaderSize(width: 612, height: 792), count: pageCount)
        var exact: UInt32 = 0
        let sized = reader_page_sizes(d, 0, shown, shown.count, &sizes, sizes.count, &exact)
        guard sized == READER_STATUS_OK else {
            reader_close(d)
            throw FfiError(sized)
        }
        pageSizes = sizes.map { CGSize(width: CGFloat($0.width), height: CGFloat($0.height)) }
        sizesExact = exact != 0
        let h = reader_page_hints(d)
        layoutHints = LayoutHints(twoPages: h & UInt32(READER_HINT_TWO_PAGES) != 0,
                                  coverAlone: h & UInt32(READER_HINT_COVER_ALONE) != 0,
                                  rightToLeft: h & UInt32(READER_HINT_RIGHT_TO_LEFT) != 0)
        let caps = reader_document_capabilities(d)
        capabilities = caps
        isEditable = reader_document_is_editable(d)
        isPdf = reader_document_format(d) == UInt32(READER_FORMAT_PDF)
        canConvertToPdf = caps & UInt64(READER_CAP_CONVERT_TO_PDF) != 0
        formatName = Self.readFormatName(of: d)
    }

    /// The document as edited, shaped `like` the one before it, or (its pages moved: added,
    /// removed, turned, reordered) read again from it (the caller checked its count: `maxPages`).
    init(edited handle: OpaquePointer, like: FfiDocument, pagesMoved: Bool = false) {
        doc = handle
        sizesExact = true
        layoutHints = like.layoutHints
        let caps = reader_document_capabilities(handle)
        capabilities = caps
        isEditable = reader_document_is_editable(handle)
        isPdf = reader_document_format(handle) == UInt32(READER_FORMAT_PDF)
        canConvertToPdf = caps & UInt64(READER_CAP_CONVERT_TO_PDF) != 0
        formatName = Self.readFormatName(of: handle)
        guard pagesMoved else {
            pageCount = like.pageCount
            pageSizes = like.pageSizes
            return
        }
        let n = Int(reader_page_count(handle))
        var sizes = [ReaderSize](repeating: ReaderSize(width: 612, height: 792), count: n)
        var exact: UInt32 = 0
        _ = reader_page_sizes(handle, UInt32(READER_PAGE_SIZES_EXACT), nil, 0, &sizes, sizes.count, &exact)
        pageCount = n
        pageSizes = sizes.map { CGSize(width: CGFloat($0.width), height: CGFloat($0.height)) }
    }

    /// The most pages a document may have here: the core's cap on one sizes buffer
    /// (MAX_BULK_PAGE_SIZES, crates/ffi/src/lib.rs), checked before the app makes its own.
    static let maxPages = 1 << 20

    /// A document a call opened (an edit session's from its journal), its pages read exactly. One
    /// past `maxPages` is closed and refused (READER_STATUS_LIMIT).
    init(opened handle: OpaquePointer) throws {
        let n = Int(reader_page_count(handle))
        guard n <= Self.maxPages else {
            reader_close(handle)
            throw FfiError(READER_STATUS_LIMIT)
        }
        doc = handle
        sizesExact = true
        let h = reader_page_hints(handle)
        layoutHints = LayoutHints(twoPages: h & UInt32(READER_HINT_TWO_PAGES) != 0,
                                  coverAlone: h & UInt32(READER_HINT_COVER_ALONE) != 0,
                                  rightToLeft: h & UInt32(READER_HINT_RIGHT_TO_LEFT) != 0)
        let caps = reader_document_capabilities(handle)
        capabilities = caps
        isEditable = reader_document_is_editable(handle)
        isPdf = reader_document_format(handle) == UInt32(READER_FORMAT_PDF)
        canConvertToPdf = caps & UInt64(READER_CAP_CONVERT_TO_PDF) != 0
        formatName = Self.readFormatName(of: handle)
        var sizes = [ReaderSize](repeating: ReaderSize(width: 612, height: 792), count: n)
        var exact: UInt32 = 0
        _ = reader_page_sizes(handle, UInt32(READER_PAGE_SIZES_EXACT), nil, 0, &sizes, sizes.count, &exact)
        pageCount = n
        pageSizes = sizes.map { CGSize(width: CGFloat($0.width), height: CGFloat($0.height)) }
    }

    deinit { reader_close(doc) }

    func makeSelection() -> TextSelection? { TextSelection(document: doc) }

    func exactPageSizes() -> [CGSize]? {
        guard !sizesExact else { return nil }
        var sizes = [ReaderSize](repeating: ReaderSize(width: 612, height: 792), count: pageCount)
        var exact: UInt32 = 0
        guard reader_page_sizes(doc, UInt32(READER_PAGE_SIZES_EXACT), nil, 0, &sizes, sizes.count, &exact) == READER_STATUS_OK else { return nil }
        return sizes.map { CGSize(width: CGFloat($0.width), height: CGFloat($0.height)) }
    }

    private static let sRGB = CGColorSpace(name: CGColorSpace.sRGB)!

    /// Renders in Core Animation's own format (opaque BGRX, rows on 64-byte boundaries), so the
    /// image goes to the screen as it is, without a conversion or a copy when it's committed. Notes
    /// are left off: the reader draws them as markers of one size (`NoteDriver`).
    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, annotations: Bool, theme: PageTheme) -> RenderedImage? {
        draw(page: page, scale: scale, rect: rect, cancel: cancel, annotations: annotations, hiding: nil, theme: theme)
    }

    func render(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, hiding: Int, theme: PageTheme) -> RenderedImage? {
        draw(page: page, scale: scale, rect: rect, cancel: cancel, annotations: true, hiding: hiding, theme: theme)
    }

    private func draw(page: Int, scale: CGFloat, rect: CGRect, cancel: Cancel, annotations: Bool, hiding: Int?, theme: PageTheme) -> RenderedImage? {
        let w = Int(rect.width.rounded(.up)), h = Int(rect.height.rounded(.up))
        guard w > 0, h > 0, !cancel.isCancelled else { return nil }
        let stride = (w * 4 + 63) & ~63, size = stride * h
        var rendered: UInt32 = 0
        let pixels = UnsafeMutableRawPointer.allocate(byteCount: size, alignment: 64)
        let flags = UInt32(READER_RENDER_BGRX) | UInt32(READER_RENDER_NO_NOTES)
            | (annotations ? 0 : UInt32(READER_RENDER_NO_ANNOTATIONS))
        let px = pixels.assumingMemoryBound(to: UInt8.self)
        let status = if let hiding {
            reader_render_hiding_themed(doc, UInt32(page), Float(scale), UInt32(rect.minX), UInt32(rect.minY), UInt32(w), UInt32(h), px, stride, size, cancel.handle, flags, theme.bits, UInt32(hiding), &rendered)
        } else {
            reader_render_themed(doc, UInt32(page), Float(scale), UInt32(rect.minX), UInt32(rect.minY), UInt32(w), UInt32(h), px, stride, size, cancel.handle, flags, theme.bits, &rendered)
        }
        guard status == READER_STATUS_OK else {
            pixels.deallocate()
            if status != READER_STATUS_CANCELLED { Self.log.error("render page \(page): \(Self.lastError, privacy: .public)") }
            return nil
        }
        // All one colour: the colour, the pixels let go at once (B, G, R, X).
        if rendered & UInt32(READER_RENDERED_SOLID) != 0 {
            let p = pixels.assumingMemoryBound(to: UInt8.self)
            let colour = CGColor(srgbRed: CGFloat(p[2]) / 255, green: CGFloat(p[1]) / 255, blue: CGFloat(p[0]) / 255, alpha: 1)
            pixels.deallocate()
            return RenderedImage(image: nil, solid: colour)
        }
        // The image reads the core's pixels where they are, and frees them with itself.
        guard let provider = CGDataProvider(dataInfo: nil, data: pixels, size: size, releaseData: { _, data, _ in UnsafeMutableRawPointer(mutating: data).deallocate() }),
              let image = CGImage(width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: stride,
                                  space: Self.sRGB,
                                  bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
                                  provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        else { return nil }
        return RenderedImage(image: image, solid: nil)
    }

    func outline() -> [OutlineItem] {
        var o: OpaquePointer?
        guard reader_outline_open(doc, &o) == READER_STATUS_OK, let o else { return [] }
        defer { reader_outline_free(o) }
        var n = 0, len = 0
        guard let items = reader_outline_items(o, &n), n > 0 else { return [] }
        let strings = reader_outline_strings(o, &len)
        // Depth first with depths: a stack of open entries' children.
        var stack: [[OutlineItem]] = [[]]
        var depths: [Int] = []
        func closeTo(_ depth: Int) {
            while depths.count > depth, let last = depths.popLast() {
                _ = last
                let kids = stack.removeLast()
                var parent = stack[stack.count - 1].removeLast()
                parent.children = kids.isEmpty ? nil : kids
                stack[stack.count - 1].append(parent)
            }
        }
        for i in 0..<n {
            let it = items[i]
            closeTo(Int(it.depth))
            let title = Self.string(strings, Int(it.title_offset), Int(it.title_len))
            let dest: Destination? = it.page >= 0 ? .page(Int(it.page), it.top.isNaN ? nil : CGPoint(x: 0, y: CGFloat(it.top))) : nil
            let action = it.action_len > 0 ? Self.string(strings, Int(it.action_offset), Int(it.action_len)) : nil
            var item = OutlineItem(id: i, title: title, destination: dest, children: nil)
            item.ocgAction = action
            stack[stack.count - 1].append(item)
            stack.append([])
            depths.append(Int(it.depth))
        }
        closeTo(0)
        return stack[0]
    }

    // MARK: Layers

    /// Whether the document declares layers the panel can show.
    var hasLayers: Bool { reader_document_has_layers(doc) }
    var hasMedia: Bool { reader_document_has_media(doc) }
    /// Whether the document reflows (its text laid out by `reflow(_:cancel:)`).
    var isReflowable: Bool { capabilities & UInt64(READER_CAP_REFLOWABLE) != 0 }
    /// Whether its pagination may still change (a reflowable document not all laid out yet).
    var isPaginationProvisional: Bool { reader_document_pagination_is_provisional(doc) }

    /// Bumped on every change to the layer state: tiles of another generation are stale.
    var layerGeneration: UInt64 { reader_document_layer_generation(doc) }

    /// The panel's rows (depth first, parents before their children) and the state they were read
    /// with; nil when the core can't read them.
    func layers() -> LayerSnapshot? {
        var state = ReaderLayerState()
        guard let list = reader_layers_open(doc, &state) else { return nil }
        defer { reader_layers_free(list) }
        let count = reader_layers_items(list, nil, 0)
        var raw = [ReaderLayerRow](repeating: ReaderLayerRow(), count: count)
        let rowsRead = raw.withUnsafeMutableBufferPointer { reader_layers_items(list, $0.baseAddress, $0.count) }
        guard rowsRead == count else { return nil }
        let length = reader_layers_strings(list, nil, 0)
        var bytes = [UInt8](repeating: 0, count: length)
        let bytesRead = bytes.withUnsafeMutableBufferPointer { reader_layers_strings(list, $0.baseAddress, $0.count) }
        guard bytesRead == length else { return nil }
        let rows: [LayerRow] = bytes.withUnsafeBufferPointer { buffer in
            raw.map { row in
                let start = Int(row.name_offset)
                let end = start + Int(row.name_len)
                let name = end <= buffer.count ? String(decoding: buffer[start..<end], as: UTF8.self) : ""
                return LayerRow(id: row.id, parent: Int(row.parent), depth: Int(row.depth), flags: row.flags, radioGroup: Int(row.radio_group), name: name)
            }
        }
        return LayerSnapshot(rows: rows, isDefault: state.is_default != 0, generation: state.generation)
    }

    /// Turn a layer on or off from the panel: a `/Locked` group doesn't move.
    func setLayerVisible(id: UInt64, visible: Bool) -> LayerToggleResult {
        var generation: UInt64 = 0
        let toggle = reader_layer_set_visible(doc, id, visible, &generation)
        switch ReaderLayerToggle(rawValue: toggle) {
        case READER_LAYER_TOGGLE_CHANGED: return .changed(generation: generation)
        case READER_LAYER_TOGGLE_LOCKED: return .locked
        case READER_LAYER_TOGGLE_NOT_FOUND: return .notFound
        default: return .unchanged(generation: generation)
        }
    }

    /// Back to the document's default layer configuration: whether it moved.
    func resetLayers() -> Bool { reader_layers_reset(doc, nil) }

    /// Run a `SetOCGState` action as JSON: whether any layer's visibility changed (a `/Locked`
    /// group moves: the action is the document's own instruction).
    func applySetOcgState(json: String) -> Bool { json.withCString { reader_layers_apply_ocg_state(doc, $0, nil) } }

    /// Whether the catalog asks to open in presentation mode (`/PageMode /FullScreen`).
    var isFullScreen: Bool { reader_page_hints(doc) & UInt32(READER_HINT_FULL_SCREEN) != 0 }

    /// Page `page`'s `/Trans` and `/Dur`; nil when the core fails (`lastError` says why).
    func pagePresentation(page: Int) -> PagePresentation? {
        var p = ReaderPagePresentation()
        guard reader_page_presentation(doc, UInt32(page), &p) == READER_STATUS_OK else { return nil }
        let transition: PageTransition? = p.has_transition != 0
            ? PageTransition(style: p.style, duration: p.duration, dimension: p.dimension, motion: p.motion,
                             direction: p.direction, scale: p.scale, opaque: p.opaque != 0)
            : nil
        return PagePresentation(transition: transition, duration: p.has_duration != 0 ? p.page_duration : nil)
    }

    /// A `/GoToR` destination resolved against this document: the page (0-based) and its top in
    /// page points (nil when the destination names none), or nil when it names no page.
    func resolveRemoteDest(page: Int, top: CGFloat?, destName: String?) -> (page: Int, top: CGFloat?)? {
        var found: UInt32 = 0
        var at: Float = .nan
        let status: ReaderStatus
        if let destName {
            status = destName.withCString { reader_resolve_remote_dest(doc, Int32(page), Float(top ?? .nan), $0, &found, &at) }
        } else {
            status = reader_resolve_remote_dest(doc, Int32(page), Float(top ?? .nan), nil, &found, &at)
        }
        guard status == READER_STATUS_OK else { return nil }
        return (Int(found), at.isNaN ? nil : CGFloat(at))
    }

    func links(page: Int) -> [PageLink] {
        var l: OpaquePointer?
        guard reader_links_open(doc, UInt32(page), &l) == READER_STATUS_OK, let l else { return [] }
        defer { reader_links_free(l) }
        var n = 0, len = 0
        guard let items = reader_links_items(l, &n) else { return [] }
        let strings = reader_links_strings(l, &len)
        return (0..<n).compactMap { decoded(items[$0], strings, page: page) }
    }

    /// A form widget's non-script actions (a push button's SubmitForm or Launch), carried as the
    /// links' records so a tap works with the document's scripts off.
    func widgetActions(page: Int, widget: UInt64) -> [PageLink] {
        var l: OpaquePointer?
        guard reader_widget_actions_open(doc, UInt32(page), UInt32(truncatingIfNeeded: widget), &l) == READER_STATUS_OK, let l else { return [] }
        defer { reader_links_free(l) }
        var n = 0, len = 0
        guard let items = reader_links_items(l, &n) else { return [] }
        let strings = reader_links_strings(l, &len)
        return (0..<n).compactMap { decoded(items[$0], strings, page: page) }
    }

    /// One ReaderLink as the page link the reader acts on. A URI the app doesn't open stays a
    /// link (a tap says so in the pill, never silently nothing); a submit or a launch is data.
    private func decoded(_ it: ReaderLink, _ strings: UnsafePointer<UInt8>?, page: Int) -> PageLink? {
        let rect = Self.rect(it.rect)
        if it.kind == UInt32(READER_LINK_SET_OCG_STATE) {
            // The action as JSON, and whether it chains /Next to a GoTo page destination.
            let json = it.uri_len > 0 ? Self.string(strings, Int(it.uri_offset), Int(it.uri_len)) : ""
            let navigates = it.page >= 0
            let target = navigates ? Int(it.page) : page
            return PageLink(rect: rect, destination: .page(target, it.top.isNaN ? nil : CGPoint(x: 0, y: CGFloat(it.top))), ocgAction: json, ocgNavigates: navigates)
        }
        if it.kind == UInt32(READER_LINK_NAMED) {
            let name = it.view_len > 0 ? Self.string(strings, Int(it.view_offset), Int(it.view_len)) : ""
            return PageLink(rect: rect, destination: .named(NamedAction(code: it.view_kind, name: name)))
        }
        if it.kind == UInt32(READER_LINK_GOTOR) {
            // Another file's name as the document writes it, never resolved or opened here.
            let file = it.uri_len > 0 ? Self.string(strings, Int(it.uri_offset), Int(it.uri_len)) : ""
            let hint = it.hint_len > 0 ? Self.string(strings, Int(it.hint_offset), Int(it.hint_len)) : ""
            let hasName = it.flags & UInt32(READER_GOTOR_FLAG_HAS_DEST_NAME) != 0
            return PageLink(rect: rect, destination: .remote(RemoteDestination(
                file: file,
                hint: hint,
                blocked: it.flags & UInt32(READER_GOTOR_FLAG_BLOCKED) != 0,
                newWindow: it.flags & UInt32(READER_GOTOR_FLAG_NEW_WINDOW) != 0,
                destName: hasName ? (it.view_len > 0 ? Self.string(strings, Int(it.view_offset), Int(it.view_len)) : "") : nil,
                destPage: it.page >= 0 ? Int(it.page) : nil,
                destTop: it.top.isNaN ? nil : CGFloat(it.top))))
        }
        if it.kind == UInt32(READER_LINK_GOTO_3D) {
            guard it.page >= 0 else { return nil }
            let name = it.view_len > 0 ? Self.string(strings, Int(it.view_offset), Int(it.view_len)) : nil
            return PageLink(rect: rect, destination: .model(page: Int(it.page), annot: Int(it.annot), view: Model3DLink(kind: it.view_kind, index: Int(it.view_index), name: name)))
        }
        if it.kind == UInt32(READER_LINK_SUBMIT_FORM) {
            let json = it.uri_len > 0 ? Self.string(strings, Int(it.uri_offset), Int(it.uri_len)) : ""
            guard let submit = SubmitAction(json: json) else { return nil }
            return PageLink(rect: rect, destination: .submit(submit))
        }
        if it.kind == UInt32(READER_LINK_LAUNCH) {
            let target = it.uri_len > 0 ? Self.string(strings, Int(it.uri_offset), Int(it.uri_len)) : ""
            return PageLink(rect: rect, destination: .launch(target))
        }
        if it.page >= 0 { return PageLink(rect: rect, destination: .page(Int(it.page), it.top.isNaN ? nil : CGPoint(x: 0, y: CGFloat(it.top)))) }
        let uri = it.uri_len > 0 ? Self.string(strings, Int(it.uri_offset), Int(it.uri_len)) : ""
        if LinkPolicy.allowed(uri), let url = URL(string: uri) { return PageLink(rect: rect, destination: .url(url)) }
        // Kept, not dropped: a tap says in the pill why it wasn't opened.
        return PageLink(rect: rect, destination: .disallowedUri(uri))
    }

    /// Whether page `page` has media, as a bit per kind (1 << READER_MEDIA_SOUND ... 1 << _3D;
    /// 0: none). Cheap: it reuses the page's media list, read once and kept, so the scroll path may ask.
    func mediaFlags(page: Int) -> UInt32 {
        var flags: UInt32 = 0
        guard reader_page_media_flags(doc, UInt32(page), &flags) == READER_STATUS_OK else { return 0 }
        return flags
    }

    /// Whether page `page` has any media at all.
    func hasMedia(page: Int) -> Bool { mediaFlags(page: page) != 0 }

    /// Page `page`'s media in /Annots order, one record a clip (a Sound, a Movie, a Screen
    /// rendition, a RichMedia asset or a 3D model). Reads dictionaries only: no clip is decoded.
    func media(page: Int) -> [PageMedia] {
        var list: OpaquePointer?
        guard reader_page_media(doc, UInt32(page), &list) == READER_STATUS_OK, let list else { return [] }
        defer { reader_media_list_free(list) }
        var n = 0, len = 0
        guard let items = reader_media_items(list, &n), n > 0 else { return [] }
        let strings = reader_media_strings(list, &len)
        _ = len
        return (0..<n).map { i in
            let m = items[i]
            return PageMedia(
                index: Int(m.index), kind: m.kind, flags: m.flags, tempPolicy: m.temp_policy,
                size: Int64(bitPattern: m.size), rect: Self.rect(m.rect),
                title: Self.string(strings, Int(m.title_offset), Int(m.title_len)),
                ext: Self.string(strings, Int(m.ext_offset), Int(m.ext_len)),
                mime: Self.string(strings, Int(m.mime_offset), Int(m.mime_len)),
                uri: Self.string(strings, Int(m.uri_offset), Int(m.uri_len)))
        }
    }

    /// Opens media `index` of `page` (a `PageMedia.index`) as a random-access stream over the
    /// core's bytes: a window into the file for an unfiltered clip, a decode or a private spill
    /// file otherwise. Nil when it can't be opened (`FfiDocument.lastError` says why). Close the
    /// stream when the player is done.
    func openMediaStream(page: Int, index: Int, cancel: Cancel? = nil) -> MediaStream? {
        var stream: OpaquePointer?
        var length: UInt64 = 0
        var flags: UInt32 = 0
        let status = reader_media_stream_open(doc, UInt32(page), UInt32(index), cancel?.handle, &stream, &length, &flags)
        guard status == READER_STATUS_OK, let stream else {
            if status != READER_STATUS_CANCELLED {
                Self.log.error("a media stream did not open: \(Self.lastError, privacy: .public)")
            }
            return nil
        }
        var ml = 0, el = 0
        let mime = Self.string(reader_media_stream_mime(stream, &ml), 0, ml)
        let ext = Self.string(reader_media_stream_ext(stream, &el), 0, el)
        return MediaStream(handle: stream, byteLength: Int64(bitPattern: length), mime: mime, ext: ext,
                           zeroCopy: flags & UInt32(READER_MEDIA_STREAM_ZERO_COPY) != 0)
    }

    /// Writes media `index` of `page` into `fd`, a descriptor open for writing on a new file (the
    /// caller's own: duplicated here, closed by the caller): the bytes written, or nil
    /// (`FfiDocument.lastError`). Off the main thread: the core decodes once, straight into the file.
    func writeMedia(page: Int, index: Int, fd: Int32, cancel: Cancel? = nil) -> Int64? {
        var written: UInt64 = 0
        let status = reader_media_write_fd(doc, UInt32(page), UInt32(index), fd, cancel?.handle, &written)
        guard status == READER_STATUS_OK else {
            if status != READER_STATUS_CANCELLED {
                Self.log.error("a media stream could not be written: \(Self.lastError, privacy: .public)")
            }
            return nil
        }
        return Int64(bitPattern: written)
    }

    func text(page: Int) -> PageText {
        var t: OpaquePointer?
        guard reader_text_open(doc, UInt32(page), &t) == READER_STATUS_OK, let t else { return .empty }
        var nw = 0, nc = 0
        let chars = reader_text_chars(t, &nc)
        guard let words = reader_text_words(t, &nw), let chars else { return PageText(words: [], handle: t) }
        let out = (0..<nw).map { i in
            let w = words[i]
            let first = Int(w.first)
            return TextWord(rect: Self.rect(w.bbox), line: first < nc ? Int(chars[first].line) : 0, chars: first..<(first + Int(w.count)))
        }
        return PageText(words: out, handle: t)
    }

    func search(_ query: String, cancel: Cancel, found: ([SearchPage]) -> Void) {
        // A range of pages at a time, so hits show as they come.
        var first = 0
        while first < pageCount, !cancel.isCancelled {
            var s: OpaquePointer?
            let status = query.withCString { reader_search(doc, $0, UInt32(READER_SEARCH_IGNORE_DIACRITICS), UInt32(first), 16, 0, cancel.handle, &s) }
            guard status == READER_STATUS_OK, let s else { return }
            var nh = 0, nr = 0
            let hits = reader_search_hits(s, &nh)
            let rects = reader_search_rects(s, &nr)
            var page = -1
            var current: [[CGRect]] = []
            var spans: [Range<Int>] = []
            var batch: [SearchPage] = []
            for i in 0..<nh {
                guard let h = hits?[i], let rects else { continue }
                if Int(h.page) != page {
                    if !current.isEmpty { batch.append(SearchPage(page: page, hits: current, spans: spans)) }
                    page = Int(h.page)
                    current = []
                    spans = []
                }
                current.append((0..<Int(h.rect_count)).map { Self.rect(rects[Int(h.first_rect) + $0]) })
                spans.append(Int(h.start)..<Int(max(h.end, h.start)))
            }
            if !current.isEmpty { batch.append(SearchPage(page: page, hits: current, spans: spans)) }
            reader_search_free(s)
            if !batch.isEmpty { found(batch) }
            first += 16
        }
    }

    private static func rect(_ r: ReaderRect) -> CGRect {
        CGRect(x: CGFloat(r.x0), y: CGFloat(r.y0), width: CGFloat(r.x1 - r.x0), height: CGFloat(r.y1 - r.y0))
    }

    private static func string(_ bytes: UnsafePointer<UInt8>?, _ offset: Int, _ len: Int) -> String {
        guard let bytes, len > 0 else { return "" }
        return String(decoding: UnsafeBufferPointer(start: bytes + offset, count: len), as: UTF8.self)
    }

    /// The format's name: the core gives its byte count, then fills the buffer.
    private static func readFormatName(of doc: OpaquePointer) -> String {
        let n = reader_document_format_name(doc, nil, 0)
        guard n > 0 else { return "" }
        var bytes = [UInt8](repeating: 0, count: n)
        let written = bytes.withUnsafeMutableBufferPointer { reader_document_format_name(doc, $0.baseAddress, $0.count) }
        guard written > 0 else { return "" }
        return String(decoding: bytes.prefix(min(written, n)), as: UTF8.self)
    }

    /// What the catalog says about scripts (READER_JS_* bits): a few dictionary lookups, no VM, 0
    /// for a document without any.
    var scriptHints: UInt32 { reader_document_javascript(doc) }

    /// How many repairs reading the file has needed so far (none for a sound file).
    var repairs: Int { reader_document_repairs(doc, nil, 0) }

    /// The whole document written as `format` (READER_EXPORT_*) into a new file at `url`, as the
    /// reading flow reads it, and how many tables went in (none: Excel holds the text instead).
    /// Off the main thread: a long document takes seconds.
    func export(format: UInt32, to url: URL, cancel: Cancel) -> (status: ReaderStatus, tables: Int, error: String) {
        let fd = open(url.path, O_WRONLY | O_CREAT | O_TRUNC, 0o644)
        guard fd >= 0 else { return (READER_STATUS_IO, 0, "") }
        defer { close(fd) }
        var report = ReaderExportReport()
        let status = reader_export(doc, format, fd, cancel.handle, &report)
        var error = ""
        if status != READER_STATUS_OK, status != READER_STATUS_CANCELLED {
            error = Self.lastError
            Self.log.error("export \(format): \(error, privacy: .public)")
        }
        return (status, Int(report.tables), error)
    }

    // MARK: Reflow

    /// The document's current reflow options (nil when it isn't reflowable or the core fails).
    func reflowOptions() -> BookReflowOptions? {
        var s: OpaquePointer?
        guard reader_document_reflow_options_json(doc, &s) == READER_STATUS_OK, let text = Self.readerString(s) else { return nil }
        return try? JSONDecoder().decode(BookReflowOptions.self, from: Data(text.utf8))
    }

    /// A copy of a reflowable document laid out with `opts` (the original stays open). Off the main
    /// thread: laying out a whole book takes as long as it takes.
    func reflow(_ opts: BookReflowOptions, cancel: Cancel? = nil) throws -> FfiDocument {
        let data = try JSONEncoder().encode(opts)
        var out: OpaquePointer?
        let status = data.withUnsafeBytes { buf in
            reader_document_reflow(doc, buf.bindMemory(to: UInt8.self).baseAddress, buf.count, cancel?.handle, &out)
        }
        guard status == READER_STATUS_OK else { throw FfiError(status) }
        guard let out else { throw FfiError(READER_STATUS_INTERNAL) }
        return try FfiDocument(opened: out)
    }

    /// A copy with every page laid out (nil when pagination is already exact). Off the main thread.
    func settlePagination(cancel: Cancel? = nil) throws -> FfiDocument? {
        var out: OpaquePointer?
        let status = reader_document_settle_pagination(doc, cancel?.handle, &out)
        guard status == READER_STATUS_OK else { throw FfiError(status) }
        guard let out else { return nil }
        return try FfiDocument(opened: out)
    }

    /// This place on page `page` (with its top in page points when `top` is given) as the core's
    /// DocLocation JSON, for `locate(_:)` in a reflowed copy.
    func anchorAt(page: Int, top: Float?) -> String? {
        guard let p = UInt32(exactly: page) else { return nil }
        let validTop = top.flatMap { $0.isFinite ? $0 : nil }
        var s: OpaquePointer?
        guard reader_document_anchor_at_json(doc, p, validTop != nil, validTop ?? 0, &s) == READER_STATUS_OK else { return nil }
        return Self.readerString(s)
    }

    /// Where a DocLocation JSON is in this document: its 0-based page and top (nil when none), or nil
    /// when this document has no such place.
    func locate(_ json: String) -> (page: Int, top: Float?)? {
        guard !json.isEmpty else { return nil }
        let data = Data(json.utf8)
        var page: UInt32 = UInt32.max
        var hasTop = false
        var top: Float = .nan
        let status = data.withUnsafeBytes { buf in
            reader_document_locate_json(doc, buf.bindMemory(to: UInt8.self).baseAddress, buf.count, &page, &hasTop, &top)
        }
        guard status == READER_STATUS_OK, page != UInt32.max else { return nil }
        return (Int(page), hasTop && !top.isNaN ? top : nil)
    }

    /// A ReaderString as a Swift string, freeing it.
    private static func readerString(_ s: OpaquePointer?) -> String? {
        guard let s else { return nil }
        defer { reader_string_free(s) }
        var len = 0
        guard let bytes = reader_string_utf8(s, &len) else { return nil }
        return String(decoding: UnsafeBufferPointer(start: bytes, count: len), as: UTF8.self)
    }

    static var lastError: String { String(cString: reader_last_error()) }
}

/// A failed call's status, worded for the person who asked.
struct FfiError: LocalizedError {
    let status: ReaderStatus
    /// The core's message for the log, read on the failing thread.
    let detail: String
    init(_ status: ReaderStatus) {
        self.status = status
        detail = FfiDocument.lastError
    }

    /// The document needs a password: none was given, or it wasn't right.
    var wantsPassword: Bool { status == READER_STATUS_PASSWORD_NEEDED || status == READER_STATUS_PASSWORD_WRONG }

    /// The format code a format error's message names ("epub: EPUB support is turned off…"),
    /// when it names one.
    var formatCode: String? {
        var text = detail
        for p in ["format_disabled: ", "invalid_document: "] where text.hasPrefix(p) {
            text.removeFirst(p.count)
        }
        guard let colon = text.firstIndex(of: ":") else { return nil }
        let code = String(text[..<colon]).trimmingCharacters(in: .whitespaces)
        guard !code.isEmpty, code.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || $0 == "-" || $0 == "_" || $0 == ".") }) else { return nil }
        return code
    }

    /// The built-in format a disabled-format failure names, from the core's message when it names
    /// one, else from `url`'s extension in the format registry.
    func disabledFormat(for url: URL) -> Core.FormatInfo? {
        if let code = formatCode, let f = Core.format(code: code) { return f }
        return Core.format(forExtension: url.pathExtension)
    }

    var errorDescription: String? {
        switch status {
        case READER_STATUS_IO: Strings.errorIo
        case READER_STATUS_INVALID_PDF: Strings.damaged
        case READER_STATUS_TRUNCATED: Strings.truncated
        case READER_STATUS_ENCRYPTED: Strings.errorEncrypted
        case READER_STATUS_DRM_PROTECTED: Strings.openDrmBody
        case READER_STATUS_FORMAT_DISABLED: Strings.openFormatDisabledGeneric
        case READER_STATUS_INVALID_DOCUMENT: Strings.openDamagedDocument
        default: Strings.errorOther(detail)
        }
    }
}

/// A reflowable document's layout options (reader_core::ReflowOptions as the core's JSON spells it).
struct BookReflowOptions: Codable, Equatable, Sendable {
    /// Where the book's text takes its face: the publisher's font, one of the three standard faces,
    /// or a named family.
    enum Font: Equatable, Sendable {
        case publisher, serif, sans, mono, named(String)
    }

    /// How lines align: as the book asks, ragged to the line's start, or both edges.
    enum Align: String, Codable, Sendable { case publisher, start, justify }

    /// Whether chapters flow as separate page groups or one continuous scroll-like chapter.
    enum Pagination: String, Codable, Sendable {
        case paginated
        case continuousChapter = "continuous_chapter"
    }

    var pageWidthPt: Float
    var pageHeightPt: Float
    var font: Font
    var fontSizePt: Float
    var lineHeight: Float
    var marginHorizontalPt: Float
    var marginVerticalPt: Float
    var align: Align
    var hyphenate: Bool
    var publisherStyles: Bool
    var pagination: Pagination
    var eager: Bool

    enum CodingKeys: String, CodingKey {
        case pageWidthPt = "page_width_pt"
        case pageHeightPt = "page_height_pt"
        case font
        case fontSizePt = "font_size_pt"
        case lineHeight = "line_height"
        case marginHorizontalPt = "margin_horizontal_pt"
        case marginVerticalPt = "margin_vertical_pt"
        case align
        case hyphenate
        case publisherStyles = "publisher_styles"
        case pagination
        case eager
    }
}

extension BookReflowOptions.Font: Codable {
    private enum Keys: String, CodingKey { case named }

    init(from decoder: Decoder) throws {
        if let single = try? decoder.singleValueContainer(), let raw = try? single.decode(String.self) {
            switch raw {
            case "publisher": self = .publisher
            case "serif": self = .serif
            case "sans": self = .sans
            case "mono": self = .mono
            default:
                throw DecodingError.dataCorruptedError(in: single, debugDescription: "unknown reflow font \(raw)")
            }
            return
        }
        let keyed = try decoder.container(keyedBy: Keys.self)
        self = .named(try keyed.decode(String.self, forKey: .named))
    }

    func encode(to encoder: Encoder) throws {
        switch self {
        case .publisher, .serif, .sans, .mono:
            var c = encoder.singleValueContainer()
            try c.encode(name)
        case let .named(name):
            var k = encoder.container(keyedBy: Keys.self)
            try k.encode(name, forKey: .named)
        }
    }

    private var name: String {
        switch self {
        case .publisher: "publisher"
        case .serif: "serif"
        case .sans: "sans"
        case .mono: "mono"
        case .named: "publisher"
        }
    }
}
