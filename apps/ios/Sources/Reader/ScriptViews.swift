import SwiftUI

// What a document's scripts show (DocumentScripts): the neutral notice under the top bar while they
// don't run, the pill where the status pills sit (paused, or a request refused), a script's alert or
// question, and the confirmations for a link or a reset it asked for.

/// A document with scripts whose scripts don't run (off in Settings, stopped, or ended): neutral,
/// under the top bar as the repaired notice is, with Turn on (for this document) and Close.
struct ScriptsNotice: View {
    /// The notice while there's one to show (a view of its own: the reader's body stays quick to type-check).
    struct Slot: View {
        let scripts: DocumentScripts

        var body: some View {
            if let words = scripts.notice { ScriptsNotice(scripts: scripts, words: words) }
        }
    }

    let scripts: DocumentScripts
    let words: String

    var body: some View {
        VStack(alignment: .leading, spacing: 10) {
            Text(words)
                .font(.subheadline)
                .fixedSize(horizontal: false, vertical: true)
            // Side by side, or one above the other where they don't fit (a large text size).
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer()
                    buttons(stacked: false)
                }
                VStack(spacing: 8) { buttons(stacked: true) }
            }
        }
        .padding(16)
        .frame(maxWidth: 520)
        .surface(in: .rect(cornerRadius: 24))
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("scripts-notice")
    }

    @ViewBuilder private func buttons(stacked: Bool) -> some View {
        Button { scripts.dismissed = true } label: {
            Text(Strings.close).lineLimit(stacked ? nil : 1).frame(maxWidth: stacked ? .infinity : nil, minHeight: 30)
        }
        .buttonStyle(.glass)
        .accessibilityIdentifier("scripts-notice-close")
        Button { scripts.turnOn() } label: {
            Text(Strings.scriptsTurnOn).lineLimit(stacked ? nil : 1).frame(maxWidth: stacked ? .infinity : nil, minHeight: 30).onPrimaryInk()
        }
        .buttonStyle(.glassProminent)
        .primaryTint()
        .accessibilityIdentifier("scripts-turn-on")
    }
}

/// Where the status pills sit, neutral and staying until it's closed: the document's scripts paused
/// for asking too often (with Resume), or a request they made that was refused.
struct ScriptsPill: View {
    /// The pill while there's one to show.
    struct Slot: View {
        let scripts: DocumentScripts

        var body: some View {
            if let words = scripts.pill { ScriptsPill(scripts: scripts, words: words).frame(maxWidth: 640) }
        }
    }

    let scripts: DocumentScripts
    let words: String

    var body: some View {
        HStack(spacing: 4) {
            Text(words)
                .lineLimit(3)
                .fixedSize(horizontal: false, vertical: true)
                .foregroundStyle(scripts.pillFailed ? Color(.danger) : .primary)
                .padding(.leading, 14)
                .padding(.vertical, 6)
                .frame(maxWidth: .infinity, alignment: .leading)
            if scripts.paused {
                Button(Strings.scriptsResume) { scripts.turnOn() }
                    .fontWeight(.semibold)
                    .buttonStyle(.bordered)
                    .buttonBorderShape(.capsule)
                    .tint(.primary)
                    .frame(minHeight: 44)
                    .accessibilityIdentifier("scripts-resume")
            }
            Button { scripts.closePill() } label: {
                Image(systemName: "xmark").frame(width: 44, height: 44).contentShape(.rect)
            }
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.close)
            .accessibilityIdentifier("scripts-pill-close")
        }
        .font(.subheadline)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        .padding(4)
        .surface(in: .rect(cornerRadius: 26))
        .padding(.horizontal, 16)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("scripts-pill")
        // Said when it shows, and again when one refusal replaces another (a second link refused
        // while the first's pill is up): VoiceOver would otherwise read the first one's words only.
        .onAppear { UIAccessibility.post(notification: .announcement, argument: words) }
        .onChange(of: words) { _, next in UIAccessibility.post(notification: .announcement, argument: next) }
    }
}

