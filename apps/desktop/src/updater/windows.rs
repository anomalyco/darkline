//! Windows: no update installs itself yet. The app would run the release's installer, and an
//! installer it runs must carry Anomaly's Authenticode signature (Hex checks its signer, Azure
//! Artifact Signing's "Anomaly Innovations, Inc"), but Windows builds aren't signed until the
//! Release workflow's `AZURE_SIGNING_ENABLED` is on. Until then an update links to the installer
//! (or the portable app, for the portable copy) for the person to download and run.
//! Administrators turn checks off with the `DisableUpdates` policy value.

use std::path::Path;

use super::{Fetch, Method, Why, protocol::Target};

/// The desktop artifact publishes no bare executable for Windows, only the installer and the
/// portable app (`release-service.sh`): the installer's target stands for this build, which is
/// identified by its version anyway.
#[cfg(target_arch = "aarch64")]
pub const TARGET: &str = "windows-arm64-setup";
#[cfg(not(target_arch = "aarch64"))]
pub const TARGET: &str = "windows-x64-setup";

pub fn download_target() -> Option<&'static str> {
    let arm = cfg!(target_arch = "aarch64");
    Some(match (crate::portable::on(), arm) {
        (true, true) => "windows-arm64-portable",
        (true, false) => "windows-x64-portable",
        (false, true) => "windows-arm64-setup",
        (false, false) => "windows-x64-setup",
    })
}

#[derive(Clone, Debug)]
pub struct Staged;

#[cfg(test)]
impl Staged {
    pub fn dummy() -> Self {
        Self
    }
}

pub fn method() -> Method {
    Method::DownloadOnly(Why::Unsigned)
}

/// `HKLM` (or `HKCU`) `\SOFTWARE\Policies\Anomaly\<name>`, value `DisableUpdates`.
pub fn updates_disabled_by_policy() -> bool {
    let key = format!(r"SOFTWARE\Policies\Anomaly\{}", crate::brand::NAME);
    [windows_registry::LOCAL_MACHINE, windows_registry::CURRENT_USER].into_iter().any(|hive| hive.open(&key).and_then(|k| k.get_u32("DisableUpdates")).is_ok_and(|v| v != 0))
}

pub fn finish_on_launch() {}

pub fn check_signed(_: &Fetch, _url: &str, _target: &Target, _version: &str) -> Result<(), String> {
    Err("Windows updates aren't signed yet".into())
}

pub fn stage(_: &Path, _version: &str) -> Result<Staged, String> {
    Err("Windows updates aren't signed yet".into())
}

pub fn remove_superseded(_: &Staged) {}
pub fn discard(_: &Staged) {}

pub fn install(_: &Staged, _relaunch: bool) -> Result<(), String> {
    Ok(())
}
