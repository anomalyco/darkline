import Foundation

/// A page's media written out as a file (Save media…): Caches/Media/<document entry>/<name>,
/// never Documents (Files lists it), protected while the device is locked. Playback writes nothing
/// (MediaResourceLoader reads the core's stream). Three ways out, no timers: the document closes,
/// launch sweeps the whole folder (nothing in it outlives the process), memory runs short.
enum MediaCache {
    static var root: URL { URL.cachesDirectory.appending(path: "Media", directoryHint: .isDirectory) }

    static func folder(_ entry: UUID) -> URL { root.appending(path: entry.uuidString, directoryHint: .isDirectory) }

    /// At launch: what an earlier run left, gone, off the main thread.
    static func sweep() {
        let root = self.root
        DispatchQueue.global(qos: .utility).async { try? FileManager.default.removeItem(at: root) }
    }

    /// The document's files, gone.
    static func remove(_ entry: UUID) {
        let dir = folder(entry)
        DispatchQueue.global(qos: .utility).async { try? FileManager.default.removeItem(at: dir) }
    }

    /// Media `index` of `page` written as `name` in the document's folder: its file, or nil. Off
    /// the main thread: the core decodes once, straight into the file.
    static func write(_ doc: FfiDocument, page: Int, index: Int, name: String, entry: UUID) -> URL? {
        let dir = folder(entry), fm = FileManager.default
        let complete: [FileAttributeKey: Any] = [.protectionKey: FileProtectionType.complete]
        guard (try? fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: complete)) != nil else { return nil }
        let url = dir.appending(path: name)
        try? fm.removeItem(at: url)
        // Made with its protection class, then opened without O_CREAT: the class is already set.
        guard fm.createFile(atPath: url.path, contents: nil, attributes: complete) else { return nil }
        let fd = open(url.path, O_WRONLY | O_TRUNC)
        guard fd >= 0 else {
            try? fm.removeItem(at: url)
            return nil
        }
        let written = doc.writeMedia(page: page, index: index, fd: fd)
        close(fd)
        guard written != nil else {
            try? fm.removeItem(at: url)
            return nil
        }
        return url
    }

    /// A file name from a clip's title (what a name can't hold dropped, at most 80 characters), else
    /// `fallback`, with `ext`.
    static func fileName(_ title: String, fallback: String, ext: String) -> String {
        let kept = title.unicodeScalars.filter { s in
            !["/", ":", "\\"].contains(s) && s.properties.generalCategory != .control && s.properties.generalCategory != .format
        }
        var name = String(String.UnicodeScalarView(kept)).trimmingCharacters(in: .whitespacesAndNewlines)
        while name.hasPrefix(".") { name.removeFirst() }
        name = String(name.prefix(80)).trimmingCharacters(in: .whitespacesAndNewlines)
        if name.isEmpty { name = fallback }
        let e = ext.filter { $0.isASCII && ($0.isLetter || $0.isNumber) }
        return e.isEmpty || name.lowercased().hasSuffix("." + e.lowercased()) ? name : name + "." + e
    }
}
