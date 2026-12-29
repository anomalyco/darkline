//! ETSI TS 119 172-4 / TS 119 615 signature qualification from the EUTL service history.

use super::parse::{
    ASI_UNSUPPORTED_DOWNGRADE, EIDAS_CUTOFF_UNIX, Q_FOR_ESEAL, Q_FOR_ESIG, Q_FOR_WSA, Q_NO_QSCD,
    Q_NOT_QUALIFIED, Q_QC_STATEMENT, Q_QSCD_MANAGED_ON_BEHALF, Q_WITH_QSCD, ServiceKind,
    StatusSlice,
};
use super::qc::{CertProfile, QcType};
use super::store::{EutlStore, TrustRecord};

#[derive(
    Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema,
)]
pub struct Qualification {
    pub level: String,
    pub reason: String,
    pub eutl_checked: bool,
    pub qc_compliance: bool,
    pub qscd: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qc_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tsp_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub territory: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service_status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retention_years: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pds_url: Option<String>,
    #[serde(default)]
    pub qualified_timestamp: bool,
}

pub struct QualifyInput<'a> {
    pub profile: &'a CertProfile,
    pub store: &'a EutlStore,
    pub matched_record: Option<&'a TrustRecord>,
    pub best_sig_time_unix: i64,
    pub integrity_valid: bool,
    pub cert_valid: bool,
    pub cert_usage_valid: bool,
    pub revoked: bool,
    pub cades: bool,
    pub trusted: bool,
    pub qualified_timestamp: bool,
}

fn normalize_policy(value: &str) -> String {
    let trimmed = value.trim();
    let without_prefix = trimmed
        .strip_prefix("urn:oid:")
        .or_else(|| trimmed.strip_prefix("URN:OID:"))
        .unwrap_or(trimmed);
    without_prefix
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect()
}

fn has_policy(profile: &CertProfile, oid: &str) -> bool {
    profile
        .policies
        .iter()
        .any(|policy| normalize_policy(policy) == oid)
}

fn slice_at(record: &TrustRecord, unix_time: i64) -> Option<&StatusSlice> {
    record
        .slices
        .iter()
        .find(|slice| slice.start_unix <= unix_time)
}

pub fn is_record_granted_at(record: &TrustRecord, unix_time: i64) -> bool {
    slice_at(record, unix_time).is_some_and(|slice| slice.status.is_qualified_at(unix_time))
}

fn qualifiers_at(slice: &StatusSlice, profile: &CertProfile) -> u16 {
    slice
        .rules
        .iter()
        .filter(|rule| rule.criteria.matches(profile))
        .fold(0u16, |acc, rule| acc | rule.qualifiers)
}

fn qc_reason_at(profile: &CertProfile, mask: u16, unix_time: i64) -> Result<(), &'static str> {
    if mask & Q_NOT_QUALIFIED != 0 {
        return Err("not_qualified_qualifier");
    }
    if !profile.qc.cc_legislation.is_empty() {
        return Err("non_eu_legislation");
    }
    let pre_eidas = unix_time < EIDAS_CUTOFF_UNIX;
    let compliant = mask & Q_QC_STATEMENT != 0
        || profile.qc.compliance
        || (pre_eidas
            && (has_policy(profile, "0.4.0.1456.1.1") || has_policy(profile, "0.4.0.1456.1.2")));
    if compliant {
        Ok(())
    } else {
        Err("no_qc_statements")
    }
}

fn resolve_type(mask: u16, asi_flags: u8, profile: &CertProfile) -> Result<QcType, ()> {
    let usage = mask & (Q_FOR_ESIG | Q_FOR_ESEAL | Q_FOR_WSA);
    if usage != 0 {
        if usage.count_ones() != 1 {
            return Err(());
        }
        if usage & Q_FOR_ESIG != 0 {
            return Ok(QcType::ESign);
        }
        if usage & Q_FOR_ESEAL != 0 {
            return Ok(QcType::ESeal);
        }
        return Ok(QcType::Web);
    }
    if let Some(first) = profile.qc.qc_types.first().copied() {
        if profile
            .qc
            .qc_types
            .iter()
            .any(|kind| *kind == QcType::Unknown || *kind != first)
        {
            return Err(());
        }
        return Ok(first);
    }
    let asi =
        asi_flags & (super::parse::ASI_ESIG | super::parse::ASI_ESEAL | super::parse::ASI_WEB);
    if asi.count_ones() == 1 {
        if asi == super::parse::ASI_ESIG {
            return Ok(QcType::ESign);
        }
        if asi == super::parse::ASI_ESEAL {
            return Ok(QcType::ESeal);
        }
        return Ok(QcType::Web);
    }
    Ok(QcType::ESign)
}

