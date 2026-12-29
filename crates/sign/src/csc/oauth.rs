use super::{CscError, CscErrorKind};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::fmt;
use url::Url;
use zeroize::Zeroizing;

pub struct Pkce {
    pub verifier: Zeroizing<String>,
    pub challenge: String,
    pub state: String,
}

impl Pkce {
    /// Generate a 256-bit verifier and state, and the S256 challenge over the verifier.
    pub fn generate() -> Result<Self, CscError> {
        let mut verifier_bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut verifier_bytes[..]).map_err(|_| {
            CscError::new(
                CscErrorKind::Protocol,
                "could not generate secure random bytes",
            )
        })?;
        let mut state_bytes = [0u8; 32];
        getrandom::fill(&mut state_bytes).map_err(|_| {
            CscError::new(
                CscErrorKind::Protocol,
                "could not generate secure random bytes",
            )
        })?;
        let verifier = Zeroizing::new(URL_SAFE_NO_PAD.encode(&verifier_bytes[..]));
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = URL_SAFE_NO_PAD.encode(state_bytes);
        Ok(Self {
            verifier,
            challenge,
            state,
        })
    }
}

impl fmt::Debug for Pkce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Pkce")
            .field("verifier", &"<redacted>")
            .field("challenge", &self.challenge)
            .field("state", &"<redacted>")
            .finish()
    }
}

/// Compare two byte strings without stopping at the first difference.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if core::hint::black_box(a.len()) != core::hint::black_box(b.len()) {
        return false;
    }
    let mut difference = core::hint::black_box(0u8);
    for (left, right) in a.iter().zip(b.iter()) {
        difference = core::hint::black_box(difference | (left ^ right));
    }
    core::hint::black_box(difference) == 0
}

pub struct CredentialScopeParams<'a> {
    pub credential_id: &'a str,
    pub num_signatures: u32,
    pub hashes: &'a [&'a [u8]],
    pub hash_algorithm_oid: &'a str,
    pub description: Option<&'a str>,
}

/// Build the OAuth 2.0 authorization URL with PKCE S256 and CSC v2 scope parameters.
///
/// Without credential parameters the service scope is requested. With
/// credential parameters hashes are base64url encoded without padding and
/// joined by commas, as required by the authorization endpoint.
pub fn build_authorize_url(
    endpoint: &Url,
    client_id: &str,
    redirect_uri: &str,
    pkce: &Pkce,
    credential: Option<&CredentialScopeParams<'_>>,
    lang: Option<&str>,
) -> Url {
    let mut url = endpoint.clone();
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("response_type", "code");
        query.append_pair("client_id", client_id);
        query.append_pair("redirect_uri", redirect_uri);
        match credential {
            None => {
                query.append_pair("scope", "service");
            }
            Some(credential) => {
                query.append_pair("scope", "credential");
                query.append_pair("credentialID", credential.credential_id);
                let num_signatures = credential.num_signatures.to_string();
                query.append_pair("numSignatures", &num_signatures);
                let hashes = credential
                    .hashes
                    .iter()
                    .map(|hash| URL_SAFE_NO_PAD.encode(*hash))
                    .collect::<Vec<_>>()
                    .join(",");
                query.append_pair("hashes", &hashes);
                query.append_pair("hashAlgorithmOID", credential.hash_algorithm_oid);
                if let Some(description) = credential.description {
                    query.append_pair("description", description);
                }
            }
        }
        query.append_pair("code_challenge", &pkce.challenge);
        query.append_pair("code_challenge_method", "S256");
        query.append_pair("state", &pkce.state);
        if let Some(lang) = lang.filter(|value| !value.is_empty()) {
            query.append_pair("lang", lang);
        }
    }
    url
}

// Browsers cannot bind a loopback TCP listener and the CSC API does not define
// CORS headers for token endpoints. The loopback authorization-code listener is
// therefore desktop-only and compiled out on wasm32.
#[cfg(not(target_arch = "wasm32"))]
pub struct LoopbackListener {
    listener: std::net::TcpListener,
    port: u16,
}