/// A script's alert or question (app.alert, app.response): a header naming the document, never a
/// title the script chose, with "From this document — not {app}" under it, muted; the script's own
/// title, if it gave one, muted in the body; the message; an answer field for a question (masked when
/// the script asks for a password: the owner's call, with where the answer goes under it);
/// sentence-case verbs as the script's buttons ask; and Stop scripts at its foot. No × beside
/// Cancel. It shows complete on the next frame, over the reader dimmed (DESIGN.md: Motion);
/// answering replays the script's event with the answer.
struct ScriptDialog: View {
    @Bindable var scripts: DocumentScripts
    let prompt: DocumentScripts.Prompt
    @FocusState private var focused: Bool

    var body: some View {
        ZStack {
            Color.black.opacity(0.32).ignoresSafeArea().accessibilityHidden(true)
            // Sizes to the dialog's natural content height when it fits; scrolls the whole card
            // only when it exceeds the available safe-area height (keyboard up, landscape, or
            // large Dynamic Type), so a short question is never squeezed into a slit.
            ViewThatFits(in: .vertical) {
                cardContent
                    .fixedSize(horizontal: false, vertical: true)
                ScrollView(.vertical) {
                    cardContent
                }
                .scrollEdgeFade()
                .scrollBounceBehavior(.basedOnSize)
            }
            .frame(maxWidth: 420)
            .background(Color(.bgBase), in: .rect(cornerRadius: 24))
            .padding(.horizontal, 24)
            .padding(.vertical, 12)
            .accessibilityElement(children: .contain)
            .accessibilityLabel(prompt.header)
            .accessibilityAddTraits(.isModal)
            .accessibilityIdentifier("script-dialog")
        }
        .onAppear { if prompt.response { focused = true } }
    }

    private var cardContent: some View {
        VStack(alignment: .leading, spacing: 12) {
            VStack(alignment: .leading, spacing: 2) {
                Text(prompt.header)
                    .font(.headline)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityAddTraits(.isHeader)
                Text(Strings.scriptFromDocument(About.name))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
            }
            if let sub = prompt.subtitle {
                Text(sub)
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("script-subtitle")
            }
            Text(prompt.message)
                .frame(maxWidth: .infinity, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
                .accessibilityIdentifier("script-message")
            if prompt.response { field }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer(minLength: 0)
                    buttons(stacked: false)
                }
                VStack(spacing: 8) { buttons(stacked: true) }
            }
            Divider()
            // In the text's colour (grey read as turned off) and 44 points high where it's tapped:
            // the frame inside the button, which a frame on it only sized around.
            Button { scripts.stop() } label: {
                Text(Strings.scriptsStop)
                    .font(.subheadline)
                    .frame(minHeight: 44)
                    .contentShape(.rect)
            }
            .buttonStyle(.plain)
            .accessibilityIdentifier("scripts-stop")
        }
        .padding(20)
    }

    @ViewBuilder private var field: some View {
        VStack(alignment: .leading, spacing: 4) {
            Group {
                if prompt.question.password == true {
                    SecureField(Strings.scriptAnswer, text: $scripts.typed)
                } else {
                    TextField(Strings.scriptAnswer, text: $scripts.typed)
                }
            }
            .focused($focused)
            .submitLabel(.done)
            .onSubmit { scripts.answer(.text(scripts.typed)) }
            .frame(minHeight: 44)
            .padding(.horizontal, 12)
            .background(.fill.tertiary, in: .rect(cornerRadius: 12))
            .accessibilityIdentifier("script-answer")
            if prompt.question.password == true {
                Text(Strings.scriptPasswordHint(About.name))
                    .font(.footnote)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("script-password-hint")
            }
        }
    }

    /// The script's buttons (its nType): one that closes; Cancel or Don't continue, then Continue.
    @ViewBuilder private func buttons(stacked: Bool) -> some View {
        if prompt.response {
            secondary(Strings.cancel, id: "script-cancel", stacked) { scripts.answer(.button(1)) }
            primary(Strings.scriptContinue, stacked) { scripts.answer(.text(scripts.typed)) }
        } else {
            switch prompt.question.buttons ?? 0 {
            case 0:
                primary(Strings.close, stacked) { scripts.answer(.button(0)) }
            case 1:
                secondary(Strings.cancel, id: "script-cancel", stacked) { scripts.answer(.button(1)) }
                primary(Strings.scriptContinue, stacked) { scripts.answer(.button(0)) }
            default:
                secondary(Strings.scriptDontContinue, id: "script-no", stacked) { scripts.answer(.button(1)) }
                primary(Strings.scriptContinue, stacked) { scripts.answer(.button(0)) }
            }
        }
    }

    private func primary(_ title: String, _ stacked: Bool, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .lineLimit(stacked ? nil : 1)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: stacked ? .infinity : nil, minHeight: 30)
                .onPrimaryInk()
        }
        .buttonStyle(.glassProminent)
        .primaryTint()
        .accessibilityIdentifier("script-ok")
    }

    private func secondary(_ title: String, id: String, _ stacked: Bool, _ action: @escaping () -> Void) -> some View {
        Button(action: action) {
            Text(title)
                .lineLimit(stacked ? nil : 1)
                .fixedSize(horizontal: false, vertical: true)
                .frame(maxWidth: stacked ? .infinity : nil, minHeight: 30)
        }
        .buttonStyle(.glass)
        .accessibilityIdentifier(id)
    }
}

