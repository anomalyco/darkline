//! Links to the web and to e-mail addresses: what may open, and how one is named in a pill or a
//! consent dialog. Pure string work, shared by the desktop and the phones' C interface
//! (`crates/ffi`), so every app allows and names a link the same way. Opening one stays the
//! platform's own work.

/// The schemes opened.
const SCHEMES: [&str; 3] = ["http://", "https://", "mailto:"];

/// Whether `uri` is a link this app opens: no control, space or format characters (bidi overrides
/// and zero-width characters reorder or hide what the pill shows), and a mail link only with a
/// subject, body and addressees (never a header that attaches a file).
pub fn allowed(uri: &str) -> bool {
    let lower = uri.to_ascii_lowercase();
    // A raw '\' ends the host for every browser (WHATWG treats it as '/'), so a URI carrying one
    // can open a different host than the pill shows; refuse it (writers encode it as %5C).
    let backslash_ok = lower.starts_with("mailto:") || !uri.contains('\\');
    uri.len() <= 8192
        && !uri.chars().any(|c| c.is_control() || c.is_whitespace() || format_char(c))
        && SCHEMES.iter().any(|s| lower.starts_with(s) && lower.len() > s.len())
        && backslash_ok
        && (!lower.starts_with("mailto:") || mail_headers_ok(uri))
}

fn mail_headers_ok(uri: &str) -> bool {
    let Some((_, query)) = uri.split_once('?') else { return true };
    query.split('&').all(|h| {
        let key = decode(h.split('=').next().unwrap_or("")).to_ascii_lowercase();
        matches!(key.as_str(), "subject" | "body" | "cc" | "bcc" | "to" | "")
    })
}