#[cfg(not(target_arch = "wasm32"))]
impl LoopbackListener {
    pub fn bind() -> Result<Self, CscError> {
        #[cfg(feature = "mas")]
        {
            Err(CscError::new(
                CscErrorKind::Network,
                "loopback sign-in callback is unavailable in this build",
            ))
        }
        #[cfg(not(feature = "mas"))]
        {
            use std::net::TcpListener;

            let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|_| {
                CscError::new(
                    CscErrorKind::Network,
                    "could not bind loopback callback listener",
                )
            })?;
            listener.set_nonblocking(true).map_err(|_| {
                CscError::new(
                    CscErrorKind::Network,
                    "could not configure loopback callback listener",
                )
            })?;
            let port = listener
                .local_addr()
                .map_err(|_| {
                    CscError::new(
                        CscErrorKind::Network,
                        "could not read loopback callback port",
                    )
                })?
                .port();
            Ok(Self { listener, port })
        }
    }

    pub fn redirect_uri(&self) -> String {
        let port = self.port;
        format!("http://127.0.0.1:{port}/callback")
    }

    /// Wait for the browser redirect to the loopback callback and return the code.
    ///
    /// The listener polls with a short sleep so a cancellation flag is observed
    /// promptly. Only GET /callback is accepted; other requests receive a
    /// generic 404 response. The state value is checked in constant time before
    /// the authorization code is accepted.
    pub fn wait_for_code(
        &self,
        expected_state: &str,
        timeout: std::time::Duration,
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Zeroizing<String>, CscError> {
        use std::io::Read;
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        const MAX_HEAD: usize = 8 * 1024;
        const OK_BODY: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Authorization complete</title></head><body><p>Authorization complete. You can close this tab and return to the app.</p></body></html>";
        const FAIL_BODY: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Authorization failed</title></head><body><p>Authorization failed. You can close this tab and return to the app.</p></body></html>";
        const NOT_FOUND_BODY: &str = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Not found</title></head><body><p>Not found.</p></body></html>";

        if expected_state.is_empty() {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "expected OAuth state is empty",
            ));
        }
        let start = Instant::now();
        let overall_deadline = start + timeout;
        loop {
            if cancel.load(Ordering::SeqCst) {
                return Err(CscError::new(
                    CscErrorKind::Cancelled,
                    "authorization cancelled",
                ));
            }
            if Instant::now() >= overall_deadline {
                return Err(CscError::new(
                    CscErrorKind::Timeout,
                    "authorization timed out",
                ));
            }
            match self.listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let conn_deadline =
                        (Instant::now() + Duration::from_secs(5)).min(overall_deadline);
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

                    let mut head = Zeroizing::new(Vec::<u8>::new());
                    let mut buffer = [0u8; 1024];
                    let mut complete = false;
                    let mut too_large = false;
                    loop {
                        if cancel.load(Ordering::SeqCst) {
                            return Err(CscError::new(
                                CscErrorKind::Cancelled,
                                "authorization cancelled",
                            ));
                        }
                        let now = Instant::now();
                        if now >= overall_deadline {
                            return Err(CscError::new(
                                CscErrorKind::Timeout,
                                "authorization timed out",
                            ));
                        }
                        if now >= conn_deadline {
                            break;
                        }
                        let remaining = conn_deadline.saturating_duration_since(now);
                        let read_timeout = remaining.min(Duration::from_millis(200));
                        let _ = stream.set_read_timeout(Some(read_timeout));
                        if head.len() >= MAX_HEAD {
                            too_large = true;
                            break;
                        }
                        match stream.read(&mut buffer) {
                            Ok(0) => break,
                            Ok(read) => {
                                let take = read.min(MAX_HEAD - head.len());
                                head.extend_from_slice(&buffer[..take]);
                                if head.windows(4).any(|window| window == b"\r\n\r\n") {
                                    complete = true;
                                    break;
                                }
                                if take < read || head.len() >= MAX_HEAD {
                                    too_large = true;
                                    break;
                                }
                            }
                            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {
                                continue;
                            }
                            Err(error)
                                if matches!(
                                    error.kind(),
                                    std::io::ErrorKind::WouldBlock
                                        | std::io::ErrorKind::TimedOut
                                ) =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                    if too_large {
                        let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                        continue;
                    }
                    if !complete {
                        continue;
                    }
                    let Ok(request) = std::str::from_utf8(head.as_slice()) else {
                        let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                        continue;
                    };
                    let request_line = request.split("\r\n").next().unwrap_or_default();
                    let mut parts = request_line.split_ascii_whitespace();
                    let method = parts.next();
                    let target = parts.next();
                    let version = parts.next();
                    let (Some(method), Some(target), Some(version)) = (method, target, version)
                    else {
                        let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                        continue;
                    };
                    if !version.starts_with("HTTP/") || method != "GET" {
                        let _ = write_http_response(&mut stream, 404, "Not Found", NOT_FOUND_BODY);
                        continue;
                    }
                    let (path, query) = target.split_once('?').unwrap_or((target, ""));
                    if path != "/callback" {
                        let _ = write_http_response(&mut stream, 404, "Not Found", NOT_FOUND_BODY);
                        continue;
                    }

                    let mut state: Option<String> = None;
                    let mut code: Option<Zeroizing<String>> = None;
                    let mut error_code: Option<String> = None;
                    let mut error_description: Option<String> = None;
                    for (key, value) in form_urlencoded::parse(query.as_bytes()) {
                        match key.as_ref() {
                            "state" => state = Some(value.into_owned()),
                            "code" => code = Some(Zeroizing::new(value.into_owned())),
                            "error" => error_code = Some(value.into_owned()),
                            "error_description" => error_description = Some(value.into_owned()),
                            _ => {}
                        }
                    }
                    let state_matches = state.as_deref().is_some_and(|state| {
                        constant_time_eq(state.as_bytes(), expected_state.as_bytes())
                    });
                    if !state_matches {
                        let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                        return Err(CscError::new(
                            CscErrorKind::StateMismatch,
                            "OAuth state did not match",
                        ));
                    }
                    if let Some(error_code) = error_code {
                        let error = super::types::error_from_oauth(
                            &error_code,
                            error_description.as_deref(),
                        );
                        let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                        return Err(error);
                    }
                    match code {
                        Some(code) if !code.is_empty() => {
                            let _ = write_http_response(&mut stream, 200, "OK", OK_BODY);
                            return Ok(code);
                        }
                        _ => {
                            let _ = write_http_response(&mut stream, 400, "Bad Request", FAIL_BODY);
                            return Err(CscError::new(
                                CscErrorKind::Protocol,
                                "authorization response did not include a code",
                            ));
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    let remaining = overall_deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(CscError::new(
                            CscErrorKind::Timeout,
                            "authorization timed out",
                        ));
                    }
                    let wait = remaining.min(Duration::from_millis(50));
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    return Err(CscError::new(
                        CscErrorKind::Network,
                        "could not accept callback connection",
                    ));
                }
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write_http_response(
    stream: &mut std::net::TcpStream,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    use std::io::Write;

    let content_length = body.len();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {content_length}\r\nContent-Security-Policy: default-src 'none'\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n{body}"
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}
