#![forbid(unsafe_code)]

//! Pure-Rust CSC API v2.x client: URL normalization, OAuth 2.0 with PKCE,
//! credential discovery, explicit SAD authorization and hash signing.
//!
//! `types` and `url` compile on every target. HTTP transport, metadata
//! discovery and the loopback OAuth redirect listener are compiled out on
//! wasm32 because browsers cannot bind loopback sockets and the CSC API does
//! not define CORS headers for its token endpoints.

pub mod oauth;
pub mod sign;
pub mod types;
pub mod url;

#[cfg(not(target_arch = "wasm32"))]
pub use oauth::LoopbackListener;
pub use oauth::{CredentialScopeParams, Pkce, build_authorize_url, constant_time_eq};
#[cfg(not(target_arch = "wasm32"))]
pub use sign::CscClient;
pub use sign::{
    AuthData, AuthorizeRequest, CscAuthSlot, CscConfig, CscSignAuth, NegotiatedAlgo, OAuth2Authorizer,
    negotiate_algo, normalize_ecdsa_signature, order_cert_chain, preview_identity,
};
pub use types::{
    AuthInfo, AuthMode, AuthObject, AuthorizeOutcome, CertInfo, CredentialInfo, CscError,
    CscErrorKind, KeyInfo, PRESETS, ProviderPreset, Scal, ServiceInfo, SignAlgorithms,
    TokenResponse, parse_error_response,
};
pub use url::{
    OAuth2Endpoints, endpoint, normalize_csc_base, resolve_oauth2_endpoints, validate_https_url,
};