fn qscd_from_cert_or_policy(profile: &CertProfile, unix_time: i64) -> bool {
    if unix_time < EIDAS_CUTOFF_UNIX && has_policy(profile, "0.4.0.1456.1.1") {
        return true;
    }
    profile.qc.sscd
}

fn ades_or_unknown(input: &QualifyInput<'_>) -> String {
    if input.trusted && input.cades {
        "ades".into()
    } else {
        "unknown".into()
    }
}

pub fn unchecked_from_cert(profile: &CertProfile) -> Option<Qualification> {
    if !profile.qc.present {
        return None;
    }
    Some(Qualification {
        level: "not_checked".into(),
        reason: "eutl_disabled".into(),
        eutl_checked: false,
        qc_compliance: profile.qc.compliance,
        qscd: profile.qc.sscd,
        qc_type: profile
            .qc
            .qc_types
            .first()
            .map(|kind| kind.as_str().to_string()),
        tsp_name: None,
        territory: profile.issuer_country.clone(),
        service_status: None,
        retention_years: profile.qc.retention_years,
        pds_url: profile.qc.pds.first().map(|location| location.url.clone()),
        qualified_timestamp: false,
    })
}

pub fn evaluate(input: &QualifyInput<'_>) -> Qualification {
    let mut qualification = Qualification {
        level: "unknown".into(),
        reason: "indeterminate".into(),
        eutl_checked: true,
        qc_compliance: input.profile.qc.compliance,
        qscd: input.profile.qc.sscd,
        qc_type: input
            .profile
            .qc
            .qc_types
            .first()
            .map(|kind| kind.as_str().to_string()),
        tsp_name: None,
        territory: input.profile.issuer_country.clone(),
        service_status: None,
        retention_years: input.profile.qc.retention_years,
        pds_url: input
            .profile
            .qc
            .pds
            .first()
            .map(|location| location.url.clone()),
        qualified_timestamp: input.qualified_timestamp,
    };
    if let Some(record) = input.matched_record {
        qualification.tsp_name = Some(input.store.tsp_name(record).to_string());
        qualification.territory = Some(String::from_utf8_lossy(&record.territory).into_owned());
        qualification.service_status = slice_at(record, input.best_sig_time_unix)
            .or(record.slices.first())
            .map(|slice| slice.status.as_str().to_string());
    }
    if !input.integrity_valid || !input.cert_valid || !input.cert_usage_valid {
        qualification.level = "unknown".into();
        qualification.reason = "signature_invalid".into();
        return qualification;
    }
    if input.revoked {
        qualification.level = "unknown".into();
        qualification.reason = "revoked".into();
        return qualification;
    }
    let Some(record) = input.matched_record else {
        if let Some(cc) = input.profile.issuer_country.as_deref()
            && input.store.is_territory_missing(cc)
        {
            qualification.level = "unknown".into();
            qualification.reason = "list_unavailable".into();
            qualification.territory = Some(cc.to_string());
        } else if input.trusted && input.cades {
            qualification.level = "ades".into();
            qualification.reason = "not_in_list".into();
        } else {
            qualification.level = "unknown".into();
            qualification.reason = "not_in_list".into();
        }
        return qualification;
    };
    let toi = input.profile.not_before_unix;
    let tos = input.best_sig_time_unix;
    let slice_toi = slice_at(record, toi);
    let slice_tos = slice_at(record, tos);
    let granted_toi = slice_toi.is_some_and(|slice| slice.status.is_qualified_at(toi));
    let granted_tos = slice_tos.is_some_and(|slice| slice.status.is_qualified_at(tos));
    if !granted_toi {
        qualification.level = ades_or_unknown(input);
        qualification.reason = "withdrawn_at_issuance".into();
        return qualification;
    }
    if !granted_tos {
        qualification.level = ades_or_unknown(input);
        qualification.reason = "withdrawn_at_signing".into();
        return qualification;
    }
    let uncovered_toi = slice_toi.map(|slice| slice.asi_flags).unwrap_or(0);
    let uncovered_tos = slice_tos.map(|slice| slice.asi_flags).unwrap_or(0);
    if uncovered_toi & ASI_UNSUPPORTED_DOWNGRADE != 0
        || uncovered_tos & ASI_UNSUPPORTED_DOWNGRADE != 0
    {
        qualification.level = "unknown".into();
        qualification.reason = "indeterminate".into();
        return qualification;
    }
    if !input.trusted || !input.cades || record.kind != ServiceKind::CaQc {
        qualification.level = "unknown".into();
        qualification.reason = "indeterminate".into();
        return qualification;
    }
    let mask_toi = slice_toi
        .map(|slice| qualifiers_at(slice, input.profile))
        .unwrap_or(0);
    let mask_tos = slice_tos
        .map(|slice| qualifiers_at(slice, input.profile))
        .unwrap_or(0);
    if let Err(reason) = qc_reason_at(input.profile, mask_toi, toi) {
        qualification.level = ades_or_unknown(input);
        qualification.reason = reason.into();
        return qualification;
    }
    if let Err(reason) = qc_reason_at(input.profile, mask_tos, tos) {
        qualification.level = ades_or_unknown(input);
        qualification.reason = reason.into();
        return qualification;
    }
    let asi_toi = slice_toi.map(|slice| slice.asi_flags).unwrap_or(0);
    let asi_tos = slice_tos.map(|slice| slice.asi_flags).unwrap_or(0);
    let type_toi = match resolve_type(mask_toi, asi_toi, input.profile) {
        Ok(kind) => kind,
        Err(()) => {
            qualification.level = "unknown".into();
            qualification.reason = "type_mismatch".into();
            return qualification;
        }
    };
    let type_tos = match resolve_type(mask_tos, asi_tos, input.profile) {
        Ok(kind) => kind,
        Err(()) => {
            qualification.level = "unknown".into();
            qualification.reason = "type_mismatch".into();
            return qualification;
        }
    };
    if type_toi != type_tos {
        qualification.level = "unknown".into();
        qualification.reason = "type_mismatch".into();
        return qualification;
    }
    qualification.qc_type = Some(type_toi.as_str().to_string());
    if type_toi == QcType::Web {
        qualification.level = "unknown".into();
        qualification.reason = "web_cert".into();
        return qualification;
    }
    let has_with = mask_tos & (Q_WITH_QSCD | Q_QSCD_MANAGED_ON_BEHALF) != 0;
    let has_no = mask_tos & Q_NO_QSCD != 0;
    let qscd = if has_with && has_no {
        qualification.level = "unknown".into();
        qualification.reason = "indeterminate".into();
        return qualification;
    } else if has_no {
        false
    } else if has_with {
        true
    } else {
        qscd_from_cert_or_policy(input.profile, tos)
    };
    qualification.qscd = qscd;
    if !input.cades {
        qualification.level = "unknown".into();
        qualification.reason = "indeterminate".into();
        return qualification;
    }
    match (type_toi, qscd) {
        (QcType::ESign, true) => {
            qualification.level = "qes".into();
            qualification.reason = "granted_qscd".into();
        }
        (QcType::ESeal, true) => {
            qualification.level = "qeseal".into();
            qualification.reason = "granted_qscd".into();
        }
        (QcType::ESign, false) => {
            qualification.level = "ades_qc".into();
            qualification.reason = "granted_no_qscd".into();
        }
        (QcType::ESeal, false) => {
            qualification.level = "adeseal_qc".into();
            qualification.reason = "granted_no_qscd".into();
        }
        (QcType::Web, _) => {
            qualification.level = "unknown".into();
            qualification.reason = "web_cert".into();
        }
        (QcType::Unknown, _) => {
            qualification.level = "unknown".into();
            qualification.reason = "type_mismatch".into();
        }
    }
    qualification
}