/// A form submit confirmed before anything leaves the app: the whole destination (never cut) in a
/// box that scrolls, every field it would send or the whole document, Cancel and Send form. No
/// always-allow, and Send form is never the default.
struct ScriptSubmitDialog: View {
    let scripts: DocumentScripts
    let ask: DocumentScripts.Ask
    let confirmation: DocumentScripts.SubmitConfirmation

    var body: some View {
        ZStack {
            Color.black.opacity(0.32).ignoresSafeArea().accessibilityHidden(true)
            ViewThatFits(in: .vertical) {
                cardContent
                    .fixedSize(horizontal: false, vertical: true)
                ScrollView(.vertical) {
                    cardContent
                }
                .scrollEdgeFade()
                .scrollBounceBehavior(.basedOnSize)
            }
            .frame(maxWidth: 480)
            .background(Color(.bgBase), in: .rect(cornerRadius: 24))
            .padding(.horizontal, 24)
            .padding(.vertical, 12)
            .accessibilityElement(children: .contain)
            .accessibilityAddTraits(.isModal)
            .accessibilityIdentifier("script-submit")
        }
    }

    private var cardContent: some View {
        VStack(alignment: .leading, spacing: 14) {
            Text(Strings.submitTitle(confirmation.host))
                .font(.headline)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityAddTraits(.isHeader)
            Text(Strings.submitAbout(confirmation.displayURL))
                .frame(maxWidth: .infinity, alignment: .leading)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
                .accessibilityIdentifier("submit-about")
            if confirmation.wholeDocument {
                Text(Strings.submitWholeHeading)
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("submit-whole-heading")
                Text(Strings.submitWholePdf)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("submit-whole-pdf")
            } else {
                Text(Strings.submitFieldsHeading(formatLabel))
                    .font(.subheadline)
                    .foregroundStyle(.secondary)
                    .fixedSize(horizontal: false, vertical: true)
                    .accessibilityIdentifier("submit-fields-heading")
                if confirmation.fields.isEmpty {
                    Text(Strings.submitFieldsEmpty)
                        .foregroundStyle(.secondary)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("submit-fields-empty")
                } else {
                    VStack(alignment: .leading, spacing: 2) {
                        ForEach(Array(confirmation.fields.enumerated()), id: \.offset) { i, f in
                            Text("\(f.name): \(f.value)")
                                .frame(maxWidth: .infinity, alignment: .leading)
                                .fixedSize(horizontal: false, vertical: true)
                                .accessibilityIdentifier("submit-field-\(i)")
                        }
                    }
                }
            }
            ViewThatFits(in: .horizontal) {
                HStack(spacing: 8) {
                    Spacer(minLength: 0)
                    buttons(stacked: false)
                }
                VStack(spacing: 8) { buttons(stacked: true) }
            }
        }
        .padding(20)
    }

