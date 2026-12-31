import Foundation
import ReaderFFI
import os

/// The C interface version this app reads (`READER_ABI_VERSION` in crates/ffi/src/lib.rs).
enum Native {
    static let ABI: UInt32 = 56
}

/// The core's process-wide settings and caches.
enum Core {
    /// A registered built-in document format as `reader_formats_json` describes it.
    struct FormatInfo: Codable, Hashable, Identifiable, Sendable {
        let id: Int
        let code: String
        let settingsId: String
        let name: String
        let bit: UInt32
        let enabled: Bool
        let extensions: [String]
        let mimeTypes: [String]
        let utTypes: [String]
    }

    /// The registry's formats and the file types that are enabled now.
    struct Formats: Codable, Sendable {
        let enabledExtensions: [String]
        let enabledMimeTypes: [String]
        let enabledUtTypes: [String]
        let formats: [FormatInfo]
    }

    /// The formats turned off in Settings, by code. Storing what is off (not what is on) leaves a
    /// format added in a later build on by default.
    static let disabledFormatsKey = "formats-disabled"

    /// Bounds what the core keeps between calls, before the first document: a thirty-second of what
    /// the system leaves the app, 48 to 96 MB (os_proc_available_memory is 0 in the simulator).
    static func configure() {
        // A mismatch is a packaging bug (a stale framework beside this source), not a document's:
        // say so in the log and in Debug, without taking a reader down on launch.
        let loaded = reader_abi_version()
        if loaded != Native.ABI {
            Logger(subsystem: Perf.subsystem, category: "core")
                .fault("the core is interface \(loaded), this app reads \(Native.ABI)")
        }
        assert(loaded == Native.ABI, "the native library is interface \(loaded), this app reads \(Native.ABI)")
        reader_set_memory_budget(min(max(os_proc_available_memory() / 32, 48 << 20), 96 << 20))
    }

    /// Lets go of every cache the core can make again (a memory warning, the app out of sight), off
    /// the main thread.
    static func trim() {
        DispatchQueue.global(qos: .utility).async { reader_trim(UInt32(READER_TRIM_ALL)) }
    }

    // MARK: Built-in formats

    /// The registry's enabled file types and formats as JSON, or nil when the core fails.
    static func formatsRawJSON() -> String? {
        var out: OpaquePointer?
        guard reader_formats_json(&out) == READER_STATUS_OK, let out else { return nil }
        defer { reader_string_free(out) }
        var len = 0
        guard let bytes = reader_string_utf8(out, &len) else { return nil }
        return String(decoding: UnsafeBufferPointer(start: bytes, count: len), as: UTF8.self)
    }

    /// The registry's formats and enabled file types, or nil when the core fails.
    static func formats() -> Formats? {
        guard let json = formatsRawJSON() else { return nil }
        let decoder = JSONDecoder()
        decoder.keyDecodingStrategy = .convertFromSnakeCase
        return try? decoder.decode(Formats.self, from: Data(json.utf8))
    }

    static func setEnabledFormats(_ mask: UInt32) { reader_set_enabled_formats(mask) }
    static func enabledFormats() -> UInt32 { reader_enabled_formats() }
    static func registeredFormats() -> UInt32 { reader_registered_formats() }

    static func disabledFormatCodes() -> Set<String> {
        Set(UserDefaults.standard.stringArray(forKey: disabledFormatsKey) ?? [])
    }

    static func saveDisabledFormatCodes(_ codes: Set<String>) {
        UserDefaults.standard.set(Array(codes).sorted(), forKey: disabledFormatsKey)
    }

    /// The registered format with `code` (its code or settings id).
    static func format(code: String) -> FormatInfo? {
        formats()?.formats.first { $0.code == code || $0.settingsId == code }
    }

    /// The registered format a file with `extension` (without the dot) names.
    static func format(forExtension ext: String) -> FormatInfo? {
        let e = ext.lowercased()
        guard !e.isEmpty else { return nil }
        return formats()?.formats.first { $0.extensions.contains { $0.lowercased() == e } }
    }

    /// Applies the switches saved in Settings: every registered format starts on and only those
    /// turned off are cleared from the mask, so a format added in a later build opens without a visit
    /// to Settings.
    static func applySavedFormats() {
        var mask = registeredFormats()
        let disabled = disabledFormatCodes()
        if !disabled.isEmpty, let info = formats() {
            for f in info.formats where disabled.contains(f.code) || disabled.contains(f.settingsId) {
                mask &= ~f.bit
            }
        }
        reader_set_enabled_formats(mask)
    }

    /// Turns a format on or off, saves the choice and applies it to the core.
    static func setFormatEnabled(code: String, enabled: Bool) {
        var disabled = disabledFormatCodes()
        if enabled {
            disabled.remove(code)
            if let f = format(code: code) { disabled.remove(f.settingsId) }
        } else {
            disabled.insert(code)
        }
        saveDisabledFormatCodes(disabled)
        applySavedFormats()
    }

    /// Whether `code` is on (absent from the disabled set).
    static func isFormatEnabled(code: String) -> Bool {
        let disabled = disabledFormatCodes()
        if disabled.contains(code) { return false }
        if let f = format(code: code), disabled.contains(f.settingsId) { return false }
        return true
    }
}
