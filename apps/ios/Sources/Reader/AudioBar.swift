import SwiftUI

/// A page's sound playing while the pages are read: one capsule above the dock (its radius half its
/// height), its items 44 points and one inset (4) from its edge: play or pause, the place (a
/// scrubber and the time, tabular, left to right in every language), and Close. It plays on
/// whichever page is on screen.
struct AudioBar: View {
    let media: MediaPlayback
    let clip: MediaPlayback.Clip
    /// Where a finger drags the scrubber, until it lets go.
    @State private var scrub: Double?

    private var shown: Double { scrub ?? media.time }

    var body: some View {
        HStack(spacing: 4) {
            Button { media.toggle() } label: {
                Image(systemName: media.playing ? "pause.fill" : (media.ended ? "arrow.clockwise" : "play.fill"))
                    .font(.body.weight(.semibold))
                    .frame(width: 44, height: 44)
                    .contentShape(.capsule)
            }
            .accessibilityLabel(media.playing ? Strings.mediaPause : (media.ended ? Strings.mediaPlayAgain : Strings.mediaPlay))
            .accessibilityIdentifier("audio-play")
            Slider(value: Binding(get: { shown }, set: { s in
                scrub = s
                media.seek(to: s, exact: false)
            }), in: 0...max(media.duration, 0.1)) { editing in
                guard !editing, let s = scrub else { return }
                media.seek(to: s, exact: true)
                scrub = nil
            }
            .accessibilityLabel(clip.title)
            .accessibilityValue(MediaTime.pair(shown, media.duration))
            Text(MediaTime.pair(shown, media.duration))
                .font(.footnote.monospacedDigit())
                .lineLimit(1)
                .fixedSize()
                .accessibilityHidden(true)
            Button { media.toggleMute() } label: {
                Image(systemName: media.muted ? "speaker.slash.fill" : "speaker.wave.2.fill")
                    .font(.body.weight(.semibold))
                    .frame(width: 44, height: 44)
                    .contentShape(.capsule)
            }
            .accessibilityLabel(media.muted ? Strings.mediaUnmute : Strings.mediaMute)
            .accessibilityIdentifier("audio-mute")
            Button { media.stop() } label: {
                Image(systemName: "xmark")
                    .font(.body.weight(.semibold))
                    .frame(width: 44, height: 44)
                    .contentShape(.capsule)
            }
            .accessibilityLabel(Strings.mediaClose)
            .accessibilityIdentifier("audio-close")
        }
        .environment(\.layoutDirection, .leftToRight)
        .padding(4)
        .surface(in: .capsule, interactive: true)
        .frame(maxWidth: 480)
        .padding(.horizontal, 16)
        .accessibilityElement(children: .contain)
        .accessibilityLabel(clip.title)
    }
}
