import CoreGraphics
import Foundation
import ReaderFFI

/// A page's media as the core lists it: a Sound clip, a Movie, a Screen rendition, a RichMedia
/// asset or a 3D model. `index` is its place in the page's /Annots (`openMediaStream` takes it),
/// `rect` is page points from the top-left, `size` a length hint (0: unknown; the stream says it),
/// and `title`, `mime`, `ext` and `uri` what the file declares (empty when none).
struct PageMedia: Sendable, Equatable, Hashable {
    let index: Int
    /// READER_MEDIA_SOUND, _MOVIE, _SCREEN, _RICH or _3D.
    let kind: UInt32
    /// READER_MEDIA_* flags.
    let flags: UInt32
    /// `/P /TF`: 0 never, 1 extract, 2 access, 3 always.
    let tempPolicy: UInt32
    let size: Int64
    let rect: CGRect
    let title: String
    let ext: String
    let mime: String
    let uri: String

    /// Its bytes are in the file: they can be streamed or written out.
    var isEmbedded: Bool { flags & UInt32(READER_MEDIA_EMBEDDED) != 0 }
    /// A path or URL the document names: reported, never opened, nothing to stream.
    var isExternal: Bool { flags & UInt32(READER_MEDIA_EXTERNAL) != 0 }
    var hasPoster: Bool { flags & UInt32(READER_MEDIA_HAS_POSTER) != 0 }
    var isHidden: Bool { flags & UInt32(READER_MEDIA_HIDDEN) != 0 }
    /// A video container, not audio.
    var hasVideo: Bool { flags & UInt32(READER_MEDIA_HAS_VIDEO) != 0 }
    /// The core can stream it (`FfiDocument.openMediaStream`).
    var isPlayable: Bool { flags & UInt32(READER_MEDIA_PLAYABLE) != 0 }

    static func == (a: PageMedia, b: PageMedia) -> Bool {
        a.index == b.index && a.kind == b.kind && a.flags == b.flags && a.tempPolicy == b.tempPolicy
            && a.size == b.size && a.rect == b.rect && a.title == b.title && a.ext == b.ext
            && a.mime == b.mime && a.uri == b.uri
    }

    func hash(into hasher: inout Hasher) {
        hasher.combine(index)
        hasher.combine(kind)
        hasher.combine(flags)
        hasher.combine(tempPolicy)
        hasher.combine(size)
        hasher.combine(rect.minX)
        hasher.combine(rect.minY)
        hasher.combine(rect.maxX)
        hasher.combine(rect.maxY)
        hasher.combine(title)
        hasher.combine(ext)
        hasher.combine(mime)
        hasher.combine(uri)
    }
}

/// A clip's bytes as a random-access stream over the core's own backing (a window into the PDF for
/// an unfiltered clip, a bounded decode in RAM, or a private spill file): `byteLength` bytes, the
/// `mime` and `ext` sniffed from them, and `zeroCopy` when they are the file's own. Reads and
/// `close` are serialised, so a player may read from its own queue; close it when the player is
/// done (a stream is freed with the last reference).
final class MediaStream: @unchecked Sendable {
    private let lock = NSLock()
    private var handle: OpaquePointer?
    let byteLength: Int64
    let mime: String
    let ext: String
    let zeroCopy: Bool

    init(handle: OpaquePointer, byteLength: Int64, mime: String, ext: String, zeroCopy: Bool) {
        self.handle = handle
        self.byteLength = byteLength
        self.mime = mime
        self.ext = ext
        self.zeroCopy = zeroCopy
    }

    /// Copies at most `maxLength` bytes from `offset`: the bytes read, empty at or past the end
    /// (or when the stream is closed or fails). Read a chunk at a time, as a player asks.
    func read(at offset: Int64, maxLength: Int) -> Data {
        guard maxLength > 0, offset >= 0 else { return Data() }
        var bytes = Data(count: maxLength)
        let read: Int = lock.withLock {
            guard let handle = self.handle else { return 0 }
            var n = 0
            let status = bytes.withUnsafeMutableBytes { raw in
                reader_media_stream_read_at(handle, UInt64(offset), raw.bindMemory(to: UInt8.self).baseAddress, maxLength, &n)
            }
            return status == READER_STATUS_OK ? n : 0
        }
        bytes.removeSubrange(read...)
        return bytes
    }

    func close() {
        lock.withLock {
            if let handle = self.handle {
                reader_media_stream_free(handle)
            }
            self.handle = nil
        }
    }

    deinit { close() }
}
