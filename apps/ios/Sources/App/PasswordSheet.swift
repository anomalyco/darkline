import SwiftUI

/// Asks for a protected document's password. "Open" is always there to press: with nothing typed
/// or a wrong password it says so under the field, which stays for another try. Nothing is kept:
/// the password goes to the core for this opening only.
struct PasswordSheet: View {
    @Bindable var prompt: PasswordPrompt
    let window: WindowModel
    @FocusState private var focused: Bool

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(spacing: 20) {
                    VStack(spacing: 8) {
                        Image(systemName: "lock.doc")
                            .font(.system(size: 40))
                            .foregroundStyle(.secondary)
                            .accessibilityHidden(true)
                        Text(Strings.passwordTitle(prompt.attempt.name))
                            .font(.title3.weight(.semibold))
                            .multilineTextAlignment(.center)
                            // A long name wraps; its whole height shows (large text included).
                            .fixedSize(horizontal: false, vertical: true)
                            .accessibilityAddTraits(.isHeader)
                        Text(prompt.changesOnly ? Strings.passwordChangesBody(prompt.attempt.name) : Strings.passwordBody)
                            .foregroundStyle(.secondary)
                            .multilineTextAlignment(.center)
                    }
                    VStack(alignment: .leading, spacing: 8) {
                        SecureField(Strings.password, text: $prompt.password)
                            .textContentType(.password)
                            .submitLabel(.go)
                            .focused($focused)
                            .onSubmit { window.submit(prompt) }
                            .padding(.horizontal, 16)
                            .frame(minHeight: 50)
                            .background(.fill.tertiary, in: .rect(cornerRadius: 12))
                            .overlay {
                                if prompt.problem != nil {
                                    RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.danger), lineWidth: 1)
                                }
                            }
                        // Its line's room kept before there's anything to say (the longer of the two),
                        // so Open doesn't move when it comes.
                        ZStack(alignment: .topLeading) {
                            problemLabel(Strings.passwordWrong).hidden()
                            problemLabel(Strings.passwordEmpty).hidden()
                            if let problem = prompt.problem { problemLabel(problem) }
                        }
                        .accessibilityHidden(prompt.problem == nil)
                    }
                    Button { window.submit(prompt) } label: {
                        // A try keeps the button's size, with a spinner for its label.
                        ZStack {
                            Text(Strings.open).opacity(prompt.trying ? 0 : 1)
                            if prompt.trying { ProgressView().onPrimaryTint() }
                        }
                        .frame(maxWidth: .infinity, minHeight: 34)
                        .onPrimaryInk()
                    }
                    .buttonStyle(.glassProminent)
                    .primaryTint()
                    .controlSize(.large)
                }
                .padding(.horizontal, 24)
                .padding(.top, 8)
            }
            .scrollEdgeFade()
            .scrollBounceBehavior(.basedOnSize)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) {
                    Button(Strings.cancel) { window.cancel(prompt) }
                }
            }
        }
        .presentationDetents([.medium, .large])
        .presentationSizing(.form)
        .interactiveDismissDisabled(prompt.trying)
        .onAppear { focused = true }
        // A wrong password: the field again for the next try, the keyboard up.
        .onChange(of: prompt.problem) { _, p in if p != nil { focused = true } }
        .onDisappear { if window.prompt === prompt { window.cancel(prompt) } }
    }

    private func problemLabel(_ text: String) -> some View {
        InlineError(text).padding(.horizontal, 4)
    }
}