//! Certificate signing is a direct user action, separate from placing a visual stamp.
mod pem;

use super::{annotate, edit};
use crate::{
    Global,
    input::Input,
    out::{Fail, line, note, print_json, schema},
    secret::{PasswordArgs, Secret},
    write::{self, WriteReport, Written},
};
use clap::{ArgGroup, Args, Subcommand, ValueEnum};
use reader_ops::edit::{
    certificate::{
        self,
        Candidate, Identity, IneligibleCertificate, LongTerm, Options, Placement, Source, TimestampServer, UsagePolicy,
        csc::{self, CredentialInfo, CscAuthSlot, CscClient, CscConfig, CscError, CscSignAuth, LoopbackListener, Pkce, ServiceInfo, build_authorize_url},
    },
    sign,
};
use schemars::JsonSchema;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};

type LoadedIdentities<'a> = (Vec<Identity>, Vec<IneligibleCertificate>, Option<&'a str>, Option<CscAuthSlot>);
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

#[derive(Args)]
#[command(group(ArgGroup::new("source").args(["cert", "p12", "pem", "pkcs11", "system", "csc_url", "beid"])))]
#[command(group(ArgGroup::new("key_source").args(["cert", "pem"])))]
#[command(mut_arg("password_stdin", |a| a.help("Read the signing key password or token PIN from the first line of standard input")))]
#[command(mut_arg("password_file", |a| a.help("Read the signing key password or token PIN from the first line of a private file (0600)")))]
struct IdentityArgs {
    /// PKCS#12 (.p12 or .pfx) file. Read its password with --password-stdin or --password-file.
    #[arg(long, visible_alias = "pkcs12")]
    p12: Option<PathBuf>,
    /// Signing identity: .p12 or .pfx for PKCS#12, otherwise PEM or DER. Use --key for a separate key.
    #[arg(long, value_name = "FILE")]
    cert: Option<PathBuf>,
    /// PEM certificate or chain and its private key. Use --key if the key is in a separate file.
    #[arg(long, value_name = "FILE")]
    pem: Option<PathBuf>,
    /// Separate PEM or DER private key for --cert or --pem.
    #[arg(long, value_name = "FILE", requires = "key_source")]
    key: Option<PathBuf>,
    /// Absolute path to trusted PKCS#11 middleware. Use the password options for the token PIN.
    #[arg(long, value_name = "MODULE")]
    pkcs11: Option<PathBuf>,
    /// Use the Belgian eID's PKCS#11 module, its `BELPIC` token and its `Signature` certificate.
    /// Use the password options for the card PIN. The module is found in its usual install
    /// locations; pass --pkcs11 when it is elsewhere.
    #[arg(long, conflicts_with_all = ["token", "login"])]
    beid: bool,
    /// Certificate label on a PKCS#11 token (the Belgian eID's is `Signature`).
    #[arg(long, value_name = "LABEL")]
    label: Option<String>,
    /// Windows Personal certificate store or macOS Keychain.
    #[arg(long)]
    system: bool,
    #[command(flatten)]
    password: PasswordArgs,
    /// Allow certificates with signing key usage that only list client authentication, smart-card logon or email protection.
    #[arg(long, conflicts_with = "csc_url")]
    allow_non_document_cert: bool,
    /// Exact PKCS#11 token name from sign --list-tokens.
    #[arg(long, value_name = "NAME", requires = "pkcs11")]
    token: Option<String>,
    /// Log in to --token before discovering private certificates for listing or signing.
    #[arg(long, requires = "token")]
    login: bool,
    /// Remote signing through CSC API v2 at this HTTPS base URL (root or ending in /csc/v2).
    #[arg(long, value_name = "URL", group = "source")]
    csc_url: Option<String>,
    /// PEM or DER CA certificate for a private TLS bridge or local certificate service.
    #[arg(long, value_name = "FILE", requires = "csc_url")]
    csc_ca: Option<PathBuf>,
    /// CSC credential ID. Optional when listing or when the account has one usable credential.
    #[arg(long, value_name = "ID", requires = "csc_url")]
    csc_credential: Option<String>,
    /// File holding a CSC OAuth 2.0 bearer access token (first line).
    #[arg(long, value_name = "FILE", requires = "csc_url", conflicts_with_all = ["csc_token_env", "csc_token_stdin", "csc_client_id", "csc_client_secret_file", "csc_client_secret_env", "csc_oauth"])]
    csc_token_file: Option<String>,
    /// Environment variable holding a CSC OAuth 2.0 bearer access token.
    #[arg(long, value_name = "VAR", requires = "csc_url", conflicts_with_all = ["csc_token_file", "csc_token_stdin", "csc_client_id", "csc_client_secret_file", "csc_client_secret_env", "csc_oauth"])]
    csc_token_env: Option<String>,
    /// Read a CSC OAuth 2.0 bearer access token from the first line of standard input.
    #[arg(long, requires = "csc_url", conflicts_with_all = ["csc_token_file", "csc_token_env", "csc_client_id", "csc_client_secret_file", "csc_client_secret_env", "csc_oauth", "password_stdin", "csc_otp_stdin"])]
    csc_token_stdin: bool,
    /// OAuth 2.0 client ID for client credentials or browser authorization.
    #[arg(long, value_name = "ID", requires = "csc_url")]
    csc_client_id: Option<String>,
    /// File holding the OAuth 2.0 client secret (first line).
    #[arg(long, value_name = "FILE", requires_all = ["csc_url", "csc_client_id"], conflicts_with_all = ["csc_client_secret_env", "csc_oauth", "csc_token_file", "csc_token_env", "csc_token_stdin"])]
    csc_client_secret_file: Option<String>,
    /// Environment variable holding the OAuth 2.0 client secret.
    #[arg(long, value_name = "VAR", requires_all = ["csc_url", "csc_client_id"], conflicts_with_all = ["csc_client_secret_file", "csc_oauth", "csc_token_file", "csc_token_env", "csc_token_stdin"])]
    csc_client_secret_env: Option<String>,
    /// Sign in with OAuth 2.0 authorization code and PKCE S256 in a browser, printing the URL and waiting on a loopback listener.
    #[arg(long, requires_all = ["csc_url", "csc_client_id"], conflicts_with_all = ["csc_client_secret_file", "csc_client_secret_env", "csc_token_file", "csc_token_env", "csc_token_stdin"])]
    csc_oauth: bool,
    /// File holding the CSC signing PIN (first line). Falls back to --password-file or --password-stdin.
    #[arg(long, value_name = "FILE", requires = "csc_url", conflicts_with = "csc_pin_env")]
    csc_pin_file: Option<String>,
    /// Environment variable holding the CSC signing PIN.
    #[arg(long, value_name = "VAR", requires = "csc_url", conflicts_with = "csc_pin_file")]
    csc_pin_env: Option<String>,
    /// File holding a CSC one-time code (first line).
    #[arg(long, value_name = "FILE", requires = "csc_url", conflicts_with_all = ["csc_otp_env", "csc_otp_stdin"])]
    csc_otp_file: Option<String>,
    /// Environment variable holding a CSC one-time code.
    #[arg(long, value_name = "VAR", requires = "csc_url", conflicts_with_all = ["csc_otp_file", "csc_otp_stdin"])]
    csc_otp_env: Option<String>,
    /// Read a CSC one-time code from the first line of standard input.
    #[arg(long, requires = "csc_url", conflicts_with_all = ["csc_otp_file", "csc_otp_env", "password_stdin", "csc_token_stdin"])]
    csc_otp_stdin: bool,
    /// Ask the CSC service to send a one-time code before reading it.
    #[arg(long, requires = "csc_url")]
    csc_send_otp: bool,
    /// File holding a pre-obtained CSC signature activation data token (first line).
    #[arg(long, value_name = "FILE", requires = "csc_url", conflicts_with_all = ["csc_sad_env", "csc_pin_file", "csc_pin_env", "csc_otp_file", "csc_otp_env", "csc_otp_stdin", "csc_send_otp"])]
    csc_sad_file: Option<String>,
    /// Environment variable holding a pre-obtained CSC signature activation data token.
    #[arg(long, value_name = "VAR", requires = "csc_url", conflicts_with_all = ["csc_sad_file", "csc_pin_file", "csc_pin_env", "csc_otp_file", "csc_otp_env", "csc_otp_stdin", "csc_send_otp"])]
    csc_sad_env: Option<String>,
}

