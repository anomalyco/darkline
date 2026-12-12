//! Google Drive's Open with and New for the browser build: Drive opens the app's page with a
//! `?state=` of JSON naming the files to open or the folder a new one goes in
//! (developers.google.com/workspace/drive/api/guides/integrate-open). This file reads it; `web`
//! signs in, fetches and saves through assets/web/drive.js. A visit without `state` never loads
//! that module, nor anything from Google.
//!
//! The IDs Drive sends go into the request paths drive.js builds, so only Drive's own alphabet
//! gets through: a launch carrying anything else (a `/`, a `?`, `..`) is ignored whole.

use serde::Deserialize;
use std::collections::HashMap;

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::*;

/// A file Drive asked to open, and its `X-Goog-Drive-Resource-Keys` value ("" without one).
#[derive(Clone, Debug, PartialEq)]
pub struct File {
    pub id: String,
    pub keys: String,
}

/// What Drive asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Launch {
    /// Open with: these files. `exported` when they're Google Docs, Sheets or Slides
    /// (`exportIds`), which come as Drive's PDF of them and can't be saved back.
    Open { files: Vec<File>, exported: bool, user: Option<String> },
    /// New: a PDF whose first save goes into `folder` (Drive's root without one).
    Create { folder: Option<String>, keys: String, user: Option<String> },
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    action: String,
    #[serde(default)]
    ids: Vec<String>,
    #[serde(default)]
    export_ids: Vec<String>,
    #[serde(default)]
    resource_keys: HashMap<String, String>,
    folder_id: Option<String>,
    folder_resource_key: Option<String>,
    user_id: Option<String>,
}

/// More files than one launch opens: Drive sends as many as were selected.
const MOST: usize = 20;

/// The launch in a page address's query (`location.search`), or None: no `state`, or one that
/// isn't Drive's or carries an ID outside Drive's alphabet.
pub fn launch(query: &str) -> Option<Launch> {
    let raw = query.trim_start_matches('?').split('&').find_map(|pair| pair.strip_prefix("state="))?;
    let state: State = serde_json::from_str(&decode(raw)?).ok()?;
    // Drive sends "" for an absent resource key or user ID.
    let key = |id: &str, key: Option<&String>| key.filter(|k| !k.is_empty()).map_or(Some(String::new()), |k| valid(k).then(|| keys(id, k)));
    let user = match state.user_id.filter(|u| !u.is_empty()) {
        Some(u) if !valid(&u) => return None,
        u => u,
    };
    match state.action.as_str() {
        "open" => {
            let exported = state.ids.is_empty();
            let ids = if exported { state.export_ids } else { state.ids };
            if ids.is_empty() || ids.len() > MOST || !ids.iter().all(|id| valid(id)) {
                return None;
            }
            let files = ids.into_iter().map(|id| Some(File { keys: key(&id, state.resource_keys.get(&id))?, id })).collect::<Option<Vec<_>>>()?;
            Some(Launch::Open { files, exported, user })
        }
        "create" => {
            let folder = state.folder_id.filter(|f| !f.is_empty());
            if folder.as_deref().is_some_and(|f| !valid(f)) {
                return None;
            }
            let keys = match &folder {
                Some(f) => key(f, state.folder_resource_key.as_ref())?,
                None => String::new(),
            };
            Some(Launch::Create { folder, keys, user })
        }
        _ => None,
    }
}

/// Drive's IDs, resource keys and user IDs: letters, digits, `-` and `_`.
fn valid(id: &str) -> bool {
    (1..=200).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The `X-Goog-Drive-Resource-Keys` header's value for one file: `id/key`.
fn keys(id: &str, key: &str) -> String {
    format!("{id}/{key}")
}

/// A query value, `+` and `%XX` decoded; None when it isn't UTF-8 or a `%` isn't followed by two
/// hex digits.
fn decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 2;
            }
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8(out).ok()
}