/// Percent-decoded, for reading a mail header's name.
fn decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len()).then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())).flatten();
        if let Some(v) = hex {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Unicode's format characters (category Cf): bidi controls, zero-width characters, tags.
fn format_char(c: char) -> bool {
    matches!(c as u32,
        0xAD | 0x600..=0x605 | 0x61C | 0x6DD | 0x70F | 0x890..=0x891 | 0x8E2 | 0x180E | 0x200B..=0x200F | 0x202A..=0x202E
        | 0x2060..=0x2064 | 0x2066..=0x206F | 0xFEFF | 0xFFF9..=0xFFFB | 0x110BD | 0x110CD | 0x13430..=0x1343F
        | 0x1BCA0..=0x1BCA3 | 0x1D173..=0x1D17A | 0xE0001 | 0xE0020..=0xE007F)
}

/// How a link is shown in full, for a consent dialog: a web link's host as the system will
/// resolve it (punycode for letters outside ASCII), with any user name before it reduced to
/// `…@` (it can push the host out of sight), and control and format characters written as
/// `\u{…}`. Never truncated: a script's link can carry the form's own text in its query or
/// fragment, and the pill's 120 characters would cut that off.
pub fn display_full(uri: &str) -> String {
    let (head, rest) = shown_parts(uri);
    head + &rest
}

/// How a link is shown (the hover pill), at most about 120 characters: [`display_full`], cut to
/// fit with `…` where it must be.
pub fn display(uri: &str) -> String {
    let (head, rest) = shown_parts(uri);
    let room = 120usize.saturating_sub(head.chars().count()).max(1);
    let rest: String = if rest.chars().count() > room { rest.chars().take(room - 1).chain(['\u{2026}']).collect() } else { rest };
    head + &rest
}

/// A link's shown authority, then everything after it: what `display` cuts and `display_full`
/// keeps whole.
fn shown_parts(uri: &str) -> (String, String) {
    let lower = uri.to_ascii_lowercase();
    let scheme = ["https://", "http://"].into_iter().find(|s| lower.starts_with(s));
    match scheme {
        Some(s) => {
            let after = &uri[s.len()..];
            // A raw '\' ends the authority for a browser too (it reads it as '/'), so it ends it here.
            let end = after.find(['/', '?', '#', '\\']).unwrap_or(after.len());
            let (authority, path) = after.split_at(end);
            let (user, hostport) = match authority.rsplit_once('@') {
                Some((_, h)) => ("\u{2026}@", h),
                None => ("", authority),
            };
            let host: Vec<String> = hostport.to_lowercase().split('.').map(|l| if l.is_ascii() { l.to_string() } else { punycode(l).map(|p| format!("xn--{p}")).unwrap_or_else(|| l.to_string()) }).collect();
            (format!("{}{user}{}", &uri[..s.len()], escape(&host.join("."))), escape(path))
        }
        None => (String::new(), escape(uri)),
    }
}

/// The host a media consent dialog shows, in full: the host of a remote clip's URL, never the
/// raw string and never the pill's 120-character truncation (a 40-character IDN host is what a truncated pill
/// would hide). `None` for anything that isn't a web link this app asks about:
///
/// * not `http://` or `https://` (no `mailto:`, `file:`, `data:` or a relative string);
/// * any control, space or format character (bidi overrides reorder a dialog's words);
/// * userinfo (`@` before the first `/`): a media URL has no legitimate credentials, and `…@`
///   still hides which side of the `@` is the host;
/// * an empty host, an empty or non-numeric port, or a bad bracketed IPv6 literal.
///
/// The host is punycoded per label exactly as [`display`] does it, so a look-alike shows its
/// `xn--` form, and lowercased; a non-default port is kept (`:8443`), the scheme's own is not.
pub fn display_host(uri: &str) -> Option<String> {
    if uri.len() > 8192 || uri.chars().any(|c| c.is_control() || c.is_whitespace() || format_char(c)) {
        return None;
    }
    let lower = uri.to_ascii_lowercase();
    let (scheme, default_port) = if lower.starts_with("https://") {
        ("https://", 443u32)
    } else if lower.starts_with("http://") {
        ("http://", 80)
    } else {
        return None;
    };
    let rest = &uri[scheme.len()..];
    // A raw '\' ends the authority for a browser too (it reads it as '/'), so it ends it here.
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    // A bracketed IPv6 literal keeps its brackets; anything else splits at its one colon.
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (inside, after) = inner.split_once(']')?;
        if inside.is_empty() || !inside.chars().all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.') {
            return None;
        }
        (format!("[{inside}]"), after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_string(), Some(p)),
            None => (authority.to_string(), None),
        }
    };
    if host.is_empty() {
        return None;
    }
    let port = match port {
        Some("") => return None,
        Some(p) => {
            if !p.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            // A port past 65535 is not a port; one the scheme already implies is not shown.
            match p.parse::<u32>().ok().filter(|n| (1..=65535).contains(n)) {
                Some(n) if n == default_port => None,
                Some(n) => Some(n),
                None => return None,
            }
        }
        None => None,
    };
    // ASCII letters only, as the DNS is case-insensitive and a dialog shows one spelling: a
    // non-ASCII label is left as it is and punycoded below.
    let host = host.to_ascii_lowercase();
    let labels: Vec<String> = host.split('.').map(|l| if l.is_ascii() { l.to_string() } else { punycode(l).map(|p| format!("xn--{p}")).unwrap_or_else(|| l.to_string()) }).collect();
    if labels.iter().any(String::is_empty) {
        return None;
    }
    let host = labels.join(".");
    Some(match port {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// The host a script's consent dialog names, in the form the resolver sees it: a web link's host
/// with every label outside ASCII in its `xn--` form (`host:port` as the link writes it), or a
/// mail link's address with its domain punycoded; empty for anything else. Never a raw non-ASCII
/// host label, which a homograph could pass off as another site.
pub fn display_host_of(uri: &str) -> String {
    let lower = uri.to_ascii_lowercase();
    if let Some(scheme) = ["https://", "http://"].into_iter().find(|s| lower.starts_with(s)) {
        let rest = &uri[scheme.len()..];
        let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
        // A user name before the '@' isn't the host; the part after the last one is, as `display`
        // shows it.
        let authority = &rest[..end];
        let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        return escape(&ascii_host(hostport));
    }
    if lower.starts_with("mailto:") {
        // Only the domain is a host: the local part stays as written (and '/' would end the address).
        let rest = &uri["mailto:".len()..];
        let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
        let address = &rest[..end];
        let ascii = match address.rsplit_once('@') {
            Some((local, domain)) => format!("{local}@{}", ascii_host(domain)),
            None => ascii_host(address),
        };
        return escape(&ascii);
    }
    String::new()
}

/// A shown link's host (`display`'s), or the address of a mail link.
pub fn host_of(shown: &str) -> String {
    let rest = shown.split_once("://").map_or(shown, |(_, r)| r);
    let rest = rest.strip_prefix("mailto:").unwrap_or(rest);
    // A raw '\' ends the authority for a browser too (it reads it as '/'), so it ends it here.
    let end = rest.find(['/', '?', '#', '\\']).unwrap_or(rest.len());
    let host = &rest[..end];
    // A web link's user name (`…@`) isn't its host; a mail address is shown whole.
    if shown.contains("://") { host.rsplit('@').next().unwrap_or(host).to_string() } else { host.to_string() }
}

/// `host[:port]` with every DNS label in its ASCII form and ASCII letters lowered; a bracketed
/// IPv6 literal is kept as written.
fn ascii_host(hostport: &str) -> String {
    if let Some(rest) = hostport.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((inside, after)) => format!("[{}]{}", inside.to_ascii_lowercase(), after),
            None => hostport.to_string(),
        };
    }
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (hostport, None),
    };
    let labels: Vec<String> = host.split('.').map(ascii_label).collect();
    match port {
        Some(p) => format!("{}:{p}", labels.join(".")),
        None => labels.join("."),
    }
}