#[derive(Args)]
pub struct CertsArgs {
    #[command(subcommand)]
    action: CertsAction,
}

#[derive(Subcommand)]
enum CertsAction {
    /// List signing identities. Defaults to the system store on Windows and macOS.
    List(Box<IdentityArgs>),
    /// Generate a self-signed test certificate with an unencrypted private key.
    Create {
        /// Signer's name.
        #[arg(long)]
        name: String,
        /// New private PEM file. Never overwrites a file or writes the key to stdout.
        #[arg(short, long, value_name = "FILE")]
        output: String,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Pades {
    #[value(name = "b-b")]
    Basic,
    #[value(name = "b-t")]
    Timestamped,
    #[value(name = "b-lt")]
    LongTerm,
    #[value(name = "b-lta")]
    Archival,
}

#[derive(Args)]
#[command(mut_group("source", |g| g.required(false)))]
#[command(group(ArgGroup::new("listing").args(["list", "list_tokens"])))]
#[command(group(ArgGroup::new("placement").args(["field", "rect"])))]
#[command(group(ArgGroup::new("artwork").args(["typed", "image", "strokes"])))]
#[command(group(ArgGroup::new("appearance").multiple(true).args(["typed", "image", "strokes", "show_details"]).requires("placement")))]
pub struct SignArgs {
    /// PDF to sign. The original stays untouched. An encrypted PDF needs --input-password-file or --input-password-stdin.
    #[arg(required_unless_present = "listing", conflicts_with = "listing")]
    input: Option<String>,
    /// Read the password of an encrypted input PDF from standard input: its first line.
    #[arg(long, conflicts_with = "input_password_file")]
    input_password_stdin: bool,
    /// Read the password of an encrypted input PDF from this file: its first line.
    #[arg(long, value_name = "PATH", conflicts_with = "input_password_stdin")]
    input_password_file: Option<String>,
    /// New signed PDF.
    #[arg(short, long, required_unless_present = "listing", conflicts_with = "listing")]
    output: Option<String>,
    /// List certificates without signing. PKCS#11 discovery is public unless --login is given.
    #[arg(long)]
    list: bool,
    /// List PKCS#11 token names and PIN requirements without logging in.
    #[arg(long, conflicts_with_all = ["password_stdin", "password_file", "token", "login"])]
    list_tokens: bool,
    #[command(flatten)]
    identity: IdentityArgs,
    /// Select by full SHA-256 fingerprint from --list.
    #[arg(long, conflicts_with = "listing")]
    certificate: Option<String>,
    /// Reason for signing, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    reason: Option<String>,
    /// Signing location, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    location: Option<String>,
    /// Signer's contact information, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    contact: Option<String>,
    /// PAdES profile. Defaults to b-b offline or b-t with --tsa. Higher profiles require --tsa.
    #[arg(long, value_enum, conflicts_with_all = ["listing", "pkcs7"])]
    pades: Option<Pades>,
    /// Embed a DER or PEM certificate revocation list. Repeat for multiple issuers.
    #[arg(long, value_name = "FILE")]
    crl: Vec<String>,
    /// Embed an issuer-signed DER OCSP response for b-lt or b-lta. Repeat for each certificate.
    #[arg(long, value_name = "FILE")]
    ocsp: Vec<String>,
    /// Ask each certificate's issuer over the network for missing revocation material (the CRL its
    /// distribution point names, else its OCSP responder) and embed it for b-lt or b-lta. Off
    /// unless named: nothing in a document causes a request.
    #[arg(long, conflicts_with = "listing")]
    fetch_revocation: bool,
    /// Certify as the first signer: 1 forbids changes, 2 permits form filling and signing, 3 also permits annotations.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=3), conflicts_with = "listing")]
    certify: Option<u8>,
    /// Use RSA-PSS with a compatible RSA signing identity.
    #[arg(long, conflicts_with = "listing")]
    rsa_pss: bool,
    /// Write a detached PKCS#7 signature instead of PAdES.
    #[arg(long, conflicts_with_all = ["listing", "timestamp"])]
    pkcs7: bool,
    /// Send the signature hash to this RFC 3161 server (B-LTA also sends the document hash).
    #[arg(long, visible_alias = "tsa", value_name = "URL", conflicts_with = "listing")]
    timestamp: Option<String>,
    /// Trust this PEM root for timestamp verification instead of the bundled roots.
    #[arg(long, requires = "timestamp", value_name = "PEM")]
    timestamp_root: Option<PathBuf>,
    /// Append a document timestamp to an already-signed PDF without signing it again. Needs
    /// --tsa; --crl, --ocsp and --fetch-revocation add the authority's revocation to /DSS.
    #[arg(long, requires = "timestamp", conflicts_with_all = ["listing", "pades", "pkcs7", "certify", "reason", "location", "contact", "rect", "typed", "image", "strokes", "show_details", "rsa_pss", "certificate", "cert", "p12", "pem", "pkcs11", "system", "csc_url", "beid"])]
    doc_timestamp: bool,
    /// Fill a named empty signature field, or name the new field for --doc-timestamp.
    #[arg(long, conflicts_with = "listing")]
    field: Option<String>,
    /// Page for a new visible signature, from 1 (default 1).
    #[arg(long, requires = "rect")]
    page: Option<usize>,
    /// Signature area in points from top left. Shows signer details by default. With neither --field nor --box the signature is invisible.
    #[arg(long = "box", visible_alias = "visible", value_name = "X,Y,W,H", conflicts_with = "listing")]
    rect: Option<String>,
    /// Show the signer name, date and any reason and location in --field or --box, with or without artwork.
    #[arg(long, conflicts_with = "listing")]
    show_details: bool,
    /// Handwritten appearance from text, for --box or --field.
    #[arg(long, conflicts_with = "listing")]
    typed: Option<String>,
    /// Appearance from a PNG or JPEG.
    #[arg(long, conflicts_with = "listing")]
    image: Option<String>,
    /// Appearance from drawn strokes, as in annotate sign.
    #[arg(long, conflicts_with = "listing")]
    strokes: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Tokens {
    schema: String,
    tokens: Vec<Token>,
}

#[derive(Serialize, JsonSchema)]
struct Token {
    name: String,
    needs_pin: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Certificates {
    schema: String,
    certificates: Vec<Certificate>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    ineligible: Vec<Ineligible>,
}

#[derive(Serialize, JsonSchema)]
struct Certificate {
    subject: String,
    issuer: String,
    fingerprint: String,
    expires: String,
    token: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    non_document_signing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

#[derive(Serialize, JsonSchema)]
struct Ineligible {
    subject: String,
    issuer: String,
    fingerprint: String,
    expires: String,
    token: Option<String>,
    reason: String,
    opt_in_eligible: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    purposes: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Created {
    schema: String,
    path: String,
    name: String,
}

pub fn certs(a: &CertsArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        CertsAction::List(args) => args.list(g),
        CertsAction::Create { name, output } => {
            if output == "-" {
                return Err(Fail::usage("choose a new private PEM file with --output"));
            }
            crate::confine::write(output)?;
            let pem = certificate::create_local(name).map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
            pem::publish(Path::new(output), &pem).map_err(|e| Fail::io(format!("{output}: {e}")))?;
            if g.json {
                print_json(&Created { schema: schema("certificate"), path: output.clone(), name: name.trim().into() })
            } else {
                line(format!("Wrote a self-signed test certificate and private key to {}.", output.escape_debug()))
            }
        }
    }
}

struct CscSession {
    client: CscClient,
    info: ServiceInfo,
    token: Secret,
}

fn csc_fail(error: CscError) -> Fail {
    let mut message = error.to_string();
    if let Some(code) = error.code.as_deref().filter(|code| !code.is_empty()) {
        if !message.is_empty() {
            message.push_str(": ");
        }
        message.push_str(code);
    }
    if let Some(status) = error.http_status {
        message.push_str(&format!(" (HTTP {status})"));
    }
    let fail = Fail::new("certificate", 2, message);
    if matches!(error.kind, csc::CscErrorKind::InsecureTransport) {
        fail.hint("use an HTTPS CSC URL; plain HTTP is refused")
    } else {
        fail
    }
}

/// Where the Belgian eID's middleware puts its PKCS#11 module, on this platform.
fn beid_module() -> Result<PathBuf, Fail> {
    certificate::eid_module().ok_or_else(|| {
        Fail::usage("the Belgian eID PKCS#11 module was not found in its usual install locations")
            .hint("install the eID middleware, or pass --pkcs11 with the library's absolute path")
    })
}

/// The Belgian eID's token name, whichever serial it carries.
fn is_beid_token(name: &str) -> bool {
    name.split_whitespace().next().is_some_and(|label| label.eq_ignore_ascii_case("BELPIC"))
}
impl IdentityArgs {
    fn csc_config(&self) -> Result<CscConfig, Fail> {
        let url = self.csc_url.as_deref().map(str::trim).filter(|url| !url.is_empty()).ok_or_else(|| Fail::usage("--csc-url requires a URL"))?;
        let mut config = CscConfig::new(url);
        if let Some(path) = &self.csc_ca {
            let name = path.to_string_lossy().into_owned();
            crate::confine::read(&name)?;
            let file = crate::input::open_regular(&name)?;
            let mut bytes = Vec::new();
            file.take((256 << 10) + 1).read_to_end(&mut bytes).map_err(|e| Fail::io(format!("{name}: {}", e.kind())))?;
            if bytes.len() > 256 << 10 {
                return Err(Fail::new("certificate", 2, format!("{name}: CA certificate bundle exceeds 256 KiB")));
            }
            config = config.with_ca_pem_or_der(&bytes).map_err(csc_fail)?;
        }
        Ok(config)
    }

    fn csc_token_secret(&self) -> Result<Option<Secret>, Fail> {
        if let Some(path) = &self.csc_token_file {
            return crate::secret::from_file_named(path, "CSC token").map(Some);
        }
        if let Some(var) = &self.csc_token_env {
            return crate::secret::from_env(var, "CSC token").map(Some);
        }
        if self.csc_token_stdin {
            return crate::secret::from_stdin_line("CSC token").map(Some);
        }
        Ok(None)
    }

    fn csc_client_secret(&self) -> Result<Option<Secret>, Fail> {
        if let Some(path) = &self.csc_client_secret_file {
            return crate::secret::from_file_named(path, "CSC client secret").map(Some);
        }
        if let Some(var) = &self.csc_client_secret_env {
            return crate::secret::from_env(var, "CSC client secret").map(Some);
        }
        Ok(None)
    }

    fn csc_pin(&self) -> Result<Option<Secret>, Fail> {
        if let Some(path) = &self.csc_pin_file {
            return crate::secret::from_file_named(path, "CSC PIN").map(Some);
        }
        if let Some(var) = &self.csc_pin_env {
            return crate::secret::from_env(var, "CSC PIN").map(Some);
        }
        Ok(self.password.get()?.map(|pin| zeroize::Zeroizing::new(pin.to_string())))
    }

    fn csc_otp(&self) -> Result<Option<Secret>, Fail> {
        if let Some(path) = &self.csc_otp_file {
            return crate::secret::from_file_named(path, "CSC one-time code").map(Some);
        }
        if let Some(var) = &self.csc_otp_env {
            return crate::secret::from_env(var, "CSC one-time code").map(Some);
        }
        if self.csc_otp_stdin {
            return crate::secret::from_stdin_line("CSC one-time code").map(Some);
        }
        Ok(None)
    }

    fn csc_sad(&self) -> Result<Option<Secret>, Fail> {
        if let Some(path) = &self.csc_sad_file {
            return crate::secret::from_file_named(path, "CSC authorization token").map(Some);
        }
        if let Some(var) = &self.csc_sad_env {
            return crate::secret::from_env(var, "CSC authorization token").map(Some);
        }
        Ok(None)
    }

    fn csc_connect(&self) -> Result<CscSession, Fail> {
        let client = CscClient::new(self.csc_config()?).map_err(csc_fail)?;
        let token_secret = self.csc_token_secret()?;
        let client_secret = self.csc_client_secret()?;
        let info = client.info().map_err(csc_fail)?;
        let token = if let Some(token) = token_secret {
            token
        } else {
            let client_id = self
                .csc_client_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| {
                    Fail::usage("CSC signing needs an access token or --csc-client-id")
                        .hint("pass --csc-token-file/environment/stdin, --csc-client-id with --csc-client-secret-file/environment, or --csc-oauth with --csc-client-id")
                })?;
            let endpoints = client.oauth2_endpoints(&info).map_err(csc_fail)?;
            if let Some(secret) = client_secret {
                client.client_credentials(&endpoints.token, client_id, secret.as_str(), None).map_err(csc_fail)?.access_token
            } else if self.csc_oauth {
                let listener = LoopbackListener::bind().map_err(csc_fail)?;
                let pkce = Pkce::generate().map_err(csc_fail)?;
                let redirect = listener.redirect_uri();
                let lang = (!info.lang.trim().is_empty()).then_some(info.lang.as_str());
                let url = build_authorize_url(&endpoints.authorize, client_id, &redirect, &pkce, None, lang);
                note(format!("Open this URL to authorize CSC signing: {url}"));
                let cancel = AtomicBool::new(false);
                let code = listener.wait_for_code(&pkce.state, Duration::from_secs(180), &cancel).map_err(csc_fail)?;
                client.exchange_code(&endpoints.token, client_id, None, code.as_str(), &redirect, pkce.verifier.as_str()).map_err(csc_fail)?.access_token
            } else {
                return Err(Fail::usage("CSC signing needs an access token or a client secret, or --csc-oauth")
                    .hint("pass --csc-token-file/environment/stdin, --csc-client-id with --csc-client-secret-file/environment, or --csc-oauth with --csc-client-id"));
            }
        };
        Ok(CscSession { client, info, token })
    }

    fn csc_credentials(&self, session: &CscSession) -> Result<Vec<CredentialInfo>, Fail> {
        if let Some(id) = &self.csc_credential {
            let id = id.trim();
            if id.is_empty() {
                return Err(Fail::usage("--csc-credential requires a credential ID"));
            }
            let info = session.client.credential_info(session.token.as_str(), id).map_err(csc_fail)?;
            return Ok(vec![info]);
        }
        session.client.list_credentials(session.token.as_str()).map_err(csc_fail)
    }

    fn csc_select_otp_target<'a>(&self, creds: &'a [CredentialInfo]) -> Result<&'a CredentialInfo, Fail> {
        if self.csc_credential.is_some() {
            return creds.first().ok_or_else(|| Fail::usage("the selected CSC credential was not found"));
        }
        let usable = creds.iter().filter(|cred| cred.is_usable()).collect::<Vec<_>>();
        match usable.as_slice() {
            [one] => Ok(*one),
            [] => Err(Fail::usage("no usable CSC credential found").hint("check the account or choose one with --csc-credential")),
            _ => Err(Fail::usage("several CSC credentials are usable; select one with --csc-credential ID")
                .hint("run `sign --list` with the same CSC options to see credential IDs")),
        }
    }

    fn csc_request_otp(&self, session: &CscSession, credential: &CredentialInfo) -> Result<(), Fail> {
        if !self.csc_send_otp {
            return Ok(());
        }
        let auth_object_id = credential.otp_object().map(|object| object.id.as_str());
        let _challenge = session
            .client
            .request_otp(session.token.as_str(), &session.info, credential.credential_id.as_str(), auth_object_id)
            .map_err(csc_fail)?;
        note("One-time code requested.");
        Ok(())
    }

    fn csc_identities(&self) -> Result<LoadedIdentities<'_>, Fail> {
        let session = self.csc_connect()?;
        let creds = self.csc_credentials(&session)?;
        let credential = creds
            .iter()
            .find(|cred| Some(cred.credential_id.as_str()) == self.csc_credential.as_deref().map(str::trim))
            .cloned()
            .or_else(|| {
                if self.csc_credential.is_none() {
                    let usable = creds.iter().filter(|cred| cred.is_usable()).collect::<Vec<_>>();
                    (usable.len() == 1).then(|| (*usable[0]).clone())
                } else {
                    None
                }
            })
            .ok_or_else(|| {
                if self.csc_credential.is_some() {
                    Fail::usage("the selected CSC credential was not found")
                } else {
                    let usable = creds.iter().filter(|cred| cred.is_usable()).count();
                    if usable == 0 {
                        Fail::usage("no usable CSC credential found").hint("check the account or choose one with --csc-credential")
                    } else {
                        Fail::usage("several CSC credentials are usable; select one with --csc-credential ID")
                            .hint("run `sign --list` with the same CSC options to see credential IDs")
                    }
                }
            })?;
        if let Some(reason) = credential.unusable_reason() {
            return Err(csc_fail(CscError::new(reason, format!("CSC credential {} is not usable", credential.credential_id))));
        }
        self.csc_request_otp(&session, &credential)?;
        let otp = self.csc_otp()?;
        let auth = if let Some(sad) = self.csc_sad()? {
            CscSignAuth::Sad(sad)
        } else {
            let pin = self.csc_pin()?;
            if credential.needs_pin() && pin.as_deref().is_none_or(|pin| pin.is_empty()) {
                return Err(Fail::usage("this CSC credential requires a PIN")
                    .hint("give --csc-pin-file, --csc-pin-env, --password-file or --password-stdin"));
            }
            if credential.needs_otp() && otp.as_deref().is_none_or(|otp| otp.is_empty()) {
                return Err(Fail::usage("this CSC credential requires a one-time code")
                    .hint("give --csc-otp-file, --csc-otp-env or --csc-otp-stdin"));
            }
            CscSignAuth::Explicit { pin, otp, description: None, cancel: Arc::new(AtomicBool::new(false)) }
        };
        let slot = CscAuthSlot::new(auth);
        let CscSession { client, info, token } = session;
        let mut identity = client.identity_with_auth_slot(token, &info, &credential, slot.clone()).map_err(csc_fail)?;
        identity.token = Some(credential.credential_id.clone());
        Ok((vec![identity], Vec::new(), None, Some(slot)))
    }

    fn csc_list_identities(&self) -> Result<LoadedIdentities<'_>, Fail> {
        let session = self.csc_connect()?;
        let creds = self.csc_credentials(&session)?;
        if self.csc_send_otp {
            let target = self.csc_select_otp_target(&creds)?;
            self.csc_request_otp(&session, target)?;
            let _ = self.csc_otp()?;
        }
        let mut identities = Vec::new();
        for credential in &creds {
            match csc::preview_identity(credential) {
                Ok(mut identity) => {
                    identity.token = Some(credential.credential_id.clone());
                    identities.push(identity);
                }
                Err(error) if self.csc_credential.is_some() => return Err(csc_fail(error)),
                Err(_) => {}
            }
        }
        Ok((identities, Vec::new(), None, None))
    }

