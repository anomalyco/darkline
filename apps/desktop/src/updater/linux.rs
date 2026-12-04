//! Linux: the install the installer receipts updates itself. `install.sh` puts the app and its CLI
//! in a folder of the person's (`~/.local/bin` by default) and writes `install.json` in the app's
//! data folder (`$XDG_DATA_HOME/<id>/install.json`) naming that folder: Hex's receipt, there
//! beside Hex's own versions folder, here beside the folder `install.sh` chose. Only a receipted
//! install running from that folder, which this user owns and no one else can write, replaces
//! itself; a package's, an AppImage, or a copy put there by hand links to the download.
//!
//! Linux has no OS code signature, and the release's executables carry no signature of their own
//! (Hex's do, `<target>-sig`): what's signed is the release's `SHA256SUMS`, by the release key
//! `install.sh` checks too (`.github/release/signing.pub`, published beside the CLI). So before
//! the tarball is fetched, `SHA256SUMS` must carry that key's ed25519 signature and name the
//! tarball, for this version and platform, with the manifest's SHA-256. Staged, it waits unpacked
//! beside the download; installing (at a quit, or Restart to update) renames its executables over
//! the installed ones, the app last, and Restart to update starts it once this process has gone.

use std::fs;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Fetch, Method, Why, protocol::Target};

#[cfg(target_arch = "x86_64")]
pub const TARGET: &str = "linux-x64";
#[cfg(not(target_arch = "x86_64"))]
pub const TARGET: &str = "linux-arm64";

/// None: Download update opens the website, whose page has the packages (`.deb`, `.rpm`,
/// AppImage) this install may have come from.
pub fn download_target() -> Option<&'static str> {
    None
}

/// The release key, as `install.sh` carries it (`render-install.sh`).
const SIGNING_PEM: &str = include_str!("../../../../.github/release/signing.pub");

/// An unpacked, verified release: its folder, the install's folder and the app's name there.
#[derive(Clone, Debug)]
pub struct Staged {
    unpacked: PathBuf,
    root: PathBuf,
    app: std::ffi::OsString,
}

#[cfg(test)]
impl Staged {
    pub fn dummy() -> Self {
        Self { unpacked: PathBuf::new(), root: PathBuf::new(), app: Default::default() }
    }
}

/// The folder the installer's receipt names, when this executable runs from it, this user owns
/// it and no one else can write it: not the world, and its group only when that's this user's
/// own (the private group Debian and Ubuntu give each user, whose umask 002 leaves folders
/// group-writable).
fn install_root() -> Option<PathBuf> {
    #[derive(serde::Deserialize)]
    struct Receipt {
        app: String,
        artifact: String,
        channel: String,
        method: String,
        root: PathBuf,
    }
    #[allow(unsafe_code)]
    // SAFETY: geteuid and getegid have no preconditions.
    let (user, group) = unsafe { (libc::geteuid(), libc::getegid()) };
    if user == 0 {
        return None;
    }
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    let data = crate::app::app_dirs()?.data().to_path_buf();
    let receipt: Receipt = serde_json::from_slice(&fs::read(data.join("install.json")).ok()?).ok()?;
    let root = receipt.root.canonicalize().ok()?;
    let owned = |p: &Path| fs::metadata(p).is_ok_and(|m| m.uid() == user && m.mode() & 0o002 == 0 && (m.mode() & 0o020 == 0 || m.gid() == group));
    (receipt.app == super::app()
        && receipt.artifact == super::ARTIFACT
        && receipt.method == "direct"
        && super::CHANNELS.contains(&receipt.channel.as_str())
        && exe.parent() == Some(root.as_path())
        && owned(&root)
        && owned(&exe))
    .then_some(root)
}

pub fn method() -> Method {
    if install_root().is_some() { Method::Direct } else { Method::DownloadOnly(Why::NotInstalled) }
}

pub fn updates_disabled_by_policy() -> bool {
    false
}

pub fn finish_on_launch() {}

/// The release key's 32 bytes: the end of the PEM's DER (an Ed25519 SubjectPublicKeyInfo).
fn public_key() -> Option<[u8; 32]> {
    let body: String = SIGNING_PEM.lines().filter(|l| !l.starts_with("-----")).collect::<String>().split_whitespace().collect();
    let der = base64(&body)?;
    (der.len() == 44).then(|| der[12..].try_into().ok()).flatten()
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut bits, mut n) = (0u32, 0);
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        bits = bits << 6 | u32::from(v);
        n += 6;
        if n >= 8 {
            n -= 8;
            out.push((bits >> n) as u8);
        }
    }
    Some(out)
}

/// Whether `signature` is the release key's (`key`) over `sums`, and `sums` lists `name` with
/// `sha256`.
fn signed(key: &[u8; 32], sums: &[u8], signature: &[u8], name: &str, sha256: &str) -> Result<(), String> {
    use ed25519_dalek::{Signature, VerifyingKey};
    let signature = Signature::from_slice(signature).map_err(|_| "the release's signature is malformed")?;
    VerifyingKey::from_bytes(key).map_err(|_| "the release key is invalid")?.verify_strict(sums, &signature).map_err(|_| "the release's SHA256SUMS isn't signed by the release key")?;
    let listed = String::from_utf8_lossy(sums).lines().any(|l| l.split_once(char::is_whitespace).is_some_and(|(hash, file)| hash == sha256 && file.trim_start().trim_start_matches('*') == name));
    if !listed {
        return Err(format!("the release's SHA256SUMS doesn't list {name} with the manifest's SHA-256"));
    }
    Ok(())
}

