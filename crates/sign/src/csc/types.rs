use serde::{Deserialize, Deserializer, de};
use serde_json::Value;
use std::fmt;
use zeroize::Zeroizing;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProviderPreset {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub needs_ca_hint: bool,
}

/// Verified built-in provider entries only. A preset is a starting point for
/// user configuration, never a substitute for inspecting the service info.
pub const PRESETS: &[ProviderPreset] = &[
    ProviderPreset {
        id: "local-bridge",
        name: "Local bridge (127.0.0.1)",
        url: "https://127.0.0.1:8080",
        needs_ca_hint: true,
    },
    ProviderPreset {
        id: "bankid-no",
        name: "BankID (NO)",
        url: "https://csc.esign.bankid.no/csc/v2",
        needs_ca_hint: false,
    },
];

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CscErrorKind {
    InvalidUrl,
    InsecureTransport,
    RedirectRefused,
    Timeout,
    ResponseTooLarge,
    Network,
    MalformedResponse,
    UnsupportedVersion,
    Unauthorized,
    InvalidClient,
    InvalidGrant,
    AccessDenied,
    InvalidPin,
    PinLocked,
    InvalidOtp,
    OtpExpired,
    InvalidSad,
    CredentialExpired,
    CredentialRevoked,
    CredentialDisabled,
    RateLimited,
    ServerError,
    StateMismatch,
    Cancelled,
    SignatureInvalid,
    UnsupportedAlgorithm,
    Protocol,
}

impl fmt::Display for CscErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidUrl => "invalid URL",
            Self::InsecureTransport => "insecure transport",
            Self::RedirectRefused => "redirect refused",
            Self::Timeout => "request timed out",
            Self::ResponseTooLarge => "response too large",
            Self::Network => "network error",
            Self::MalformedResponse => "malformed response",
            Self::UnsupportedVersion => "unsupported CSC version",
            Self::Unauthorized => "unauthorized",
            Self::InvalidClient => "invalid client",
            Self::InvalidGrant => "invalid grant",
            Self::AccessDenied => "access denied",
            Self::InvalidPin => "invalid PIN",
            Self::PinLocked => "PIN locked",
            Self::InvalidOtp => "invalid one-time code",
            Self::OtpExpired => "one-time code expired",
            Self::InvalidSad => "invalid or expired authorization",
            Self::CredentialExpired => "credential expired",
            Self::CredentialRevoked => "credential revoked",
            Self::CredentialDisabled => "credential disabled",
            Self::RateLimited => "rate limited",
            Self::ServerError => "server error",
            Self::StateMismatch => "state mismatch",
            Self::Cancelled => "cancelled",
            Self::SignatureInvalid => "signature invalid",
            Self::UnsupportedAlgorithm => "unsupported algorithm",
            Self::Protocol => "protocol error",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CscError {
    pub kind: CscErrorKind,
    pub message: String,
    pub code: Option<String>,
    pub http_status: Option<u16>,
}

impl CscError {
    pub fn new(kind: CscErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: sanitize_message(&message.into()),
            code: None,
            http_status: None,
        }
    }

    pub fn with_code(mut self, code: impl AsRef<str>) -> Self {
        let code = sanitize_code(code.as_ref());
        self.code = if code.is_empty() { None } else { Some(code) };
        self
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }
}

impl fmt::Display for CscError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.message.is_empty() {
            write!(f, "{}", self.kind)
        } else {
            f.write_str(&self.message)
        }
    }
}

impl std::error::Error for CscError {}

fn sanitize_code(raw: &str) -> String {
    raw.chars()
        .filter(|character| character.is_ascii_graphic())
        .take(64)
        .collect()
}