    fn usage_policy(&self) -> UsagePolicy {
        if self.allow_non_document_cert { UsagePolicy::AllowNonDocumentSigning } else { UsagePolicy::Strict }
    }

    fn module(&self) -> Result<PathBuf, Fail> {
        if self.beid {
            beid_module()
        } else if let Some(path) = &self.pkcs11 {
            Ok(path.clone())
        } else {
            Err(Fail::usage("--list-tokens requires --pkcs11 MODULE or --beid"))
        }
    }
    fn has_source(&self) -> bool {
        self.cert.is_some() || self.p12.is_some() || self.pem.is_some() || self.pkcs11.is_some() || self.system || self.csc_url.is_some() || self.beid
    }

    fn source(&self) -> Result<Source, Fail> {
        if (self.login || self.token.is_some()) && self.pkcs11.is_none() {
            return Err(Fail::usage("--login and --token require --pkcs11"));
        }
        if let Some(path) = &self.p12 {
            return Ok(Source::Pkcs12(path.clone()));
        }
        if let Some(path) = &self.cert
            && path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("p12") || ext.eq_ignore_ascii_case("pfx"))
        {
            if self.key.is_some() {
                return Err(Fail::usage("--key requires a PEM or DER certificate, not a PKCS#12 file"));
            }
            return Ok(Source::Pkcs12(path.clone()));
        }
        if let Some(certificates) = self.pem.as_ref().or(self.cert.as_ref()) {
            return Ok(Source::Pem { certificates: certificates.clone(), key: self.key.clone() });
        }
        if let Some(path) = &self.pkcs11 {
            if self.login {
                let token = self.token.as_ref().filter(|name| !name.trim().is_empty()).ok_or_else(|| {
                    Fail::usage("--login requires a token name").hint("use --list-tokens, then pass --token with the exact name")
                })?;
                return Ok(Source::Pkcs11Login { module: path.clone(), token: token.clone() });
            }
            return Ok(Source::Pkcs11(path.clone()));
        }
        #[cfg(any(windows, target_os = "macos"))]
        return Ok(Source::System);
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(Fail::usage("choose --cert or --pkcs11 on this platform"))
    }

    fn identities(&self, list: bool) -> Result<LoadedIdentities<'_>, Fail> {
        if self.csc_url.is_some() {
            return if list { self.csc_list_identities() } else { self.csc_identities() };
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        if list && !self.system && !self.beid && self.cert.is_none() && self.p12.is_none() && self.pem.is_none() && self.pkcs11.is_none() {
            return Ok((Vec::new(), Vec::new(), None, None));
        }
        if self.label.is_some() && self.pkcs11.is_none() && !self.beid {
            return Err(Fail::usage("--label requires --pkcs11 or --beid"));
        }
        let beid = if self.beid { Some(beid_module()?) } else { None };
        let source = if let Some(module) = &beid {
            if list {
                // Listing is public on a card: no PIN is asked for.
                Source::Pkcs11(module.clone())
            } else {
                let tokens = certificate::tokens(module).map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
                let chosen = tokens
                    .iter()
                    .find(|t| is_beid_token(&t.name))
                    .or_else(|| (tokens.len() == 1).then(|| &tokens[0]))
                    .ok_or_else(|| Fail::usage("no BELPIC token was found: is the eID card in the reader?"))?;
                Source::Pkcs11Login { module: module.clone(), token: chosen.name.clone() }
            }
        } else {
            self.source()?
        };
        // Public discovery never needs the signing PIN, even when one was supplied.
        let public = if beid.is_some() { list } else { self.pkcs11.is_some() && !self.login };
        let password = if public && list { None } else { self.password.get()? };
        let credentials = if public { "" } else { password.unwrap_or_default() };
        let found = source.candidates(credentials, self.usage_policy());
        #[cfg(any(windows, target_os = "macos"))]
        if list
            && matches!(source, Source::System)
            && (found.as_ref().is_ok_and(Vec::is_empty)
                || found.as_ref().is_err_and(|err| err.is::<certificate::NoIdentities>()))
        {
            return Ok((Vec::new(), Vec::new(), None, None));
        }
        let candidates = found.map_err(|e| {
            let fail = Fail::new("certificate", 2, e.to_string());
            if self.beid {
                fail.hint("is the eID card in the reader? check `sign --list-tokens --beid`")
            } else if public && e.is::<certificate::NoIdentities>() {
                fail.hint("for private certificates, use --list-tokens, then retry with --login --token NAME")
            } else {
                fail
            }
        })?;
        if candidates.is_empty() {
            let fail = Fail::new("certificate", 2, certificate::NoIdentities.to_string());
            return Err(if public {
                fail.hint("for private certificates, use --list-tokens, then retry with --login --token NAME")
            } else {
                fail
            });
        }
        let (mut ids, mut ineligible) = split_candidates(candidates);
        if let Some(token) = &self.token {
            ids.retain(|id| id.token.as_ref() == Some(token));
            ineligible.retain(|cert| cert.token.as_ref() == Some(token));
        }
        if self.beid {
            ids.retain(|id| id.token.as_deref().is_some_and(is_beid_token));
        }
        let label = self.label.as_deref().or_else(|| (self.beid && !list).then_some("Signature"));
        if let Some(want) = label {
            ids.retain(|id| id.label.as_deref().is_some_and(|l| l.eq_ignore_ascii_case(want)));
            if ids.is_empty() {
                return Err(Fail::usage(format!("no certificate labelled {want:?} on the token"))
                    .hint("run `certs list --beid` (or `--pkcs11 MODULE`) to see the token's certificate labels"));
            }
        }
        Ok((ids, ineligible, password, None))
    }

    fn list(&self, g: &Global) -> Result<(), Fail> {
        let (ids, ineligible, _, _) = self.identities(true)?;
        if g.json {
            let certificates = ids
                .into_iter()
                .map(|id| {
                    let non_document_signing = id.is_non_document_signing();
                    Certificate {
                        subject: id.subject,
                        issuer: id.issuer,
                        fingerprint: id.fingerprint,
                        expires: id.expires,
                        token: id.token,
                        non_document_signing,
                        label: id.label,
                    }
                })
                .collect::<Vec<_>>();
            let ineligible = ineligible.iter().map(ineligible_json).collect::<Vec<_>>();
            return print_json(&Certificates { schema: schema("certificates"), certificates, ineligible });
        }
        if ids.is_empty() && ineligible.is_empty() {
            note("no signing identities found; choose --cert FILE, --pkcs11 MODULE or --csc-url URL");
        }
        for id in &ids {
            let suffix = if id.is_non_document_signing() { "  [not marked for document signing]" } else { "" };
            let token = id.token.as_deref().unwrap_or_default();
            match id.label.as_deref() {
                Some(label) => line(format!(
                    "{}  {}  {}  {}  {token}  {label}{suffix}",
                    id.fingerprint,
                    id.subject,
                    id.issuer,
                    id.expires,
                ))?,
                None => line(format!(
                    "{}  {}  {}  {}  {token}{suffix}",
                    id.fingerprint,
                    id.subject,
                    id.issuer,
                    id.expires,
                ))?,
            }
        }
        for cert in &ineligible {
            let mut text = format!(
                "{}  {}  {}  {}  {}  [ineligible: {}]",
                cert.fingerprint,
                cert.subject,
                cert.issuer,
                cert.expires,
                cert.token.as_deref().unwrap_or_default(),
                cert.reason.message()
            );
            if !cert.purposes.is_empty() {
                let purposes = cert.purposes.iter().map(|purpose| purpose.label()).collect::<Vec<_>>().join(", ");
                text.push_str(&format!("  ({purposes})"));
            }
            line(text)?;
        }
        if ineligible.iter().any(|cert| cert.opt_in_eligible) {
            note("some certificates are not marked for document signing; pass --allow-non-document-cert to allow them");
        }
        Ok(())
    }
}

