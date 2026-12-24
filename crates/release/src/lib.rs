//! The client side of Anomaly's release service (https://anoma.ly/release), shared by the desktop
//! app's updater (`apps/desktop/src/updater`) and the CLI's `update`: the protocol's client rules
//! (`protocol`), HTTPS through the system's curl (`transport`), the release key's signature over a
//! release's SHA256SUMS (`sums`), and replacing an installed CLI with a verified release (`cli`).
//! No UI and no HTTP or TLS stack of its own.

pub mod cli;
pub mod protocol;
pub mod sums;
pub mod tar;
pub mod transport;

/// The release service.
pub const ORIGIN: &str = "https://anoma.ly/release";

/// The manifest of `app`'s `artifact` on `channel`: `<origin>/<app>/<artifact>/<channel>.json`.
/// `origin` points at another service (HTTPS only, else ignored), for tests against a fixture.
pub fn manifest_url(origin: Option<&str>, app: &str, artifact: &str, channel: &str) -> String {
    let origin = origin.filter(|o| o.starts_with("https://")).unwrap_or(ORIGIN);
    format!("{}/{app}/{artifact}/{channel}.json", origin.trim_end_matches('/'))
}

/// Flush `file` to durable storage: `F_FULLFSYNC` on Apple systems, falling back to `fsync` when
/// a filesystem (such as SMB/NFS) does not support `F_FULLFSYNC`.
pub(crate) fn sync_file(file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_vendor = "apple")]
    {
        match file.sync_all() {
            Ok(()) => Ok(()),
            Err(err)
                if err.kind() == std::io::ErrorKind::Unsupported
                    || err.raw_os_error().is_some_and(|code| {
                        code == libc::ENOTSUP
                            || code == libc::EOPNOTSUPP
                            || matches!(code, libc::ENOTTY | libc::EINVAL | libc::ENODEV)
                    }) =>
            {
                use std::os::fd::AsRawFd;
                let fd = file.as_raw_fd();
                loop {
                    // SAFETY: `fd` is borrowed from `file`, which stays open during the call.
                    #[allow(unsafe_code)]
                    let r = unsafe { libc::fsync(fd) };
                    if r == 0 {
                        return Ok(());
                    }
                    let fsync_err = std::io::Error::last_os_error();
                    if fsync_err.kind() != std::io::ErrorKind::Interrupted {
                        return Err(fsync_err);
                    }
                }
            }
            Err(err) => Err(err),
        }
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        file.sync_all()
    }
}
