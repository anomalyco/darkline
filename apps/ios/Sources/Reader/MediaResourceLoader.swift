import AVFoundation
import UniformTypeIdentifiers

/// Serves a page's clip to AVFoundation straight from the core's stream, with no file: an asset under
/// the app's own scheme (reader-media://), each byte range the player asks for read from the core (a
/// window into the PDF for an unfiltered clip, so no copy of the clip is made) a chunk at a time.
/// AVFoundation calls it on its own serial queue, where all its state lives; the stream is closed
/// with it.
final class MediaResourceLoader: NSObject, AVAssetResourceLoaderDelegate, @unchecked Sendable {
    static let scheme = "reader-media"
    /// A response's size: a 100 MB movie in about 800 reads, and a seek's first frame never waits on
    /// a long copy.
    private static let chunk = 128 * 1024

    private let queue = DispatchQueue(label: "media-loader", qos: .userInitiated)
    private let stream: MediaStream
    private let contentType: String?
    /// Data requests being answered, a chunk each in turn, so a seek's request isn't stuck behind a
    /// read to the end, and a cancel lands between chunks.
    private var pending: [AVAssetResourceLoadingRequest] = []
    private var pumping = false
    private var closed = false

    /// `mime` and `ext`: what the document declares, for a stream whose bytes the core couldn't name.
    init(stream: MediaStream, mime: String, ext: String) {
        self.stream = stream
        let mime = stream.mime.isEmpty ? mime : stream.mime
        let ext = stream.ext.isEmpty ? ext : stream.ext
        contentType = (UTType(mimeType: mime) ?? UTType(filenameExtension: ext))?.identifier
    }

    /// The asset that reads through this loader. `token` makes each open's address its own;
    /// references out of the clip (a movie's to other files or the network) are refused.
    func asset(token: String, page: Int, index: Int, ext: String) -> AVURLAsset {
        let ext = ext.filter { $0.isASCII && ($0.isLetter || $0.isNumber) }
        let asset = AVURLAsset(url: URL(string: "\(Self.scheme)://clip/\(token)/\(page)/\(index).\(ext.isEmpty ? "bin" : ext)")!,
                               options: [AVURLAssetReferenceRestrictionsKey: AVAssetReferenceRestrictions.forbidAll.rawValue])
        asset.resourceLoader.setDelegate(self, queue: queue)
        return asset
    }

    /// No more reads: what's waiting fails, and the stream is let go.
    func close() {
        queue.async { [self] in
            closed = true
            for r in pending where !r.isFinished && !r.isCancelled { r.finishLoading(with: CocoaError(.userCancelled)) }
            pending = []
            stream.close()
        }
    }

    func resourceLoader(_ loader: AVAssetResourceLoader, shouldWaitForLoadingOfRequestedResource request: AVAssetResourceLoadingRequest) -> Bool {
        guard !closed, request.request.url?.scheme == Self.scheme else { return false }
        if let info = request.contentInformationRequest {
            info.contentType = contentType
            info.contentLength = stream.byteLength
            info.isByteRangeAccessSupported = true
            info.isEntireLengthAvailableOnDemand = true
        }
        guard request.dataRequest != nil else {
            request.finishLoading()
            return true
        }
        pending.append(request)
        pump()
        return true
    }

    func resourceLoader(_ loader: AVAssetResourceLoader, didCancel request: AVAssetResourceLoadingRequest) {
        pending.removeAll { $0 === request }
    }

    private func pump() {
        guard !pumping else { return }
        pumping = true
        queue.async { [self] in serve() }
    }

    /// One chunk for each waiting request, then again while any wait.
    private func serve() {
        pumping = false
        guard !closed else { return }
        let length = stream.byteLength
        for r in pending where !r.isFinished && !r.isCancelled {
            guard let d = r.dataRequest else {
                r.finishLoading()
                continue
            }
            let end = d.requestsAllDataToEndOfResource ? length : min(length, d.requestedOffset + Int64(d.requestedLength))
            let at = d.currentOffset
            guard at < end else {
                r.finishLoading()
                continue
            }
            let bytes = stream.read(at: at, maxLength: Int(min(Int64(Self.chunk), end - at)))
            guard !bytes.isEmpty else {
                r.finishLoading(with: CocoaError(.fileReadCorruptFile))
                continue
            }
            d.respond(with: bytes)
            if d.currentOffset >= end { r.finishLoading() }
        }
        pending.removeAll { $0.isFinished || $0.isCancelled }
        if !pending.isEmpty { pump() }
    }
}