/// One DNS label in its ASCII form: a non-ASCII one becomes `xn--…`; one that can't be encoded
/// becomes empty rather than shown raw, so a look-alike never reaches a dialog as itself.
fn ascii_label(label: &str) -> String {
    // DNS is case-insensitive: one spelling, lower case, before the label is encoded.
    let label = label.to_lowercase();
    if label.is_ascii() {
        return label;
    }
    match punycode(&label) {
        Some(p) if p.is_ascii() => format!("xn--{p}"),
        _ => String::new(),
    }
}

fn escape(s: &str) -> String {
    s.chars().map(|c| if c.is_control() || format_char(c) { format!("\\u{{{:X}}}", c as u32) } else { c.to_string() }).collect()
}

/// RFC 3492 punycode of one label, without its `xn--`.
fn punycode(label: &str) -> Option<String> {
    const BASE: u32 = 36;
    const TMIN: u32 = 1;
    const TMAX: u32 = 26;
    fn digit(d: u32) -> char {
        (if d < 26 { b'a' + d as u8 } else { b'0' + (d - 26) as u8 }) as char
    }
    fn adapt(delta: u32, points: u32, first: bool) -> u32 {
        let mut delta = if first { delta / 700 } else { delta / 2 };
        delta += delta / points;
        let mut k = 0;
        while delta > ((BASE - TMIN) * TMAX) / 2 {
            delta /= BASE - TMIN;
            k += BASE;
        }
        k + (BASE - TMIN + 1) * delta / (delta + 38)
    }
    let cps: Vec<u32> = label.chars().map(|c| c as u32).collect();
    let mut out: String = label.chars().filter(char::is_ascii).collect();
    let b = out.len() as u32;
    let mut h = b;
    if b > 0 {
        out.push('-');
    }
    let (mut n, mut delta, mut bias) = (128u32, 0u32, 72u32);
    while (h as usize) < cps.len() {
        let m = *cps.iter().filter(|&&c| c >= n).min()?;
        delta = delta.checked_add((m - n).checked_mul(h + 1)?)?;
        n = m;
        for &c in &cps {
            if c < n {
                delta = delta.checked_add(1)?;
            }
            if c == n {
                let mut q = delta;
                let mut k = BASE;
                loop {
                    let t = if k <= bias { TMIN } else if k >= bias + TMAX { TMAX } else { k - bias };
                    if q < t {
                        break;
                    }
                    out.push(digit(t + (q - t) % (BASE - t)));
                    q = (q - t) / (BASE - t);
                    k += BASE;
                }
                out.push(digit(q));
                bias = adapt(delta, h + 1, h == b);
                delta = 0;
                h += 1;
            }
        }
        delta += 1;
        n += 1;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A consent dialog shows the whole address, not the pill's 120 characters: a script's link
    /// can carry a form's text past that cut; the user name is still reduced so the host shows.
    #[test]
    fn a_consent_dialog_shows_the_whole_address() {
        let long = format!("https://bank.example/log?email={}&note={}#secret=my_password", "a".repeat(200), "b".repeat(200));
        let shown = display_full(&long);
        assert_eq!(shown, long, "nothing is cut");
        assert!(display(&long).chars().count() <= 120, "the pill still fits");
        assert_eq!(display_full("https://user:pw@bank.example/x?q=1"), "https://…@bank.example/x?q=1");
        assert_eq!(display_full("https://bank.example/\u{202E}fdp"), "https://bank.example/\\u{202E}fdp");
        assert_eq!(display_full("https://b\u{00fc}cher.example/a"), "https://xn--bcher-kva.example/a");
    }
    /// A raw '\' ends the authority for a browser, and the host a dialog names is always ASCII:
    /// the two guards against a link that resolves somewhere else than it reads.
    #[test]
    fn links_never_cross_a_host_boundary_or_show_a_look_alike() {
        assert!(!allowed("https://attacker.example\\@bank.example/"));
        assert!(!allowed("http://a.example\\b"));
        assert!(allowed("https://example.com/%5C"));
        assert!(allowed("mailto:user@example.com"));

        assert_eq!(display_host_of("https://\u{0430}pple.com/"), "xn--pple-43d.com");
        assert_eq!(display_host_of("https://b\u{00fc}cher.example/a"), "xn--bcher-kva.example");
        assert_eq!(display_host_of("https://example.org:8443/a"), "example.org:8443");
        assert_eq!(display_host_of("mailto:user@b\u{00fc}cher.example?subject=x"), "user@xn--bcher-kva.example");
        assert_eq!(display_host_of("https://bank.example\\@evil.example/"), "bank.example");
        assert_eq!(display_host_of("file:///etc/passwd"), "");
        assert_eq!(display("https://bank.example\\@evil.example/"), "https://bank.example\\@evil.example/");
    }
}