/// A Drive file's name as the page holds it: one path segment (Drive allows `/` in names), and a
/// PDF's extension, which a Google Docs file's export and many uploads lack.
pub fn file_name(name: &str, untitled: &str) -> String {
    let name: String = name.trim().chars().map(|c| if matches!(c, '/' | '\\') || c.is_control() { '_' } else { c }).take(200).collect();
    let name = if name.is_empty() || name.chars().all(|c| c == '.') { untitled.to_string() } else { name };
    if name.to_ascii_lowercase().ends_with(".pdf") { name } else { format!("{name}.pdf") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn q(json: &str) -> String {
        let enc: String = json.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
        format!("?foo=1&state={enc}")
    }

    // Security: Drive's IDs end up in the paths drive.js requests (`files/{id}`), so a launch
    // whose ID could reach another path or query is dropped whole, never half-opened.
    #[test]
    fn launch_takes_drive_ids_only() {
        let open = launch(&q(r#"{"ids":["1aB-_9"],"resourceKeys":{"1aB-_9":"0-key"},"action":"open","userId":"1047"}"#));
        assert_eq!(open, Some(Launch::Open { files: vec![File { id: "1aB-_9".into(), keys: "1aB-_9/0-key".into() }], exported: false, user: Some("1047".into()) }));
        let export = launch(&q(r#"{"exportIds":["doc1"],"action":"open"}"#));
        assert_eq!(export, Some(Launch::Open { files: vec![File { id: "doc1".into(), keys: String::new() }], exported: true, user: None }));
        let create = launch(&q(r#"{"action":"create","folderId":"F0","folderResourceKey":"k1","userId":"7"}"#));
        assert_eq!(create, Some(Launch::Create { folder: Some("F0".into()), keys: "F0/k1".into(), user: Some("7".into()) }));
        // A form-encoded space and Drive's own unencoded braces read as well.
        assert!(launch(r#"?state={"ids":["a"],+"action":"open"}"#).is_some());
        for bad in [
            r#"{"ids":["../about"],"action":"open"}"#,
            r#"{"ids":["a/b"],"action":"open"}"#,
            r#"{"ids":["a?alt=media"],"action":"open"}"#,
            r#"{"ids":["a%2Fb"],"action":"open"}"#,
            r#"{"ids":["ok","a b"],"action":"open"}"#,
            r#"{"ids":["a"],"resourceKeys":{"a":"k/x"},"action":"open"}"#,
            r#"{"ids":["a"],"action":"open","userId":"me@x"}"#,
            r#"{"action":"create","folderId":"../x"}"#,
            r#"{"ids":[],"action":"open"}"#,
            r#"{"ids":["a"],"action":"delete"}"#,
            r#"{"ids":"a","action":"open"}"#,
            "not json",
        ] {
            assert_eq!(launch(&q(bad)), None, "{bad}");
        }
        assert_eq!(launch("?state=%7"), None);
        assert_eq!(launch("?state="), None);
        assert_eq!(launch(""), None);
        assert_eq!(launch("?mystate=x"), None);
        assert_eq!(file_name("a/b\\c", "Untitled"), "a_b_c.pdf");
        assert_eq!(file_name("..", "Untitled"), "Untitled.pdf");
        assert_eq!(file_name("Report.PDF", "Untitled"), "Report.PDF");
    }

    #[test]
    fn launch_treats_empty_optional_fields_as_absent() {
        let create = launch(&q(r#"{"folderId":"0AOQzknA6mU_kUk9PVA","action":"create","userId":"106296966895611529293","folderResourceKey":""}"#));
        assert_eq!(
            create,
            Some(Launch::Create {
                folder: Some("0AOQzknA6mU_kUk9PVA".into()),
                keys: String::new(),
                user: Some("106296966895611529293".into()),
            })
        );
        let open = launch(&q(r#"{"ids":["1aB-_9"],"resourceKeys":{"1aB-_9":""},"action":"open","userId":""}"#));
        assert_eq!(
            open,
            Some(Launch::Open {
                files: vec![File { id: "1aB-_9".into(), keys: String::new() }],
                exported: false,
                user: None,
            })
        );
        for bad in [
            r#"{"folderId":"0AOQzknA6mU_kUk9PVA","action":"create","folderResourceKey":"../bad"}"#,
            r#"{"ids":["1aB-_9"],"resourceKeys":{"1aB-_9":"../bad"},"action":"open"}"#,
            r#"{"ids":["1aB-_9"],"action":"open","userId":"../bad"}"#,
        ] {
            assert_eq!(launch(&q(bad)), None, "{bad}");
        }
    }
}
