import Foundation

/// The host a dialog may show: ASCII only, with every label outside ASCII in its RFC 3492
/// `xn--` form. A name in another script (a Cyrillic `а` in `аpple.com`) is then shown as the
/// resolver reads it and never as the look-alike it imitates.
enum HostText {
    /// The host a resolver reads: ASCII letters lowered, non-ASCII labels punycoded, a port kept.
    /// nil when a label can't be encoded, so the caller shows nothing rather than a raw look-alike.
    static func ascii(_ text: String) -> String? {
        // A mail address names a host only after its '@'.
        if let at = text.lastIndex(of: "@") {
            let local = String(text[..<at])
            guard local.allSatisfy(\.isASCII), let domain = asciiHost(String(text[text.index(after: at)...])) else { return nil }
            return local + "@" + domain
        }
        return asciiHost(text)
    }

    /// `host[:port]` with its DNS labels in ASCII; an IPv6 literal has no labels to convert.
    private static func asciiHost(_ input: String) -> String? {
        guard !input.isEmpty else { return nil }
        if input.hasPrefix("[") { return input.allSatisfy(\.isASCII) ? input.lowercased() : nil }
        var host = input
        var port = ""
        if let colon = host.lastIndex(of: ":"), !host[..<colon].contains(":") {
            let digits = host[host.index(after: colon)...]
            if !digits.isEmpty, digits.allSatisfy({ $0.isASCII && $0.isNumber }) {
                port = ":" + digits
                host = String(host[..<colon])
            }
        }
        if host.contains(":") { return port.isEmpty && host.allSatisfy(\.isASCII) ? host.lowercased() : nil }
        var labels: [String] = []
        for label in host.split(separator: ".", omittingEmptySubsequences: false) {
            if label.allSatisfy(\.isASCII) {
                labels.append(label.lowercased())
            } else if let encoded = Punycode.encode(label.lowercased()) {
                labels.append("xn--" + encoded)
            } else {
                return nil
            }
        }
        return labels.joined(separator: ".") + port
    }
}

/// RFC 3492 punycode of one label, without its `xn--` (reader_core::url's encoder, and the same
/// answers).
private enum Punycode {
    /// nil when a code point is out of range or the arithmetic would overflow: fail closed.
    static func encode(_ label: String) -> String? {
        let base: UInt32 = 36, tmin: UInt32 = 1, tmax: UInt32 = 26
        func digit(_ d: UInt32) -> Character {
            Character(UnicodeScalar(UInt8(d < 26 ? 97 + d : 48 + d - 26)))
        }
        func adapt(_ start: UInt32, _ points: UInt32, _ first: Bool) -> UInt32 {
            var delta = first ? start / 700 : start / 2
            delta += delta / points
            var k: UInt32 = 0
            while delta > ((base - tmin) * tmax) / 2 {
                delta /= base - tmin
                k += base
            }
            return k + (base - tmin + 1) * delta / (delta + 38)
        }
        let scalars: [UInt32] = label.unicodeScalars.map(\.value)
        var out = label.filter(\.isASCII)
        let basic = UInt32(out.unicodeScalars.count)
        var handled = basic
        if basic > 0 { out.append("-") }
        var n: UInt32 = 128, delta: UInt32 = 0, bias: UInt32 = 72
        while handled < UInt32(scalars.count) {
            guard let least = scalars.filter({ $0 >= n }).min() else { return nil }
            let (span, spanOverflow) = (least - n).multipliedReportingOverflow(by: handled + 1)
            guard !spanOverflow else { return nil }
            let (sum, sumOverflow) = delta.addingReportingOverflow(span)
            guard !sumOverflow else { return nil }
            delta = sum
            n = least
            for scalar in scalars {
                if scalar < n {
                    let (next, overflow) = delta.addingReportingOverflow(1)
                    guard !overflow else { return nil }
                    delta = next
                }
                if scalar == n {
                    var q = delta
                    var k = base
                    while true {
                        let t = k <= bias ? tmin : (k >= bias + tmax ? tmax : k - bias)
                        if q < t { break }
                        out.append(digit(t + (q - t) % (base - t)))
                        q = (q - t) / (base - t)
                        k += base
                    }
                    out.append(digit(q))
                    bias = adapt(delta, handled + 1, handled == basic)
                    delta = 0
                    handled += 1
                }
            }
            let (nextDelta, deltaOverflow) = delta.addingReportingOverflow(1)
            guard !deltaOverflow else { return nil }
            delta = nextDelta
            let (nextPoint, pointOverflow) = n.addingReportingOverflow(1)
            guard !pointOverflow else { return nil }
            n = nextPoint
        }
        return out
    }
}