fn sanitize_message(raw: &str) -> String {
    raw.chars()
        .filter(|character| !character.is_control())
        .take(256)
        .collect()
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn classify_error(code: &str, description: &str, status: Option<u16>) -> CscErrorKind {
    let description = description.to_ascii_lowercase();
    if contains_any(
        &description,
        &[
            "pin locked",
            "pin is locked",
            "pin blocked",
            "pin is blocked",
        ],
    ) {
        return CscErrorKind::PinLocked;
    }
    if contains_any(&description, &["invalid pin", "wrong pin", "incorrect pin"]) {
        return CscErrorKind::InvalidPin;
    }
    if contains_any(
        &description,
        &[
            "otp expired",
            "expired otp",
            "one-time code expired",
            "otp has expired",
        ],
    ) {
        return CscErrorKind::OtpExpired;
    }
    if contains_any(
        &description,
        &[
            "invalid otp",
            "wrong otp",
            "incorrect otp",
            "invalid one-time",
        ],
    ) {
        return CscErrorKind::InvalidOtp;
    }
    if contains_any(&description, &["sad expired", "invalid sad", "expired sad"]) {
        return CscErrorKind::InvalidSad;
    }
    if description.contains("revoked") {
        return CscErrorKind::CredentialRevoked;
    }
    if (description.contains("credential")
        || description.contains("certificate")
        || description.contains("cert "))
        && description.contains("expired")
    {
        return CscErrorKind::CredentialExpired;
    }
    if (description.contains("credential") || description.contains("certificate"))
        && description.contains("disabled")
    {
        return CscErrorKind::CredentialDisabled;
    }

    let code = code.trim().to_ascii_lowercase();
    let mapped = match code.as_str() {
        "invalid_pin" | "wrong_pin" => Some(CscErrorKind::InvalidPin),
        "pin_locked" | "pin_blocked" => Some(CscErrorKind::PinLocked),
        "otp_expired" => Some(CscErrorKind::OtpExpired),
        "invalid_otp" | "wrong_otp" => Some(CscErrorKind::InvalidOtp),
        "invalid_sad" | "sad_expired" | "expired_sad" => Some(CscErrorKind::InvalidSad),
        "credential_expired" => Some(CscErrorKind::CredentialExpired),
        "credential_revoked" => Some(CscErrorKind::CredentialRevoked),
        "credential_disabled" | "disabled_credential" => Some(CscErrorKind::CredentialDisabled),
        "invalid_client" | "unauthorized_client" => Some(CscErrorKind::InvalidClient),
        "invalid_grant" => Some(CscErrorKind::InvalidGrant),
        "access_denied" | "insufficient_scope" | "invalid_scope" => {
            Some(CscErrorKind::AccessDenied)
        }
        "unauthorized" | "invalid_token" | "expired_token" | "authentication_error" => {
            Some(CscErrorKind::Unauthorized)
        }
        "invalid_authentication_data" => Some(CscErrorKind::AccessDenied),
        "invalid_request"
        | "invalid_hash"
        | "unsupported_response_type"
        | "unsupported_token_type"
        | "accepted_request" => Some(CscErrorKind::Protocol),
        "temporarily_unavailable" | "server_error" | "internal_server_error" => {
            Some(CscErrorKind::ServerError)
        }
        "rate_limit_exceeded" | "too_many_requests" => Some(CscErrorKind::RateLimited),
        "unsupported_algorithm" | "unsupported_algorithm_id" => {
            Some(CscErrorKind::UnsupportedAlgorithm)
        }
        _ => None,
    };
    if let Some(kind) = mapped {
        return kind;
    }
    match status {
        Some(429) => CscErrorKind::RateLimited,
        Some(408) => CscErrorKind::Timeout,
        Some(401) => CscErrorKind::Unauthorized,
        Some(403) => CscErrorKind::AccessDenied,
        Some(500..=599) => CscErrorKind::ServerError,
        _ => CscErrorKind::Protocol,
    }
}

/// Parse a CSC or OAuth error response body into a sanitized typed error.
pub fn parse_error_response(status: u16, body: &[u8]) -> CscError {
    let mut code = String::new();
    let mut description = String::new();
    if let Ok(value) = serde_json::from_slice::<Value>(body)
        && let Some(object) = value.as_object()
    {
        let get = |key: &str| object.get(key).and_then(Value::as_str);
        code = get("error")
            .or_else(|| get("errorCode"))
            .or_else(|| get("error_code"))
            .unwrap_or_default()
            .to_string();
        description = get("error_description")
            .or_else(|| get("errorDescription"))
            .or_else(|| get("error_message"))
            .or_else(|| get("message"))
            .unwrap_or_default()
            .to_string();
    }
    let kind = classify_error(&code, &description, Some(status));
    let clean_code = sanitize_code(&code);
    let mut message = sanitize_message(&description);
    if message.is_empty() {
        message = kind.to_string();
    }
    CscError {
        kind,
        message,
        code: if clean_code.is_empty() {
            None
        } else {
            Some(clean_code)
        },
        http_status: Some(status),
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn error_from_oauth(code: &str, description: Option<&str>) -> CscError {
    let description = description.unwrap_or_default();
    let kind = classify_error(code, description, None);
    let clean_code = sanitize_code(code);
    let mut message = sanitize_message(description);
    if message.is_empty() {
        message = kind.to_string();
    }
    CscError {
        kind,
        message,
        code: if clean_code.is_empty() {
            None
        } else {
            Some(clean_code)
        },
        http_status: None,
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SignAlgorithms {
    pub algos: Vec<String>,
    #[serde(rename = "algoParams")]
    pub algo_params: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ServiceInfo {
    pub specs: String,
    pub name: String,
    pub logo: String,
    pub region: String,
    pub lang: String,
    pub description: String,
    #[serde(rename = "authType")]
    pub auth_type: Vec<String>,
    pub oauth2: Option<String>,
    #[serde(rename = "oauth2Issuer")]
    pub oauth2_issuer: Option<String>,
    #[serde(rename = "asynchronousOperationMode")]
    pub asynchronous_operation_mode: bool,
    pub methods: Vec<String>,
    #[serde(rename = "validationInfo")]
    pub validation_info: bool,
    #[serde(rename = "signAlgorithms")]
    pub sign_algorithms: SignAlgorithms,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Scal {
    #[default]
    One,
    Two,
}

impl<'de> Deserialize<'de> for Scal {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct ScalVisitor;
        impl<'v> de::Visitor<'v> for ScalVisitor {
            type Value = Scal;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("SCAL value 1 or 2")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value.trim() {
                    "1" => Ok(Scal::One),
                    "2" => Ok(Scal::Two),
                    _ => Err(E::invalid_value(de::Unexpected::Str(value), &self)),
                }
            }

            fn visit_u64<E>(self, value: u64) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                match value {
                    1 => Ok(Scal::One),
                    2 => Ok(Scal::Two),
                    _ => Err(E::invalid_value(de::Unexpected::Unsigned(value), &self)),
                }
            }
        }
        deserializer.deserialize_any(ScalVisitor)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum AuthMode {
    #[default]
    Explicit,
    OAuth2Code,
}

impl<'de> Deserialize<'de> for AuthMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        let normalized = raw.trim().to_ascii_lowercase();
        match normalized.as_str() {
            "" | "explicit" | "implicit" => Ok(Self::Explicit),
            "oauth2code" | "oauth2_code" => Ok(Self::OAuth2Code),
            other => Err(de::Error::unknown_variant(
                other,
                &["explicit", "oauth2code", "implicit"],
            )),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AuthObject {
    #[serde(rename = "type")]
    pub kind: String,
    pub id: String,
    pub format: Option<String>,
    pub label: Option<String>,
    pub description: Option<String>,
    pub generator: Option<String>,
}

impl AuthObject {
    fn search_text(&self) -> String {
        let mut text = String::new();
        for part in [
            Some(self.kind.as_str()),
            Some(self.id.as_str()),
            self.label.as_deref(),
            self.description.as_deref(),
        ] {
            if let Some(part) = part
                && !part.is_empty()
            {
                text.push(' ');
                text.push_str(part);
            }
        }
        text.to_ascii_lowercase()
    }

    fn is_oob(&self) -> bool {
        self.kind.trim().to_ascii_lowercase().contains("oob")
    }

    fn kind_matches(&self, values: &[&str]) -> bool {
        let kind = self.kind.trim().to_ascii_lowercase();
        values.contains(&kind.as_str())
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct AuthInfo {
    pub mode: AuthMode,
    pub expression: Option<String>,
    pub objects: Vec<AuthObject>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct KeyInfo {
    pub status: String,
    pub algo: Vec<String>,
    pub len: u32,
    pub curve: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct CertInfo {
    pub status: String,
    pub certificates: Vec<String>,
    #[serde(rename = "issuerDN")]
    pub issuer_dn: Option<String>,
    #[serde(rename = "serialNumber")]
    pub serial_number: Option<String>,
    #[serde(rename = "subjectDN")]
    pub subject_dn: Option<String>,
    #[serde(rename = "validFrom")]
    pub valid_from: Option<String>,
    #[serde(rename = "validTo")]
    pub valid_to: Option<String>,
}

fn default_multisign() -> u32 {
    1
}

#[derive(Clone, Debug, Deserialize)]
pub struct CredentialInfo {
    #[serde(default, rename = "credentialID")]
    pub credential_id: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default, rename = "signatureQualifier")]
    pub signature_qualifier: Option<String>,
    #[serde(default)]
    pub key: KeyInfo,
    #[serde(default)]
    pub cert: CertInfo,
    #[serde(default)]
    pub auth: AuthInfo,
    #[serde(default, rename = "SCAL", alias = "scal")]
    pub scal: Scal,
    #[serde(default = "default_multisign")]
    pub multisign: u32,
}

impl Default for CredentialInfo {
    fn default() -> Self {
        Self {
            credential_id: String::new(),
            description: None,
            signature_qualifier: None,
            key: KeyInfo::default(),
            cert: CertInfo::default(),
            auth: AuthInfo::default(),
            scal: Scal::One,
            multisign: 1,
        }
    }
}

impl CredentialInfo {
    pub fn unusable_reason(&self) -> Option<CscErrorKind> {
        let cert_status = self.cert.status.trim().to_ascii_lowercase();
        match cert_status.as_str() {
            "revoked" => return Some(CscErrorKind::CredentialRevoked),
            "expired" => return Some(CscErrorKind::CredentialExpired),
            "" | "valid" => {}
            _ => return Some(CscErrorKind::CredentialDisabled),
        }
        let key_status = self.key.status.trim().to_ascii_lowercase();
        if !matches!(key_status.as_str(), "" | "enabled" | "valid") {
            return Some(CscErrorKind::CredentialDisabled);
        }
        None
    }

    pub fn is_usable(&self) -> bool {
        self.unusable_reason().is_none()
    }

    pub fn pin_object(&self) -> Option<&AuthObject> {
        self.auth
            .objects
            .iter()
            .find(|object| {
                let text = object.search_text();
                (text.contains("pin") || text.contains("password"))
                    && !text.contains("otp")
                    && !object.is_oob()
            })
            .or_else(|| {
                self.auth.objects.iter().find(|object| {
                    object.search_text().contains("pin") && !object.search_text().contains("otp")
                })
            })
            .or_else(|| {
                self.auth
                    .objects
                    .iter()
                    .find(|object| object.kind_matches(&["password", "challengeresponse"]))
            })
    }

    pub fn otp_object(&self) -> Option<&AuthObject> {
        self.auth
            .objects
            .iter()
            .find(|object| {
                let text = object.search_text();
                text.contains("otp")
                    || text.contains("one-time")
                    || text.contains("onetime")
                    || text.contains("one time")
            })
            .or_else(|| self.auth.objects.iter().find(|object| object.is_oob()))
            .or_else(|| {
                self.auth.objects.iter().find(|object| {
                    object.search_text().contains("challenge")
                        && !object.search_text().contains("pin")
                })
            })
    }

    fn expression_has(&self, token: &str) -> bool {
        self.auth.objects.is_empty()
            && self.auth.expression.as_deref().is_some_and(|expression| {
                expression
                    .split(|character: char| !character.is_ascii_alphanumeric())
                    .any(|word| word.eq_ignore_ascii_case(token))
            })
    }

    pub fn needs_pin(&self) -> bool {
        matches!(self.auth.mode, AuthMode::Explicit)
            && (self.pin_object().is_some() || self.expression_has("PIN"))
    }

    pub fn needs_otp(&self) -> bool {
        matches!(self.auth.mode, AuthMode::Explicit)
            && (self.otp_object().is_some() || self.expression_has("OTP"))
    }
}

#[derive(Clone)]
pub struct TokenResponse {
    pub access_token: Zeroizing<String>,
    pub refresh_token: Option<Zeroizing<String>>,
    pub token_type: String,
    pub expires_in: u64,
    pub credential_id: Option<String>,
}

impl fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TokenResponse")
            .field("access_token", &"<redacted>")
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| "<redacted>"),
            )
            .field("token_type", &self.token_type)
            .field("expires_in", &self.expires_in)
            .field("credential_id", &self.credential_id)
            .finish()
    }
}

impl<'de> Deserialize<'de> for TokenResponse {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct RawToken {
            access_token: Option<String>,
            #[serde(default)]
            refresh_token: Option<String>,
            #[serde(default)]
            token_type: Option<String>,
            #[serde(default)]
            expires_in: Option<Value>,
            #[serde(default, rename = "credentialID", alias = "credentialId")]
            credential_id: Option<String>,
        }

        let raw = RawToken::deserialize(deserializer)?;
        let access_token = raw
            .access_token
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| de::Error::missing_field("access_token"))?;
        let refresh_token = raw
            .refresh_token
            .filter(|value| !value.trim().is_empty())
            .map(Zeroizing::new);
        let token_type = raw
            .token_type
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "Bearer".to_string());
        let expires_in = match raw.expires_in {
            Some(Value::Number(number)) => number.as_u64().unwrap_or(3600),
            Some(Value::String(text)) => text.trim().parse::<u64>().unwrap_or(3600),
            _ => 3600,
        };
        let credential_id = raw.credential_id.filter(|value| !value.trim().is_empty());
        Ok(Self {
            access_token: Zeroizing::new(access_token),
            refresh_token,
            token_type,
            expires_in,
            credential_id,
        })
    }
}

#[derive(Clone)]
pub enum AuthorizeOutcome {
    Sad {
        sad: Zeroizing<String>,
        expires_in: u64,
    },
    Pending {
        handle: Zeroizing<String>,
    },
}

impl fmt::Debug for AuthorizeOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Sad { expires_in, .. } => f
                .debug_struct("Sad")
                .field("sad", &"<redacted>")
                .field("expires_in", expires_in)
                .finish(),
            Self::Pending { .. } => f
                .debug_struct("Pending")
                .field("handle", &"<redacted>")
                .finish(),
        }
    }
}
