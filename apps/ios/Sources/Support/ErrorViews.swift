import SwiftUI
import UniformTypeIdentifiers

// One pattern for errors, as Android's and the desktop's (DESIGN.md: an error says what happened
// and what to do, beside what failed, until it's fixed; a toast is never the only place it shows).
// The danger token and the warning circle on every one, never .red or a red fill: inline under a
// field or object (`InlineError`), in a document's place when it can't be shown (`CantOpenView`), or
// for an action that failed, a pill that stays (`ErrorPill`). A choice only the person can make is
// a dialog; a confirmation is the hint that leaves with its line.

/// An error under the field or object it's about: the warning circle and its words in the danger
/// colour, until it's fixed or the field closes.
struct InlineError: View {
    let text: String

    init(_ text: String) {
        self.text = text
    }

    var body: some View {
        Label(text, systemImage: "exclamationmark.circle")
            .font(.subheadline)
            .foregroundStyle(Color(.danger))
            .fixedSize(horizontal: false, vertical: true)
    }
}

/// An action that failed: "Couldn't <verb> <noun>", what to do, the fix as a button (or, with no
/// fix to offer, the core's words behind Show details: codes never in the words themselves).
struct ActionError: Identifiable {
    struct Fix {
        let title: String
        let run: @MainActor () -> Void
    }

    let id = UUID()
    let title: String
    var about: String?
    var detail: String?
    var fix: Fix?
}

/// An action that failed, above the dock, 16 in from the sides: the warning circle in the danger
/// colour on the pills' surface (never filled red), its words, its fix, and Close. It stays: no
/// countdown line, gone only when closed, when its fix works, or when the document it's about goes.
struct ErrorPill: View {
    let error: ActionError
    let close: () -> Void
    @State private var detailsShown = false

    private var words: String { error.title + (error.about.map { " " + $0 } ?? "") }

    var body: some View {
        HStack(spacing: 4) {
            Image(systemName: "exclamationmark.circle")
                .foregroundStyle(Color(.danger))
                .padding(.leading, 10)
                .accessibilityHidden(true)
            VStack(alignment: .leading, spacing: 1) {
                Text(error.title).fontWeight(.semibold)
                if let about = error.about { Text(about).font(.footnote).foregroundStyle(.secondary) }
            }
            .lineLimit(2)
            .fixedSize(horizontal: false, vertical: true)
            .padding(.leading, 4)
            .padding(.vertical, 6)
            .frame(maxWidth: .infinity, alignment: .leading)
            .accessibilityElement(children: .combine)
            if let fix = error.fix {
                button(fix.title, id: "error-fix") { fix.run() }
            } else if let d = error.detail, !d.isEmpty {
                button(Strings.showDetails, id: "error-details") { detailsShown = true }
            }
            // Drawn 36 as the pill's items are, taken 44 (out to the pill's edge) where it's tapped.
            Button(action: close) {
                Image(systemName: "xmark").frame(width: 36, height: 36).contentShape(Rectangle().inset(by: -4))
            }
            .foregroundStyle(.primary)
            .accessibilityLabel(Strings.close)
            .accessibilityIdentifier("error-close")
        }
        .font(.subheadline)
        .dynamicTypeSize(...DynamicTypeSize.xxLarge)
        // The search bar's height: items 36 high, 4 in.
        .frame(minHeight: 36)
        .padding(4)
        .contentShape(.capsule)
        .surface(in: .capsule)
        .padding(.horizontal, 16)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("error-pill")
        .onAppear { UIAccessibility.post(notification: .announcement, argument: words) }
        .sheet(isPresented: $detailsShown) {
            NavigationStack {
                ScrollView {
                    Text(verbatim: error.detail ?? "")
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                        .padding(16)
                }
                .navigationTitle(error.title)
                .navigationBarTitleDisplayMode(.inline)
                .toolbar { ToolbarItem(placement: .confirmationAction) { Button(Strings.done) { detailsShown = false } } }
            }
            .presentationDetents([.medium])
        }
    }

    private func button(_ title: String, id: String, _ action: @escaping () -> Void) -> some View {
        Button(title, action: action)
            .fontWeight(.semibold)
            .buttonStyle(.bordered)
            .buttonBorderShape(.capsule)
            .tint(.primary)
            .accessibilityIdentifier(id)
    }
}

/// A document that couldn't be opened, in its place (as Android's and the desktop's): what
/// happened, what to do, and one button, the file picker (to choose the file again where that
/// fixes it). It goes when another file opens or it's left (Back).
struct CantOpenView: View {
    let failure: WindowModel.Failure
    let open: (URL) -> Void
    @State private var picking = false

    var body: some View {
        VStack(alignment: .leading, spacing: 8) {
            Label {
                Text(Strings.cantOpen(failure.name))
            } icon: {
                Image(systemName: "exclamationmark.circle").foregroundStyle(Color(.danger))
            }
            .font(.title2.weight(.semibold))
            .accessibilityAddTraits(.isHeader)
            Text(failure.reason)
                .foregroundStyle(.secondary)
                .fixedSize(horizontal: false, vertical: true)
            if let code = failure.disabledFormatCode, let name = failure.disabledFormatName {
                // Turn the built-in format on, save the choice, and try the file again.
                Button {
                    Core.setFormatEnabled(code: code, enabled: true)
                    if let url = failure.sourceURL { open(url) }
                } label: {
                    Text(Strings.openFormatEnable(name))
                        .onPrimaryInk()
                        .frame(minHeight: 34)
                        .padding(.horizontal, 6)
                }
                .buttonStyle(.glassProminent)
                .primaryTint()
                .controlSize(.large)
                .padding(.top, 16)
                .accessibilityIdentifier("cant-open-action")
            } else {
                Button { picking = true } label: {
                    Text(failure.reopens ? Strings.openFromFiles : Strings.openAnother)
                        .onPrimaryInk()
                        .frame(minHeight: 34)
                        .padding(.horizontal, 6)
                }
                .buttonStyle(.glassProminent)
                .primaryTint()
                .controlSize(.large)
                .padding(.top, 16)
                .accessibilityIdentifier("cant-open-action")
            }
        }
        .frame(maxWidth: 480, alignment: .leading)
        .padding(.horizontal, 24)
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Color(.bgBase))
        .navigationBarTitleDisplayMode(.inline)
        .accessibilityElement(children: .contain)
        .accessibilityIdentifier("cant-open")
        .fileImporter(isPresented: $picking, allowedContentTypes: FileName.openDocumentTypes) { result in
            if case let .success(url) = result { open(url) }
        }
    }
}