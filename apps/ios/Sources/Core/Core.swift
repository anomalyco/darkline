import Foundation
import ReaderFFI
import os

/// The C interface version this app reads (`READER_ABI_VERSION` in crates/ffi/src/lib.rs).
enum Native {
    static let ABI: UInt32 = 47
}

/// The core's process-wide settings and caches.
enum Core {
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
}