fn split_candidates(candidates: Vec<Candidate>) -> (Vec<Identity>, Vec<IneligibleCertificate>) {
    let mut eligible = Vec::new();
    let mut ineligible = Vec::new();
    for candidate in candidates {
        match candidate {
            Candidate::Eligible(identity) => eligible.push(identity),
            Candidate::Ineligible(cert) => ineligible.push(cert),
        }
    }
    (eligible, ineligible)
}

fn ineligible_json(cert: &IneligibleCertificate) -> Ineligible {
    Ineligible {
        subject: cert.subject.clone(),
        issuer: cert.issuer.clone(),
        fingerprint: cert.fingerprint.clone(),
        expires: cert.expires.clone(),
        token: cert.token.clone(),
        reason: cert.reason.code().to_owned(),
        opt_in_eligible: cert.opt_in_eligible,
        purposes: cert.purposes.iter().map(|purpose| purpose.code().to_owned()).collect(),
    }
}

impl SignArgs {
    fn profile(&self) -> Result<(&'static str, Option<LongTerm>), Fail> {
        if self.pkcs7 {
            return Ok(("PKCS#7", None));
        }
        let profile = self.pades.unwrap_or(if self.timestamp.is_some() { Pades::Timestamped } else { Pades::Basic });
        if matches!(profile, Pades::Basic) {
            if self.timestamp.is_some() {
                return Err(Fail::usage("--pades b-b is offline; use --pades b-t with --tsa"));
            }
        } else if self.timestamp.is_none() {
            return Err(Fail::usage("timestamped profiles require an explicit --tsa URL"));
        }
        if matches!(profile, Pades::Basic | Pades::Timestamped) {
            if !self.crl.is_empty() || !self.ocsp.is_empty() || self.fetch_revocation {
                return Err(Fail::usage("--crl, --ocsp or --fetch-revocation requires --pades b-lt or b-lta"));
            }
            return Ok((if self.timestamp.is_some() { "PAdES-B-T" } else { "PAdES-B-B" }, None));
        }
        if self.crl.is_empty() && self.ocsp.is_empty() && !self.fetch_revocation {
            return Err(Fail::usage("b-lt and b-lta require --crl, --ocsp or --fetch-revocation evidence"));
        }
        let archive = matches!(profile, Pades::Archival);
        if self.crl.len() + self.ocsp.len() > 64 {
            return Err(Fail::usage("provide at most 64 revocation files"));
        }
        let mut remaining = 32 << 20;
        let mut read = |path: &String| {
            use std::io::Read;
            let mut bytes = Vec::new();
            crate::input::open_regular(path)?.take(remaining + 1).read_to_end(&mut bytes).map_err(|e| Fail::io(format!("{path}: {e}")))?;
            remaining = remaining.checked_sub(bytes.len() as u64).ok_or_else(|| Fail::usage("revocation files exceed 32 MiB in total"))?;
            Ok(bytes)
        };
        let crls = self.crl.iter().map(|path| read(path).and_then(|bytes| certificate::crl_der(&bytes).map_err(|e| Fail::usage(format!("{path}: {e}"))))).collect::<Result<_, Fail>>()?;
        let ocsps = self.ocsp.iter().map(read).collect::<Result<_, Fail>>()?;
        Ok((if archive { "PAdES-B-LTA" } else { "PAdES-B-LT" }, Some(LongTerm { crls, ocsps, archive, fetch: self.fetch_revocation })))
    }

