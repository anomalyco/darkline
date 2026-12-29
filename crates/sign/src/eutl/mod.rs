#![forbid(unsafe_code)]

pub mod c14n;
pub mod parse;
pub mod qc {
    pub use crate::qc::*;
}
pub mod qualify;
pub mod store;
pub mod xmldsig;

pub use parse::{Lotl, ParsedTsl, ServiceKind, ServiceStatus, TslPointer};
pub use qc::{CertProfile, PdsLocation, QcStatements, QcType};
pub use qualify::{
    Qualification, QualifyInput, evaluate, is_record_granted_at, unchecked_from_cert,
};
pub use store::{
    CACHE_FILE, DEFAULT_LOTL_URL, EutlMeta, EutlStore, TrustRecord, cached_open, clear_cache,
};
pub use xmldsig::OJEU_2026_LOTL_SHA256;

#[cfg(not(target_arch = "wasm32"))]
pub use store::{RefreshOptions, RefreshReport, refresh};
