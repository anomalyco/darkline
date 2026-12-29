use super::{CscError, CscErrorKind};
use std::net::{Ipv4Addr, Ipv6Addr};
use url::{Host, Url};

/// Normalize a CSC API base URL to `https://host[prefix]/csc/v2`.
///
/// Plain HTTP is only accepted for IPv4 127.0.0.1 and IPv6 ::1 when the
/// caller explicitly allows loopback HTTP. Every other HTTP host, including
/// localhost and private ranges, is refused.
pub fn normalize_csc_base(raw: &str, allow_loopback_http: bool) -> Result<Url, CscError> {
    let mut url = validate_base(raw, allow_loopback_http)?;
    let mut path = url.path().trim_end_matches('/').to_string();
    if !path.ends_with("/csc/v2") {
        path.push_str("/csc/v2");
    }
    url.set_path(&path);
    Ok(url)
}

/// Build a CSC API method URL below the normalized base path.
pub fn endpoint(csc_base: &Url, method: &str) -> String {
    let base = csc_base.as_str().trim_end_matches('/');
    let method = method.trim_start_matches('/');
    if method.is_empty() {
        base.to_string()
    } else {
        format!("{base}/{method}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OAuth2Endpoints {
    pub authorize: Url,
    pub token: Url,
}

/// Resolve OAuth 2.0 authorize and token endpoints from an advertised base.
///
/// A server may advertise the OAuth base as a bare origin, a CSC base ending
/// in /csc/v2, or a base already ending in /oauth2. All three forms are
/// normalized without duplicating path segments.
pub fn resolve_oauth2_endpoints(
    csc_base: &Url,
    info_oauth2: Option<&str>,
    allow_loopback_http: bool,
) -> Result<OAuth2Endpoints, CscError> {
    let allow_loopback_http = allow_loopback_http && csc_base.scheme() == "http";
    if let Some(raw) = info_oauth2.map(str::trim).filter(|value| !value.is_empty()) {
        let base = validate_https_url(raw, allow_loopback_http)?;
        return Ok(oauth2_from_base(&base));
    }
    Ok(oauth2_from_csc_base(csc_base))
}

fn oauth2_from_base(base: &Url) -> OAuth2Endpoints {
    let path = base.path().trim_end_matches('/');
    let (authorize_path, token_path) = if path.ends_with("/oauth2") {
        (format!("{path}/authorize"), format!("{path}/token"))
    } else {
        (
            format!("{path}/oauth2/authorize"),
            format!("{path}/oauth2/token"),
        )
    };
    let mut authorize = base.clone();
    authorize.set_path(&authorize_path);
    let mut token = base.clone();
    token.set_path(&token_path);
    OAuth2Endpoints { authorize, token }
}

fn oauth2_from_csc_base(csc_base: &Url) -> OAuth2Endpoints {
    let path = csc_base.path().trim_end_matches('/');
    let mut authorize = csc_base.clone();
    authorize.set_path(&format!("{path}/oauth2/authorize"));
    let mut token = csc_base.clone();
    token.set_path(&format!("{path}/oauth2/token"));
    OAuth2Endpoints { authorize, token }
}

/// Validate an HTTPS URL that is used as an endpoint or issuer identifier.
///
/// Userinfo, query strings, fragments, empty hosts and non-HTTPS schemes are
/// refused. Loopback HTTP follows the same strict 127.0.0.1 or ::1 rule as
/// [`normalize_csc_base`].
pub fn validate_https_url(raw: &str, allow_loopback_http: bool) -> Result<Url, CscError> {
    validate_base(raw, allow_loopback_http)
}

fn validate_base(raw: &str, allow_loopback_http: bool) -> Result<Url, CscError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CscError::new(CscErrorKind::InvalidUrl, "URL is empty"));
    }
    let url = Url::parse(trimmed)
        .map_err(|_| CscError::new(CscErrorKind::InvalidUrl, "URL could not be parsed"))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(CscError::new(
            CscErrorKind::InvalidUrl,
            "URL must not contain credentials",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(CscError::new(
            CscErrorKind::InvalidUrl,
            "URL must not contain a query or fragment",
        ));
    }
    let host = url
        .host()
        .ok_or_else(|| CscError::new(CscErrorKind::InvalidUrl, "URL must have a host"))?;
    if let Host::Domain(name) = &host
        && name.is_empty()
    {
        return Err(CscError::new(
            CscErrorKind::InvalidUrl,
            "URL must have a host",
        ));
    }
    match url.scheme() {
        "https" => {}
        "http" if allow_loopback_http && is_loopback_host(&host) => {}
        _ => {
            return Err(CscError::new(
                CscErrorKind::InsecureTransport,
                "URL must use HTTPS; plain HTTP is only allowed for explicit loopback endpoints",
            ));
        }
    }
    Ok(url)
}

fn is_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(address) => *address == Ipv4Addr::LOCALHOST,
        Host::Ipv6(address) => *address == Ipv6Addr::LOCALHOST,
        Host::Domain(_) => false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_localhost_name(name: &str) -> bool {
    let lowered = name.trim_end_matches('.').to_ascii_lowercase();
    lowered == "localhost" || lowered.ends_with(".localhost")
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_forbidden_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(address) => is_forbidden_ipv4(address),
        std::net::IpAddr::V6(address) => is_forbidden_ipv6(address),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn is_forbidden_ipv4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_multicast()
        || octets == [255, 255, 255, 255]
        || octets[0] == 0
        || (octets[0] == 100 && (octets[1] & 0xc0) == 64)
        || (octets[0] == 198 && (octets[1] & 0xfe) == 18)
}

#[cfg(not(target_arch = "wasm32"))]
fn is_forbidden_ipv6(ip: Ipv6Addr) -> bool {
    if let Some(address) = ip.to_ipv4() {
        return is_forbidden_ipv4(address);
    }
    ip.is_unspecified()
        || ip.is_loopback()
        || ip.is_unique_local()
        || ip.is_unicast_link_local()
        || ip.is_multicast()
}
