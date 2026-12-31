import Foundation
import UniformTypeIdentifiers

/// A file's name as a person types it (Save as PDF, Rename): why one won't do, and the file renamed
/// where it is.
enum FileName {
    /// Content types for PDF file pickers: include `.data` alongside `.pdf` because iOS Files
    /// classifies extensionless PDF files as `public.data` rather than `com.adobe.pdf`, greying
    /// them out under `[.pdf]` alone. Folders remain navigable, and the engine validates `%PDF-`
    /// structure on open.
    static let openPdfTypes: [UTType] = [.pdf, .data]

    /// Content types for document-opening pickers: the core's enabled formats' UTIs (EPUB's
    /// `org.idpf.epub-container` when EPUB support is on) plus `.data`, so extensionless PDFs stay
    /// selectable. Pickers that insert, merge or replace PDFs keep `openPdfTypes`.
    static var openDocumentTypes: [UTType] {
        var types: [UTType] = []
        func add(_ t: UTType) { if !types.contains(t) { types.append(t) } }
        let ids = Core.formats()?.enabledUtTypes ?? ["com.adobe.pdf"]
        for id in ids {
            if let t = UTType(id) { add(t) }
            else if id == "org.idpf.epub-container" { add(.epub) }
        }
        if types.isEmpty { add(.pdf) }
        add(.data)
        return types
    }

    /// Whether the file at `url` carries a `%PDF-` header within its first 1024 bytes (ISO 32000-1).
    static func hasPdfHeader(_ url: URL) -> Bool {
        guard let fh = try? FileHandle(forReadingFrom: url) else { return false }
        defer { try? fh.close() }
        guard let head = try? fh.read(upToCount: 1024), head.count >= 5 else { return false }
        return head.range(of: Data("%PDF-".utf8)) != nil
    }
    /// What a file name can't hold here: the path's separator, and the colon Files shows as one.
    private static let forbidden: [Character] = ["/", ":"]

    /// Why `name` (trimmed, without its extension) won't do; nil when it will.
    static func problem(_ name: String) -> String? {
        if name.isEmpty { return Strings.nameEmpty }
        let bad = forbidden.filter { name.contains($0) }
        return bad.isEmpty ? nil : Strings.nameCharacters(bad.map(String.init).joined(separator: " "))
    }

    /// `url` named `name` in its own folder, its extension kept.
    static func target(_ url: URL, _ name: String) -> URL {
        let ext = url.pathExtension
        return url.deletingLastPathComponent().appending(path: ext.isEmpty ? name : name + "." + ext)
    }

    /// Another file in `url`'s folder has `name` (not the file itself in other letter case).
    static func taken(_ url: URL, _ name: String) -> Bool {
        let t = target(url, name)
        return t.path.lowercased() != url.path.lowercased() && FileManager.default.fileExists(atPath: t.path)
    }

    /// The file at `from` renamed `to`, coordinated with its other readers and writers (Files, a
    /// file provider); it fails rather than replace another file.
    static func move(_ from: URL, to: URL) throws {
        let c = NSFileCoordinator()
        var coordinated: NSError?, failure: Error?
        c.coordinate(writingItemAt: from, options: .forMoving, writingItemAt: to, options: .forReplacing, error: &coordinated) { a, b in
            do {
                if a.path.lowercased() != b.path.lowercased(), FileManager.default.fileExists(atPath: b.path) { throw CocoaError(.fileWriteFileExists) }
                c.item(at: a, willMoveTo: b)
                try FileManager.default.moveItem(at: a, to: b)
                c.item(at: a, didMoveTo: b)
            } catch {
                failure = error
            }
        }
        if let e = coordinated ?? failure { throw e }
    }
}