/// Before the tarball is fetched: the release's signed SHA256SUMS (the CLI's manifest, the same
/// release, publishes it) names it, for this version and platform, with the manifest's SHA-256.
pub fn check_signed(fetch: &Fetch, url: &str, target: &Target, version: &str) -> Result<(), String> {
    let name = url.rsplit('/').next().unwrap_or_default();
    if !name.ends_with(&format!("-{version}-{TARGET}.tar.gz")) {
        return Err(format!("the update {name} isn't the {TARGET} tarball of {version}"));
    }
    let (cli_url, cli) = fetch.manifest("cli")?;
    // The CLI is published just after the app: until then its checksums aren't there.
    if cli.release.version != version {
        return Err(format!("the checksums of {version} aren't published yet"));
    }
    let sums = cli.release.target("sha256sums").ok_or("the release has no SHA256SUMS")?;
    let sig = cli.release.target("sha256sums-sig").filter(|t| t.size == 64).ok_or("the release's SHA256SUMS isn't signed")?;
    let sums = fs::read(fetch.file(&cli_url, sums)?).map_err(|e| e.to_string())?;
    let sig = fs::read(fetch.file(&cli_url, sig)?).map_err(|e| e.to_string())?;
    signed(&public_key().ok_or("the release key doesn't read")?, &sums, &sig, name, &target.sha256)
}

/// Unpacks the tarball beside it, to install at a quit or Restart to update.
pub fn stage(archive: &Path, _version: &str) -> Result<Staged, String> {
    let root = install_root().ok_or("this install's receipt no longer matches it")?;
    let app = std::env::current_exe().ok().and_then(|p| p.file_name().map(ToOwned::to_owned)).ok_or("the app has no name")?;
    let unpacked = archive.with_file_name("unpacked");
    let _ = fs::remove_dir_all(&unpacked);
    fs::create_dir(&unpacked).map_err(|e| e.to_string())?;
    let status = Command::new("tar").arg("-xzf").arg(archive).arg("-C").arg(&unpacked).stdin(Stdio::null()).status().map_err(|e| format!("can't run tar: {e}"))?;
    if !status.success() || !unpacked.join(&app).is_file() {
        let _ = fs::remove_dir_all(&unpacked);
        return Err(format!("can't unpack the update ({status}), or it has no {}", app.to_string_lossy()));
    }
    Ok(Staged { unpacked, root, app })
}

/// Renames the release's executables over the installed ones, the app last, so a failure leaves
/// the app that was running.
fn activate(staged: &Staged) -> Result<(), String> {
    let mut files: Vec<_> = fs::read_dir(&staged.unpacked)
        .map_err(|e| e.to_string())?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()) && e.metadata().is_ok_and(|m| m.mode() & 0o111 != 0))
        .map(|e| e.file_name())
        .collect();
    files.sort_by_key(|f| *f == staged.app);
    for name in files {
        let partial = staged.root.join(format!(".{}.partial", name.to_string_lossy()));
        let _ = fs::remove_file(&partial);
        let copied = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&partial)
            .and_then(|mut to| std::io::copy(&mut fs::File::open(staged.unpacked.join(&name))?, &mut to).and_then(|_| to.sync_all()))
            .and_then(|()| fs::rename(&partial, staged.root.join(&name)));
        if let Err(e) = copied {
            let _ = fs::remove_file(&partial);
            return Err(format!("can't install {}: {e}", name.to_string_lossy()));
        }
    }
    fs::File::open(&staged.root).and_then(|d| d.sync_all()).map_err(|e| e.to_string())
}

/// Unpacked beside the download, which the next check prunes.
pub fn remove_superseded(_: &Staged) {}
pub fn discard(_: &Staged) {}

/// At quit: installs the update, and with `relaunch` starts it once this process has gone.
pub fn install(staged: &Staged, relaunch: bool) -> Result<(), String> {
    activate(staged)?;
    if !relaunch {
        return Ok(());
    }
    use std::os::unix::process::CommandExt;
    Command::new("/bin/sh")
        .args(["-c", "while kill -0 \"$READER_PID\" 2>/dev/null; do sleep 0.2; done; exec \"$READER_APP\""])
        .env("READER_PID", std::process::id().to_string())
        .env("READER_APP", staged.root.join(&staged.app))
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(drop)
        .map_err(|e| format!("can't start the updated app: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The tarball installs only when SHA256SUMS carries the release key's signature and lists it
    /// with the manifest's SHA-256 (a security check: the manifest isn't signed).
    #[test]
    fn checksums_must_be_signed_by_the_release_key_and_name_the_tarball() {
        use ed25519_dalek::{Signer, SigningKey};
        assert!(public_key().is_some(), "signing.pub reads");
        let key = SigningKey::from_bytes(&[7; 32]);
        let public = key.verifying_key().to_bytes();
        let (sha, name) = ("a".repeat(64), "app-1-linux-x64.tar.gz");
        let sums = format!("{}  other.tar.gz\n{sha}  {name}\n", "b".repeat(64));
        let sig = key.sign(sums.as_bytes()).to_bytes();
        assert!(signed(&public, sums.as_bytes(), &sig, name, &sha).is_ok());
        assert!(signed(&public, sums.as_bytes(), &sig, name, &"b".repeat(64)).is_err());
        assert!(signed(&public, sums.as_bytes(), &sig, "other.tar.gz", &sha).is_err());
        assert!(signed(&public_key().unwrap(), sums.as_bytes(), &sig, name, &sha).is_err());
        assert!(signed(&public, format!("{sums} ").as_bytes(), &sig, name, &sha).is_err());
        assert!(signed(&public, sums.as_bytes(), &sig[..63], name, &sha).is_err());
    }
}
