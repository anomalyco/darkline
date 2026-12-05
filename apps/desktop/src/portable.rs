//! The Windows app is one executable: the setup installs it and it's the portable download.
//!
//! DXC (`dxcompiler.dll`, Microsoft's, which DX12 compiles the GPU's shaders with) travels inside
//! it, compressed by build.rs. The first launch of a build unpacks it into the cache folder, in a
//! folder named after its SHA-256, once it matches the SHA-256 build.rs took and carries
//! Microsoft's Authenticode signature. Rune is then given its full path (`rune::set_dxc_path`), so
//! Windows never searches for it. Later launches find it there at its length. A build with
//! another DXC unpacks and checks that one in its own folder, and removes the old one.
//!
//! A file named `portable` (or `portable.txt`) beside the executable makes it the portable app
//! ([`on`]): settings, caches and logs in `<Name> Data` beside it, for a USB stick, nothing
//! written to the registry and no files associated (`default_app`). Without one it's the app the
//! setup installed, or a copy that keeps its folders where that one does.

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

include!(concat!(env!("OUT_DIR"), "/dxc.rs"));
static DXC: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/dxcompiler.dll.zst"));

/// Beside the executable, these keep its folders beside it.
const MARKERS: [&str; 2] = ["portable", "portable.txt"];

/// The executable's folder when a marker is there: the portable app.
fn marked() -> Option<&'static Path> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
        MARKERS.iter().any(|m| dir.join(m).is_file()).then_some(dir)
    })
    .as_deref()
}

/// Whether this is the portable app (a marker beside the executable).
pub fn on() -> bool {
    marked().is_some()
}

/// The portable app's folders beside it: Rune's root (`RUNE_DIRS_ROOT`), which Rune, the logs and
/// the caches all honour. First thing in `main`, before anything reads a folder; a root already
/// set (a test's, a scratch run's) is kept.
#[allow(unsafe_code)]
pub fn dirs() {
    if std::env::var_os(rune::dirs::ROOT_ENV).is_some() {
        return;
    }
    if let Some(dir) = marked() {
        // SAFETY: the first thing `main` does, before it starts any thread that reads the
        // environment.
        unsafe { std::env::set_var(rune::dirs::ROOT_ENV, dir.join(format!("{} Data", crate::brand::NAME))) };
    }
}

/// DXC unpacked (or found unpacked) and named to Rune: before the GPU starts
/// (`rune::prewarm_gpu`). Without it DX12 compiles with FXC, as a copy without DXC does.
pub fn dxc() {
    // A build without the SDK's DXC (build.rs) carries none.
    if DXC_LEN == 0 {
        return;
    }
    let started = std::time::Instant::now();
    match unpacked() {
        Ok((dll, fresh)) => {
            rune::set_dxc_path(&dll);
            let what = if fresh { "unpacked and checked" } else { "found" };
            tracing::info!("DXC {what} in {:.1} ms: {}", started.elapsed().as_secs_f64() * 1e3, dll.display());
        }
        Err(why) => tracing::warn!("DXC isn't unpacked, so shaders compile with FXC: {why}"),
    }
}

/// The unpacked DXC, and whether this launch unpacked it.
fn unpacked() -> Result<(PathBuf, bool), String> {
    let root = crate::app::app_dirs().ok_or("no cache folder")?.cache().join("dxc");
    let name: String = DXC_SHA256[..8].iter().map(|b| format!("{b:02x}")).collect();
    let dir = root.join(&name);
    let dll = dir.join("dxcompiler.dll");
    let ready = |p: &Path| std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() == DXC_LEN);
    if ready(&dll) {
        return Ok((dll, false));
    }
    let bytes = zstd::stream::decode_all(DXC).map_err(|e| format!("unpacking: {e}"))?;
    if bytes.len() as u64 != DXC_LEN || Sha256::digest(&bytes)[..] != DXC_SHA256[..] {
        return Err("the DXC inside the executable is damaged".into());
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    // Another copy starting at once writes its own.
    let part = dir.join(format!("dxcompiler.dll.{}.part", std::process::id()));
    let placed = std::fs::write(&part, &bytes)
        .map_err(|e| format!("{}: {e}", part.display()))
        .and_then(|()| signed_by(&part, "Microsoft Corporation"))
        .and_then(|()| std::fs::rename(&part, &dll).map_err(|e| format!("{}: {e}", dll.display())));
    let _ = std::fs::remove_file(&part);
    // A copy that started at once may have placed it first (and be using it).
    if let Err(why) = placed
        && !ready(&dll)
    {
        return Err(why);
    }
    // Earlier builds' DXC, unless a copy of one still runs.
    for old in std::fs::read_dir(&root).into_iter().flatten().flatten() {
        if old.file_name() != name.as_str() {
            let _ = std::fs::remove_dir_all(old.path());
        }
    }
    Ok((dll, true))
}

/// Whether `file` carries a valid Authenticode signature whose signer's organization is `org`: DXC
/// Microsoft's, as scripts/release-windows.sh asked of it at build time, and an update's setup
/// Anomaly's (`updater/windows.rs`). Offline: no revocation check, nothing fetched.
#[allow(unsafe_code)]
pub fn signed_by(file: &Path, org: &str) -> Result<(), String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Security::Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_ORGANIZATION_NAME};
    use windows::Win32::Security::WinTrust::*;
    use windows::core::{HSTRING, PCWSTR};
    let path = HSTRING::from(file.as_os_str());
    let mut info = WINTRUST_FILE_INFO { cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32, pcwszFilePath: PCWSTR(path.as_ptr()), ..Default::default() };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_NONE,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_CACHE_ONLY_URL_RETRIEVAL,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    let mut name = [0u16; 128];
    // SAFETY: `data`, `info` and `path` outlive both calls; the first opens the state, the second
    // closes it, and the signer's certificate is read between them, while the state holds it.
    let status = unsafe {
        let status = WinVerifyTrust(HWND::default(), &mut action, (&raw mut data).cast());
        if status == 0 {
            let signer = WTHelperGetProvSignerFromChain(WTHelperProvDataFromStateData(data.hWVTStateData), 0, false, 0);
            if let Some(cert) = signer.as_ref().and_then(|s| s.pasCertChain.as_ref()) {
                CertGetNameStringW(cert.pCert, CERT_NAME_ATTR_TYPE, 0, Some(szOID_ORGANIZATION_NAME.as_ptr().cast()), Some(&mut name));
            }
        }
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        WinVerifyTrust(HWND::default(), &mut action, (&raw mut data).cast());
        status
    };
    let signer = String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap_or(0)]);
    match status {
        0 if signer == org => Ok(()),
        0 => Err(format!("signed by {signer:?}, not {org:?}")),
        status => Err(format!("no valid signature ({:#x})", status as u32)),
    }
}