    private var formatLabel: String {
        switch confirmation.format {
        case "pdf": return Strings.submitWholePdf
        case "fdf": return Strings.submitFormatFdf
        case "xfdf": return Strings.submitFormatXfdf
        default: return Strings.submitFormatHtml
        }
    }

    @ViewBuilder private func buttons(stacked: Bool) -> some View {
        Button { scripts.cancelAsk(ask) } label: {
            Text(Strings.cancel).frame(maxWidth: stacked ? .infinity : nil, minHeight: 30)
        }
        .buttonStyle(.glass)
        .accessibilityIdentifier("script-ask-cancel")
        Button { scripts.send(ask) } label: {
            Text(Strings.submitSend).frame(maxWidth: stacked ? .infinity : nil, minHeight: 30).onPrimaryInk()
        }
        .buttonStyle(.glassProminent)
        .primaryTint()
        .accessibilityIdentifier("submit-send")
    }
}

/// Over the reader: a script's dialog, and a link or a reset it asked for, confirmed first (the real
/// question with the thing's name, Cancel, and the verb; no × beside Cancel).
struct ScriptsLayer: ViewModifier {
    let scripts: DocumentScripts

    func body(content: Content) -> some View {
        // The alert's own dismissal changes nothing: its buttons answer, and a request answered or
        // cancelled is the one that moves the queue on (never one the system took away late).
        let shown = Binding(get: { askingLinkOrReset }, set: { _ in })
        return content
            .overlay { if let p = scripts.prompt { ScriptDialog(scripts: scripts, prompt: p).id(p.id) } }
            .overlay {
                if let ask = scripts.ask, case let .submit(c) = ask.kind {
                    ScriptSubmitDialog(scripts: scripts, ask: ask, confirmation: c).id(ask.id)
                }
            }
            .alert(scriptAskTitle(scripts.ask), isPresented: shown, presenting: scripts.ask) { a in
                switch a.kind {
                case .link: Button(Strings.scriptOpenLink) { scripts.confirm(a) }
                case .reset: Button(Strings.scriptReset, role: .destructive) { scripts.confirm(a) }
                case .submit: EmptyView()
                }
                Button(Strings.cancel, role: .cancel) { scripts.cancelAsk(a) }
            } message: { a in
                switch a.kind {
                case let .link(uri, host, leakedFields):
                    // The whole address: its query or fragment is where a script puts what it took
                    // from the form, and a cut one would hide it.
                    if leakedFields.isEmpty {
                        Text(Strings.scriptLinkAbout(uri))
                    } else {
                        Text(Strings.scriptLinkAbout(uri) + "\n\n" + Strings.scriptLinkLeakWarning(leakedFields.joined(separator: ", "), host))
                    }
                case .reset: Text(Strings.scriptResetAbout)
                case let .submit(c): Text(Strings.submitAbout(c.displayURL))
                }
            }
    }

    private var askingLinkOrReset: Bool {
        guard let ask = scripts.ask else { return false }
        switch ask.kind {
        case .link, .reset: return true
        case .submit: return false
        }
    }

    private func scriptAskTitle(_ a: DocumentScripts.Ask?) -> String {
        switch a?.kind {
        case let .link(_, host, _): Strings.scriptLinkTitle(host)
        case .reset: Strings.scriptResetTitle
        case let .submit(c): Strings.submitTitle(c.host)
        case nil: ""
        }
    }
}