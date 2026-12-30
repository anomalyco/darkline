import SwiftUI

/// The document's digital signatures as the core verifies them offline: integrity, signer, trust,
/// issuer, and any eIDAS qualification. A qualified-signature badge shows only when the integrity,
/// signer trust and revocation checks all pass.
struct SignatureDetailsSheet: View {
    let session: ReaderSession
    @Environment(\.dismiss) private var dismiss
    @Environment(\.colorScheme) private var colorScheme
    @State private var load: Load = .loading
    @State private var started = false

    private enum Load {
        case loading
        case loaded([SignatureReport])
        case failed
    }

    var body: some View {
        NavigationStack {
            Group {
                switch load {
                case .loading:
                    ProgressView()
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .accessibilityLabel(Strings.signaturesTitle)
                case .failed:
                    InlineError(Strings.signatureReadFailed)
                        .padding(20)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                case let .loaded(reports):
                    if reports.isEmpty {
                        Text(Strings.signatureEmpty)
                            .font(.subheadline)
                            .foregroundStyle(.secondary)
                            .padding(20)
                            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .top)
                    } else {
                        List {
                            ForEach(Array(reports.enumerated()), id: \.offset) { _, report in
                                Section {
                                    reportSection(report)
                                } header: {
                                    if !report.field.isEmpty {
                                        Text(report.field)
                                    }
                                }
                            }
                        }
                        .scrollEdgeEffectStyle(.soft, for: .vertical)
                    }
                }
            }
            .navigationTitle(Strings.signaturesTitle)
            .navigationBarTitleDisplayMode(.inline)
            .toolbar {
                ToolbarItem(placement: .confirmationAction) {
                    Button(Strings.done) { dismiss() }
                        .accessibilityIdentifier("signature-details-done")
                }
            }
        }
        .task {
            guard !started else { return }
            started = true
            loadReports()
        }
    }

    private func loadReports() {
        guard let editing = session.editing else {
            load = .failed
            return
        }
        load = .loading
        editing.run({ try $0.verifySignatures() }) { r in
            switch r {
            case let .success(reports): load = .loaded(reports)
            case .failure: load = .failed
            }
        }
    }

    @ViewBuilder
    private func reportSection(_ report: SignatureReport) -> some View {
        statusHeader(report)
        fact(Strings.signatureSigner, report.signerName ?? dash)
        fact(Strings.signatureTime, dateText(report.signingTime))
        trustRow(report)
        fact(Strings.signatureIssuer, report.certificate?.issuer ?? dash)
        if let q = report.qualification {
            qualificationRows(q, report: report)
        }
    }

    private func statusHeader(_ report: SignatureReport) -> some View {
        let shown = status(report)
        return HStack(spacing: 10) {
            Image(systemName: shown.symbol)
                .foregroundStyle(shown.color)
                .accessibilityHidden(true)
            Text(shown.text)
                .font(.headline)
                .foregroundStyle(shown.textColor)
                .fixedSize(horizontal: false, vertical: true)
            Spacer(minLength: 8)
            if let badge = report.badge {
                QualificationBadge(text: badge)
            }
        }
        .frame(minHeight: 44)
        .accessibilityElement(children: .combine)
    }

    private func trustRow(_ report: SignatureReport) -> some View {
        LabeledContent {
            VStack(alignment: .trailing, spacing: 4) {
                Text(report.revocation == "revoked" ? Strings.sigPanelRevoked : trustText(report.trust))
                    .foregroundStyle(report.revocation == "revoked" ? Color(.danger) : .primary)
                    .multilineTextAlignment(.trailing)
                    .fixedSize(horizontal: false, vertical: true)
                if report.trustReason == "eutl" {
                    Text(Strings.sigPanelEutl)
                        .font(.caption)
                        .foregroundStyle(.secondary)
                        .multilineTextAlignment(.trailing)
                        .fixedSize(horizontal: false, vertical: true)
                }
                if report.revocation == "revoked" {
                    Text(Strings.sigQualReasonRevoked)
                        .font(.caption)
                        .foregroundStyle(Color(.danger))
                        .multilineTextAlignment(.trailing)
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
        } label: {
            Text(Strings.signatureTrust)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    @ViewBuilder
    private func qualificationRows(_ q: SignatureQualification, report: SignatureReport) -> some View {
        HStack(alignment: .firstTextBaseline, spacing: 8) {
            Text(Strings.sigQualLabel)
                .foregroundStyle(.secondary)
            Spacer(minLength: 8)
            VStack(alignment: .trailing, spacing: 4) {
                Text(qualificationLabel(q))
                    .fontWeight(.medium)
                    .multilineTextAlignment(.trailing)
                    .fixedSize(horizontal: false, vertical: true)
                if let badge = report.badge {
                    QualificationBadge(text: badge)
                }
            }
        }
        .frame(minHeight: 44)
        .accessibilityElement(children: .combine)
        Text(qualificationReason(q))
            .font(.footnote)
            .foregroundStyle(.secondary)
            .fixedSize(horizontal: false, vertical: true)
        if let tsp = q.tspName, !tsp.isEmpty {
            fact(Strings.sigQualTsp, tspText(tsp, territory: q.territory))
        }
        if let kind = q.qcType {
            fact(Strings.sigQualType, typeText(kind))
        }
        if q.qcCompliance || q.qscd {
            fact(Strings.sigQualDevice, q.qscd ? Strings.sigQualDeviceQscd : Strings.sigQualDeviceOther, q.qscd ? .primary : .secondary)
        }
        if report.timestamp == "valid", q.qualifiedTimestamp {
            LabeledContent {
                if let when = report.timestampTime {
                    Text(dateText(when))
                        .textSelection(.enabled)
                } else {
                    Image(systemName: "checkmark.circle.fill")
                        .foregroundStyle(signatureSuccessColor(colorScheme))
                        .accessibilityLabel(Strings.sigQualTimestamp)
                }
            } label: {
                Text(Strings.sigQualTimestamp)
                    .foregroundStyle(.secondary)
            }
            .accessibilityElement(children: .combine)
        }
        if let years = q.retentionYears {
            fact(Strings.sigQualRetention, Strings.sigQualRetentionYears(Int(years).formatted(.number.locale(Strings.locale))))
        }
    }

    private func fact(_ label: String, _ value: String, _ color: Color = .primary) -> some View {
        LabeledContent {
            Text(value)
                .foregroundStyle(color)
                .multilineTextAlignment(.trailing)
                .fixedSize(horizontal: false, vertical: true)
                .textSelection(.enabled)
        } label: {
            Text(label)
                .foregroundStyle(.secondary)
        }
        .accessibilityElement(children: .combine)
    }

    private var dash: String { "—" }

    private func status(_ report: SignatureReport) -> (text: String, symbol: String, color: Color, textColor: Color) {
        let ok = signatureSuccessColor(colorScheme)
        switch report.integrity {
        case "valid" where report.revocation == "revoked":
            return (Strings.signatureIntact, "exclamationmark.circle", Color(.danger), .primary)
        case "valid" where report.gated:
            return (Strings.signatureIntact, "checkmark.circle", ok, ok)
        case "valid":
            return (Strings.signatureIntact, "info.circle", Color.secondary, .primary)
        case "invalid" where report.contentChanged == true:
            return (Strings.signatureTampered, "exclamationmark.circle", Color(.danger), Color(.danger))
        default:
            return (Strings.signatureInvalid, "exclamationmark.circle", Color(.danger), Color(.danger))
        }
    }

    private func trustText(_ value: String) -> String {
        switch value {
        case "trusted": Strings.signatureTrusted
        case "untrusted": Strings.signatureUntrusted
        default: Strings.signatureUnchecked
        }
    }

    private func qualificationLabel(_ q: SignatureQualification) -> String {
        switch q.level {
        case "qes": Strings.sigQualQes
        case "qeseal": Strings.sigQualQeseal
        case "ades_qc": Strings.sigQualAdesQc
        case "adeseal_qc": Strings.sigQualAdesealQc
        case "ades": Strings.sigQualAdes
        case "not_checked": Strings.sigQualNotChecked
        default: q.reason == "not_in_list" ? Strings.sigQualNotListed : Strings.sigQualUnknown
        }
    }

    private func qualificationReason(_ q: SignatureQualification) -> String {
        let country = q.territory ?? ""
        switch q.reason {
        case "granted_qscd": return Strings.sigQualReasonGrantedQscd(country)
        case "granted_no_qscd": return Strings.sigQualReasonGrantedNoQscd(country)
        case "withdrawn_at_signing": return Strings.sigQualReasonWithdrawnSigning(country)
        case "withdrawn_at_issuance": return Strings.sigQualReasonWithdrawnIssuance(country)
        case "not_in_list": return Strings.sigQualReasonNotInList
        case "list_unavailable": return Strings.sigQualReasonListUnavailable(country)
        case "not_qualified": return Strings.sigQualReasonNotQualified(country)
        case "non_eu": return Strings.sigQualReasonNonEu
        case "web_cert": return Strings.sigQualReasonWeb
        case "eutl_disabled": return Strings.sigQualReasonUnavailable
        case "no_qc", "no_qc_statements": return Strings.sigQualReasonNoQc
        case "type_mismatch": return Strings.sigQualReasonTypeMismatch
        case "signature_invalid": return Strings.sigQualReasonInvalid
        case "revoked": return Strings.sigQualReasonRevoked
        default: return Strings.sigQualReasonIndeterminate
        }
    }

    private func tspText(_ tsp: String, territory: String?) -> String {
        guard let territory, !territory.isEmpty else { return tsp }
        return "\(tsp) (\(territory))"
    }

    private func typeText(_ kind: String) -> String {
        switch kind {
        case "esign": Strings.sigQualTypeEsign
        case "eseal": Strings.sigQualTypeEseal
        case "web": Strings.sigQualTypeWeb
        default: Strings.sigQualUnknown
        }
    }

    private func dateText(_ iso: String?) -> String {
        guard let iso, !iso.isEmpty else { return dash }
        let plain = ISO8601DateFormatter()
        let fractional = ISO8601DateFormatter()
        fractional.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        guard let d = fractional.date(from: iso) ?? plain.date(from: iso) else { return iso }
        return d.formatted(Date.FormatStyle(date: .abbreviated, time: .shortened, locale: Strings.locale))
    }
}

private extension SignatureReport {
    var signerName: String? { certificate?.commonName ?? signer }

    /// Qualified badges are shown only when the signed content is intact, the signer is trusted and
    /// the certificate was not revoked.
    var gated: Bool { integrity == "valid" && trust == "trusted" && revocation != "revoked" }

    var badge: String? {
        guard gated, let level = qualification?.level else { return nil }
        switch level {
        case "qes": return Strings.sigQualBadgeQes
        case "qeseal": return Strings.sigQualBadgeQeseal
        default: return nil
        }
    }
}

/// Matches the desktop signature panel's high-contrast success ink (#15743A in light mode).
private func signatureSuccessColor(_ scheme: ColorScheme) -> Color {
    scheme == .dark
        ? Color(red: 0x4A / 255.0, green: 0xDE / 255.0, blue: 0x80 / 255.0)
        : Color(red: 0x15 / 255.0, green: 0x74 / 255.0, blue: 0x3A / 255.0)
}

private struct QualificationBadge: View {
    let text: String
    @Environment(\.colorScheme) private var colorScheme

    var body: some View {
        let ink = signatureSuccessColor(colorScheme)
        return HStack(spacing: 4) {
            Image(systemName: "checkmark.circle.fill")
                .accessibilityHidden(true)
            Text(text)
                .environment(\.layoutDirection, .leftToRight)
        }
        .font(.caption.weight(.semibold))
        .foregroundStyle(ink)
        .padding(.horizontal, 8)
        .padding(.vertical, 3)
        .background(ink.opacity(0.12), in: Capsule())
        .overlay(Capsule().strokeBorder(ink.opacity(0.35), lineWidth: 1))
        .fixedSize()
        .accessibilityElement(children: .combine)
    }
}
