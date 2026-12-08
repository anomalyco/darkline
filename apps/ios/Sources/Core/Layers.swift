import Foundation
import ReaderFFI

/// One row of the layers panel: a group to switch, or a heading from the file's `/Order` that
/// only groups what's under it (a label: no id, no state).
struct LayerRow: Sendable, Hashable {
    /// The layer's id (`LayerId::to_u64`); 0 for a label.
    let id: UInt64
    /// The row's parent's index in the snapshot's list, -1 at the top.
    let parent: Int
    /// 0 at the top, one more for each row above it.
    let depth: Int
    /// READER_LAYER_FLAG_* bits.
    let flags: UInt32
    /// The first radio-button group the group belongs to, -1 for none (turning it on turns its
    /// siblings off).
    let radioGroup: Int
    let name: String

    var isLabel: Bool { flags & UInt32(READER_LAYER_FLAG_LABEL) != 0 }
    var isVisible: Bool { flags & UInt32(READER_LAYER_FLAG_VISIBLE) != 0 }
    /// On in the document's default configuration.
    var isDefaultVisible: Bool { flags & UInt32(READER_LAYER_FLAG_DEFAULT_VISIBLE) != 0 }
    /// `/Locked`: the panel can't switch it (a link or an outline action still can).
    var isLocked: Bool { flags & UInt32(READER_LAYER_FLAG_LOCKED) != 0 }
    var hasChildren: Bool { flags & UInt32(READER_LAYER_FLAG_HAS_CHILDREN) != 0 }
    var inRadioGroup: Bool { flags & UInt32(READER_LAYER_FLAG_RADIO_GROUP) != 0 }
}

/// The document's layers at one moment: the panel's rows depth first, with parents before their
/// children, and the state the rows were read with.
struct LayerSnapshot: Sendable {
    let rows: [LayerRow]
    /// Every group is as the file's default configuration has it.
    let isDefault: Bool
    /// Bumped on every change: tiles rendered with another generation are stale.
    let generation: UInt64
}

/// What a panel toggle did, with the layer state's generation afterwards.
enum LayerToggleResult: Sendable, Equatable {
    /// It moved to the state asked for.
    case changed(generation: UInt64)
    /// It was already in the state asked for.
    case unchanged(generation: UInt64)
    /// `/Locked`: the panel can't switch it.
    case locked
    /// No group has that id.
    case notFound
}