    fn appearance(&self) -> Result<Option<sign::Signature>, Fail> {
        let color = [0.05, 0.1, 0.35];
        let sig = if let Some(name) = &self.typed {
            sign::typed(name, annotate::SIGNATURE_FONT, color)
        } else if let Some(strokes) = &self.strokes {
            sign::drawn(&annotate::strokes_of(strokes)?, 2.5, color)
        } else if let Some(path) = &self.image {
            sign::image(path, &std::fs::read(path).map_err(|e| Fail::io(e.to_string()))?)
        } else {
            return Ok(None);
        };
        sig.map(Some).map_err(Fail::from)
    }
}

fn document_timestamp(a: &SignArgs, g: &Global) -> Result<(), Fail> {
    let input = a.input.as_deref().ok_or_else(|| Fail::usage("give a PDF to stamp"))?;
    let output = a.output.as_deref().filter(|p| *p != "-").ok_or_else(|| Fail::usage("give a new file path with --output"))?;
    let url = a.timestamp.as_deref().ok_or_else(|| Fail::usage("--doc-timestamp needs --tsa URL"))?;
    if a.input_password_stdin && a.identity.password.password_stdin {
        return Err(Fail::usage("the PDF password and the signing key password can't both come from standard input").hint("give one of them with a *-file option"));
    }
    let input_password: Option<zeroize::Zeroizing<String>> = if let Some(path) = &a.input_password_file {
        Some(crate::secret::from_file(path)?)
    } else if a.input_password_stdin {
        Some(crate::secret::from_stdin()?)
    } else {
        None
    };
    let pdf_password = input_password.as_deref().map(String::as_str);
    let pdf = Input::open(input, pdf_password)?;
    let doc = edit::open(&pdf, pdf_password)?;
    let pages = doc.page_count();
    let server = TimestampServer::new(url, a.timestamp_root.as_deref()).map_err(|e| Fail::usage(format!("timestamp: {e}")))?;
    if a.crl.len() + a.ocsp.len() > 64 {
        return Err(Fail::usage("provide at most 64 revocation files"));
    }
    let mut remaining = 32 << 20;
    let mut read = |path: &String| {
        use std::io::Read;
        let mut bytes = Vec::new();
        crate::input::open_regular(path)?.take(remaining + 1).read_to_end(&mut bytes).map_err(|e| Fail::io(format!("{path}: {e}")))?;
        remaining = remaining.checked_sub(bytes.len() as u64).ok_or_else(|| Fail::usage("revocation files exceed 32 MiB in total"))?;
        Ok(bytes)
    };
    let crls = a.crl.iter().map(|path| read(path).and_then(|bytes| certificate::crl_der(&bytes).map_err(|e| Fail::usage(format!("{path}: {e}"))))).collect::<Result<Vec<Vec<u8>>, Fail>>()?;
    let ocsps = a.ocsp.iter().map(read).collect::<Result<Vec<Vec<u8>>, Fail>>()?;
    if !crls.is_empty() || !ocsps.is_empty() {
        certificate::check_evidence(&crls, &ocsps).map_err(|e| Fail::usage(e.to_string()))?;
    }
    let stamped = certificate::document_timestamp_copy(doc, Path::new(output), &server, a.field.as_deref(), crls, ocsps, a.fetch_revocation).map_err(Fail::from)?;
    let mut report = WriteReport::new("sign", vec![input.into()], false);
    report.warnings = stamped.notes;
    let mut details = serde_json::json!({"field": stamped.field, "doc_timestamp": true});
    if stamped.crls > 0 || stamped.ocsps > 0 {
        details["revocation"] = serde_json::json!({"crls": stamped.crls, "ocsps": stamped.ocsps});
    }
    report.details = details;
    report.outputs.push(Written {
        path: output.into(),
        bytes: stamped.bytes,
        pages,
        signatures: None,
        mode: Some("incremental".into()),
        reason: Some("document timestamp".into()),
        source_pages: None,
    });
    write::report(report, g.json)
}

