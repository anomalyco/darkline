import SwiftUI

/// Presentation's floating HUD (DESIGN.md, Bars and pills): one capsule above the bottom safe area,
/// its items 44 high and 4 in from its edge, each a concentric capsule: Previous, the page and the
/// count, Next, Pause or Resume while the page has a `/Dur` (its time draining along the foot), and
/// Done, the trailing item in the primary style.
struct PresentationHUD: View {
    @Bindable var model: PresentationModel

    static let item: CGFloat = 44
    static let inset: CGFloat = 4

    var body: some View {
        HStack(spacing: 0) {
            HUDButton(label: Strings.previousSlide, symbol: "chevron.left") { model.act(.previous) }
                .accessibilityIdentifier("presentation-previous")
            Text(Strings.pageOf(model.page + 1, model.count))
                .monospacedDigit()
                .lineLimit(1)
                .padding(.horizontal, 8)
                .frame(minWidth: Self.item, minHeight: Self.item)
                .accessibilityLabel(Strings.pageOfCount(model.page + 1, model.count))
                .accessibilityIdentifier("presentation-page")
            HUDButton(label: Strings.nextSlide, symbol: "chevron.right") { model.act(.next) }
                .accessibilityIdentifier("presentation-next")
            if model.duration != nil {
                HUDButton(label: model.paused ? Strings.resumeAutoAdvance : Strings.pauseAutoAdvance, symbol: model.paused ? "play.fill" : "pause.fill") {
                    model.act(.toggleAuto)
                }
                .accessibilityIdentifier("presentation-auto")
            }
            Button { model.act(.exit) } label: {
                Text(Strings.done)
                    .fontWeight(.semibold)
                    .onPrimaryInk()
                    .padding(.horizontal, 16)
                    .frame(minWidth: Self.item, minHeight: Self.item)
                    .contentShape(.capsule)
            }
            .buttonStyle(.plain)
            .primaryBackground(in: .capsule)
            .fixedSize()
            .layoutPriority(1)
            .accessibilityLabel(Strings.exitPresentation)
            .accessibilityInputLabels([Strings.done, Strings.exitPresentation])
            .accessibilityIdentifier("presentation-done")
        }
        .font(.body)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .padding(Self.inset)
        .overlay(alignment: .bottom) {
            if let c = model.countdown, c.life > 0 { Drain(life: c.life, paused: c.held) { c.remaining() } }
        }
        .contentShape(.capsule)
        .surface(in: .capsule)
        .padding(.bottom, 1)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("presentation-hud")
    }
}

/// An icon with a whole 44-point square to tap, and its name for VoiceOver.
private struct HUDButton: View {
    let label: String
    let symbol: String
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol)
                .frame(width: PresentationHUD.item, height: PresentationHUD.item)
                .contentShape(.capsule)
        }
        .foregroundStyle(.primary)
        .accessibilityLabel(label)
    }
}

/// The notice over a document's first presentation: how to leave, a neutral pill that goes with
/// its line.
struct PresentationNotice: View {
    let model: PresentationModel

    var body: some View {
        if let c = model.notice {
            Text(Strings.fullscreenNotice)
                .font(.subheadline)
                .multilineTextAlignment(.center)
                .padding(.horizontal, 16)
                .padding(.vertical, 8)
                .frame(minHeight: 36)
                .overlay(alignment: .bottom) { Drain(life: c.life, paused: c.held) { c.remaining() } }
                .surface(in: .capsule)
                .accessibilityAddTraits(.isStaticText)
                .onAppear { UIAccessibility.post(notification: .announcement, argument: Strings.fullscreenNotice) }
        }
    }
}

/// A document that asks to open as a presentation (`/PageMode /FullScreen`): a neutral notice under
/// the top bar offering Present, put away with Close for this time.
struct PresentNotice: View {
    let session: ReaderSession

    var body: some View {
        HStack(spacing: 0) {
            Image(systemName: "play.rectangle")
                .frame(width: PresentationHUD.item, height: PresentationHUD.item)
                .accessibilityHidden(true)
            Button { session.present() } label: {
                Text(Strings.present)
                    .fontWeight(.semibold)
                    .onPrimaryInk()
                    .padding(.horizontal, 16)
                    .frame(minHeight: PresentationHUD.item)
                    .contentShape(.capsule)
            }
            .buttonStyle(.plain)
            .primaryBackground(in: .capsule)
            .fixedSize()
            .accessibilityIdentifier("present-notice")
            Button { session.presentOffered = false } label: {
                Image(systemName: "xmark")
                    .frame(width: PresentationHUD.item, height: PresentationHUD.item)
                    .contentShape(.capsule)
            }
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.close)
            .accessibilityIdentifier("present-notice-close")
        }
        .font(.subheadline)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .padding(PresentationHUD.inset)
        .contentShape(.capsule)
        .surface(in: .capsule)
        .accessibilityElement(children: .contain)
    }
}