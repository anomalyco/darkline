import SwiftUI

/// Everything that sits over the pages or a photo (the bars and pills, the search field and its count,
/// hints, notices, the camera's buttons and pill) is one surface: the system's glass and the colours
/// of what's on it, set together here, so no view can pair a light ground with light words or a dark
/// one with dark. Glass shifts with what's under it (on hardware it lightens over a white page), so
/// it's tinted toward its words' opposite: in dark mode black, its words white; in light mode white,
/// its words near-black; each 7:1 or more over the page least like it (measured on an iPhone 17e).
/// What's on it uses .primary, .secondary and the tint (resolved here, not the glass's own
/// adaptation); a state with a fill of its own (a selected segment, the torch on) sets its colours.
enum Surface {
    static let darkTint = 0.65
    static let lightTint = 0.65
    /// The phone's dock in dark mode, a step more opaque than a pill: a highlight's yellow under it
    /// doesn't lift through its words.
    static let dockTint = 0.8
    /// The reader's top bar in dark mode, the system's own bar tinted (8.6:1 over a white page).
    static let barTint = 0.35
}

extension View {
    /// This view as a surface in `shape`; `interactive`: its glass answers a touch; `glass` false: a state with a fill of its own,
    /// no glass; `darkTint`: its tint in dark mode (nil: a pill's).
    func surface(in shape: some Shape, interactive: Bool = false, glass: Bool = true, darkTint: Double? = nil) -> some View {
        modifier(SurfaceModifier(shape: shape, interactive: interactive, glass: glass, darkTint: darkTint))
    }
}

private struct SurfaceModifier<S: Shape>: ViewModifier {
    let shape: S
    let interactive: Bool
    let glass: Bool
    let darkTint: Double?
    @Environment(\.colorScheme) private var scheme

    func body(content: Content) -> some View {
        let dark = scheme == .dark
        let ink = dark ? Color.white : Color(white: 0.086)
        let tinted: Glass = dark ? .regular.tint(.black.opacity(darkTint ?? Surface.darkTint)) : .regular.tint(.white.opacity(Surface.lightTint))
        content
            .foregroundStyle(ink, ink.opacity(0.72))
            .tint(ink)
            .glassEffect(glass ? tinted.interactive(interactive) : .identity, in: shape)
    }
}