pub fn run(a: &SignArgs, g: &Global) -> Result<(), Fail> {
    if a.list_tokens {
        let module = a.identity.module()?;
        let tokens = certificate::tokens(&module).map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
        if g.json {
            let tokens = tokens.into_iter().map(|t| Token { name: t.name, needs_pin: t.needs_pin }).collect();
            return print_json(&Tokens { schema: schema("pkcs11-tokens"), tokens });
        }
        if tokens.is_empty() {
            note("no PKCS#11 tokens found");
        }
        for token in tokens {
            line(format!("{}  {}", token.name, if token.needs_pin { "PIN required" } else { "no CLI PIN required" }))?;
        }
        return Ok(());
    }
    if a.list {
        return a.identity.list(g);
    }
    if a.doc_timestamp {
        return document_timestamp(a, g);
    }
    if !a.identity.has_source() {
        return Err(Fail::usage("choose one of --cert, --p12, --pem, --pkcs11, --system, --csc-url or --beid"));
    }
    if a.input_password_stdin && a.identity.password.password_stdin {
        return Err(Fail::usage("the PDF password and the signing key password can't both come from standard input").hint("give one of them with a *-file option"));
    }
    let input_password: Option<zeroize::Zeroizing<String>> = if let Some(path) = &a.input_password_file {
        Some(crate::secret::from_file(path)?)
    } else if a.input_password_stdin {
        Some(crate::secret::from_stdin()?)
    } else {
        None
    };
    let pdf_password = input_password.as_deref().map(String::as_str);
    let (profile, long_term) = a.profile()?;
    let (mut ids, ineligible, password, csc_slot) = a.identity.identities(false)?;
    if let Some(fp) = &a.certificate {
        ids.retain(|id| id.fingerprint.eq_ignore_ascii_case(fp));
    }
    if ids.is_empty() {
        if let Some(fp) = &a.certificate {
            if let Some(cert) = ineligible.iter().find(|cert| cert.fingerprint.eq_ignore_ascii_case(fp)) {
                let fail = Fail::new("certificate", 2, format!("selected certificate cannot be used for signing: {}", cert.reason.message()));
                return Err(if cert.opt_in_eligible {
                    fail.hint("retry with --allow-non-document-cert to sign with a certificate not marked for document signing")
                } else {
                    fail
                });
            }
            return Err(Fail::usage("no matching signing certificate or token").hint("check the fingerprint and token with --list"));
        }
        if !ineligible.is_empty() {
            let message = match ineligible.as_slice() {
                [cert] => format!("no eligible signing certificate found ({})", cert.reason.message()),
                _ => certificate::NoIdentities.to_string(),
            };
            let fail = Fail::new("certificate", 2, message);
            return Err(if ineligible.iter().any(|cert| cert.opt_in_eligible) {
                fail.hint("retry with --allow-non-document-cert to allow certificates not marked for document signing, or run with --list to inspect them")
            } else {
                fail.hint("run with --list to inspect why the available certificates cannot sign")
            });
        }
        return Err(Fail::usage("no matching signing certificate or token").hint("check the fingerprint and token with --list"));
    }
    let [identity] = ids.as_mut_slice() else {
        return Err(Fail::usage("select one identity with --certificate and its SHA-256 fingerprint from --list")
            .hint("if the same certificate appears on multiple tokens, also give --token with the exact token string from --list"));
    };
    if a.rsa_pss {
        identity.use_rsa_pss().map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
    }
    let input = a.input.as_deref().ok_or_else(|| Fail::usage("give a PDF to sign"))?;
    let output = a.output.as_deref().filter(|p| *p != "-").ok_or_else(|| Fail::usage("give a new file path with --output"))?;
    let pdf = Input::open(input, pdf_password)?;
    let doc = edit::open(&pdf, pdf_password)?;
    let pages = doc.page_count();
    let signatures = doc.signatures() + 1 + usize::from(long_term.as_ref().is_some_and(|lt| lt.archive));
    let appearance = a.appearance()?;
    let placement = if let Some(name) = &a.field {
        Placement::Field(name.clone())
    } else if let Some(rect) = &a.rect {
        let page = a.page.unwrap_or(1).checked_sub(1).ok_or_else(|| Fail::usage("page numbers start at 1"))?;
        Placement::New { page, rect: annotate::box_of(rect, "--box")? }
    } else {
        Placement::Invisible
    };
    let timestamp = a
        .timestamp
        .as_deref()
        .map(|url| TimestampServer::new(url, a.timestamp_root.as_deref()))
        .transpose()
        .map_err(|e| Fail::usage(format!("timestamp: {e}")))?;
    let options = Options {
        identity,
        pin: password,
        timestamp: timestamp.as_ref(),
        placement,
        appearance: appearance.as_ref(),
        reason: a.reason.as_deref().unwrap_or_default(),
        location: a.location.as_deref().unwrap_or_default(),
        contact: a.contact.as_deref().unwrap_or_default(),
        show_details: a.show_details || (a.rect.is_some() && appearance.is_none()),
        certify: a.certify,
        pkcs7: a.pkcs7,
        long_term: long_term.as_ref(),
    };
    let signed = certificate::sign_copy_report(doc, Path::new(output), options).map_err(|e| {
        if let Some(error) = csc_slot.as_ref().and_then(|slot| slot.take_error()) {
            csc_fail(error)
        } else {
            Fail::from(e)
        }
    })?;
    let (field, bytes) = (signed.field, signed.bytes);
    let mut report = WriteReport::new("sign", vec![input.into()], false);
    report.warnings = signed.notes;
    report.outputs.push(Written {
        path: output.into(),
        bytes,
        pages,
        signatures: Some(signatures),
        mode: Some("incremental".into()),
        reason: Some("certificate signature".into()),
        source_pages: None,
    });
    report.details = serde_json::json!({"field": field, "fingerprint": identity.fingerprint, "profile": profile, "doc_mdp": a.certify});
    write::report(report, g.json)
}
