import SwiftUI

/// A file's name asked for (Save as PDF, Rename): the name, selected so typing replaces it, its
/// extension after it. Why a name won't do shows under the field until it changes; a name that's
/// taken is said there too, or (with `keepBoth`) asks Replace or Keep both.
struct NameSheet: View {
    let title: String
    let action: String
    let ext: String
    @State var name: String
    /// Another file has this name already.
    let taken: (String) -> Bool
    /// What Keep both names it (Save as PDF); nil, a name that's taken is said under the field.
    var keepBoth: ((String) -> String)?
    /// The name chosen (trimmed), and whether it replaces the file of that name; the sheet closes.
    let done: (String, Bool) -> Void
    @State private var problem: String?
    @State private var clash: String?
    @FocusState private var focused: Bool
    @Environment(\.dismiss) private var dismiss
    @Environment(\.dynamicTypeSize) private var typeSize

    var body: some View {
        NavigationStack {
            ScrollView {
                VStack(alignment: .leading, spacing: 8) {
                    HStack(spacing: 2) {
                        TextField(Strings.fileName, text: $name)
                            .focused($focused)
                            .autocorrectionDisabled()
                            .submitLabel(.done)
                            .onSubmit(confirm)
                        if !ext.isEmpty { Text("." + ext).foregroundStyle(.secondary).accessibilityHidden(true) }
                    }
                    .padding(12)
                    .background(.fill.tertiary, in: .rect(cornerRadius: 12))
                    .overlay {
                        if problem != nil { RoundedRectangle(cornerRadius: 12).strokeBorder(Color(.danger), lineWidth: 1) }
                    }
                    if let problem { InlineError(problem) }
                }
                .padding(16)
            }
            .scrollEdgeFade()
            .scrollBounceBehavior(.basedOnSize)
            .navigationTitle(title)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .cancellationAction) { Button(Strings.cancel) { dismiss() } }
                ToolbarItem(placement: .confirmationAction) { Button(action, action: confirm) }
            }
            .alert(Strings.nameTakenTitle(ext.isEmpty ? clash ?? "" : (clash ?? "") + "." + ext), isPresented: Binding(get: { clash != nil }, set: { if !$0 { clash = nil } }), presenting: clash) { n in
                Button(Strings.keepBoth) { finish(keepBoth?(n) ?? n, replace: false) }
                Button(Strings.replace, role: .destructive) { finish(n, replace: true) }
                Button(Strings.cancel, role: .cancel) {}
            } message: { _ in
                Text(Strings.nameTakenAbout)
            }
        }
        .presentationDetents(typeSize.isAccessibilitySize ? [.large] : [.medium, .large])
        .onAppear { focused = true }
        // The name selected as the field begins editing, so typing replaces it (once the field has
        // placed its caret: the next turn of the run loop).
        .onReceive(NotificationCenter.default.publisher(for: UITextField.textDidBeginEditingNotification)) { n in
            guard let field = n.object as? UITextField else { return }
            DispatchQueue.main.async { field.selectAll(nil) }
        }
        .onChange(of: name) { problem = nil }
    }

    private func confirm() {
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        if let p = FileName.problem(n) { return problem = p }
        guard taken(n) else { return finish(n, replace: false) }
        if keepBoth != nil { clash = n } else { problem = Strings.nameTaken(n) }
    }

    private func finish(_ n: String, replace: Bool) {
        done(n, replace)
        dismiss()
    }
}
