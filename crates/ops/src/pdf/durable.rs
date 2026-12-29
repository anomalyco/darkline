//! Replacing a file so that a crash or a kill at any moment leaves the old file or the new one,
//! never a mix: the new bytes go to a temporary file in
//! the same folder, are synced, checked by the caller, then renamed over the old file, and the
//! folder is synced so the rename itself survives a power cut.

pub use reader_core::private::{sync_data, sync_file};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// The hidden, random temporary file name for `dest` (without its folder).
fn temp_name(dest: &Path, what: &str) -> String {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = dest.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "out".into());
    let token = reader_core::private::token().unwrap_or_else(|_| format!("n{}", N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    format!(".{name}.{what}-{}-{token}.tmp", std::process::id())
}

/// The sibling temporary name beside `dest` (no staging directory).
fn sibling_temp(dest: &Path, what: &str) -> PathBuf {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    dir.join(temp_name(dest, what))
}

/// A temporary file's name beside `dest`: hidden, this process's, and random, so no one can
/// plant anything at it ahead. Write to it only through `create_beside` (or a save, which
/// renames over it): a name alone isn't a file made new.
pub fn temp_beside(dest: &Path, what: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let dir = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if macos::use_sandbox_replacement() && macos::dir_denied(dir) {
            return macos::path_staged(dest, what).unwrap_or_else(|| sibling_temp(dest, what));
        }
    }
    sibling_temp(dest, what)
}

/// A new temporary file beside `dest` (named as `temp_beside`), this user's only (0600) until
/// `replace` gives it `dest`'s permissions: created new, so a symlink or file planted at the
/// name is never written through. In the Mac App Store sandbox a destination folder outside the
/// container refuses sibling writes with `EACCES`/`EPERM`; only then is the file staged in an
/// item-replacement directory once, never in the sibling-name retry loop.
pub fn create_beside(dest: &Path, what: &str) -> io::Result<(PathBuf, File)> {
    let mut last = None;
    for _ in 0..16 {
        let tmp = sibling_temp(dest, what);
        match reader_core::private::create(&tmp) {
            Ok(f) => return Ok((tmp, f)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
            Err(e) => {
                #[cfg(target_os = "macos")]
                if macos::permission_denied(&e) && macos::use_sandbox_replacement() {
                    return macos::create_staged(dest, what);
                }
                return Err(e);
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
}

/// Remove what saves of `dest` killed partway left beside it: `temp_beside` files whose process
/// is gone (older than ten minutes where that can't be asked).
pub fn sweep(dest: &Path) {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Some(name) = dest.file_name().map(|n| format!(".{}.", n.to_string_lossy())) else { return };
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let f = e.file_name().to_string_lossy().into_owned();
        let Some(rest) = f.strip_prefix(&name).and_then(|r| r.strip_suffix(".tmp")) else { continue };
        let pid = rest.rsplit('-').nth(1).and_then(|p| p.parse::<u32>().ok());
        let stale = match pid {
            Some(p) if p == std::process::id() => false,
            #[cfg(unix)]
            Some(p) => {
                // SAFETY: signal 0 only asks whether the process exists.
                #[allow(unsafe_code)]
                let r = unsafe { libc::kill(p as libc::pid_t, 0) };
                r != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            }
            _ => e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age.as_secs() > 600),
        };
        if stale {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Make `tmp` (written and synced, in `dest`'s folder) the file at `dest`. It takes `dest`'s
/// permissions and extended attributes (Finder tags and labels on macOS), replaces it in one
/// rename, and the folder is synced. On failure `dest` is as it was and `tmp` is left for the
/// caller to remove.
///
/// Nothing follows a symlink: both files are opened with `O_NOFOLLOW` and changed through
/// those handles (`fchmod`, `fsetxattr`), so a symlink swapped in at `tmp` fails rather than
/// redirect the change. A `dest` that is a symlink is replaced by the file (as `rename` does),
/// which keeps its own 0600 rather than take the link target's permissions; a new `dest` gets
/// what a file created there would (0666 less the umask).
///
/// On Windows a file `dest` is replaced with `ReplaceFileW`, which keeps its ACL, attributes and
/// alternate streams (its Zone identifier, the Mark of the Web), as Office's saves do; if that
/// refuses, the steps below.
///
/// In the Mac App Store sandbox (or when `APP_SANDBOX_CONTAINER_ID` is set) a destination folder
/// outside the container refuses sibling writes, so the temporary file is staged in an
/// item-replacement directory and swapped in with `NSFileManager` item replacement, keeping
/// `dest`'s permissions and extended attributes. That sandbox path refuses an existing `dest`
/// that is not a regular file (a symlink included) with `PermissionDenied` and never follows it;
/// it also refuses to swap items on different volumes with `CrossesDevices`, leaving `dest`
/// untouched and `tmp` for the caller to remove.
pub fn replace(tmp: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(windows)]
    if std::fs::symlink_metadata(dest).is_ok_and(|m| m.is_file()) && open_nofollow(tmp).is_ok() && windows::replace_file(tmp, dest).is_ok() {
        // Flushed as a rename with write-through is (best effort: a read-only file can't be).
        let _ = std::fs::OpenOptions::new().write(true).open(dest).and_then(|f| sync_file(&f));
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if macos::is_staged(tmp) {
        return macos::replace_item_atomic(tmp, dest, false);
    }
    let f = open_nofollow(tmp)?;
    match std::fs::symlink_metadata(dest) {
        Ok(m) if m.is_file() => {
            f.set_permissions(m.permissions())?;
            if let Ok(from) = open_nofollow(dest) {
                copy_xattrs(&from, &f);
            }
        }
        // A symlink (or anything not a file): what it points at isn't ours to copy.
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => set_default_mode(&f)?,
        Err(e) => return Err(e),
    }
    drop(f);
    match rename(tmp, dest) {
        Ok(()) => {
            #[cfg(target_os = "macos")]
            macos::cleanup_staged(tmp);
        }
        Err(e) => {
            #[cfg(target_os = "macos")]
            {
                let replaceable = match std::fs::symlink_metadata(dest) {
                    Ok(m) => m.is_file(),
                    Err(e) => e.kind() == io::ErrorKind::NotFound,
                };
                if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::CrossesDevices) && macos::use_sandbox_replacement() && replaceable {
                    return macos::replace_item_atomic(tmp, dest, false);
                }
            }
            return Err(e);
        }
    }
    sync_dir(dest)
}

/// Atomically publish `tmp` (written and synced in `dest`'s folder) at `dest` ONLY if `dest`
/// does not already exist (T11-002: prevents concurrent copy saves from overwriting a file created
/// after an existence check). On `AlreadyExists`, `dest` is untouched and `tmp` is left for the
/// caller to remove.
pub fn publish_new(tmp: &Path, dest: &Path) -> io::Result<()> {
    let f = open_nofollow(tmp)?;
    set_default_mode(&f)?;
    drop(f);
    #[cfg(windows)]
    {
        windows::move_file_new(tmp, dest)?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        // POSIX hard_link is atomic and fails with EEXIST if any file or symlink exists at dest.
        match std::fs::hard_link(tmp, dest) {
            Ok(()) => {
                remove_temp(tmp);
                sync_dir(dest)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
            Err(e) => {
                // Filesystems without hard links (e.g. FAT/exFAT): fall back to O_CREAT|O_EXCL.
                let Ok(mut src) = open_nofollow(tmp) else { return Err(e) };
                let mut dst = std::fs::File::create_new(dest)?;
                if let Err(copy_err) = io::copy(&mut src, &mut dst).and_then(|_| sync_file(&dst)) {
                    drop(dst);
                    let _ = std::fs::remove_file(dest);
                    return Err(copy_err);
                }
                drop(dst);
                remove_temp(tmp);
                sync_dir(dest)
            }
        }
    }
}

/// Open `path` to read, refusing a symlink (and, on Unix, not waiting on a FIFO).
pub fn open_nofollow(path: &Path) -> io::Result<File> {
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut o, libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let f = o.open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("{} isn't a file", path.display())));
    }
    Ok(f)
}

/// The permissions a file created by this process gets: 0666 less the umask.
#[cfg(unix)]
fn set_default_mode(f: &File) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    static MASK: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    let mask = *MASK.get_or_init(|| {
        // umask can only be read by setting it: set the strictest while asking, so a file made
        // by another thread meanwhile is only ever more private, never less.
        // SAFETY: umask can't fail.
        #[allow(unsafe_code)]
        unsafe {
            let old = libc::umask(0o077);
            libc::umask(old);
            old as u32
        }
    });
    f.set_permissions(std::fs::Permissions::from_mode(0o666 & !mask))
}

#[cfg(not(unix))]
fn set_default_mode(_: &File) -> io::Result<()> {
    Ok(())
}

/// `std::fs::rename`; on Windows with write-through, so the rename is on disk when it returns
/// (Windows' counterpart of syncing the folder).
fn rename(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    return windows::move_file(from, to);
    #[cfg(not(windows))]
    std::fs::rename(from, to)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, REPLACEFILE_IGNORE_ACL_ERRORS, REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW,
    };

    /// `path` as a NUL-terminated wide string for the raw Win32 calls below. `std`'s file calls
    /// prefix a path over MAX_PATH (260) with `\\?\` themselves; these must, or a file that
    /// `create_beside` made just fine is "not found" to the rename that has to move it.
    fn wide(path: &Path) -> Vec<u16> {
        let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        let mut u: Vec<u16> = abs.as_os_str().encode_wide().collect();
        // A verbatim path skips the translation every other Win32 call does, so a `/` (which no
        // file name may hold anyway) has to become a `\` here.
        for c in &mut u {
            if *c == u16::from(b'/') {
                *c = u16::from(b'\\');
            }
        }
        let head = &u[..u.len().min(4)];
        let two = [u16::from(b'\\'); 2];
        let mut out = Vec::with_capacity(u.len() + 8);
        if head.starts_with(&two) && matches!(head.get(2), Some(&c) if c == u16::from(b'?') || c == u16::from(b'.')) {
            out = u;
        } else if head.starts_with(&two) {
            out.extend("\\\\?\\UNC\\".encode_utf16());
            out.extend_from_slice(&u[2..]);
        } else {
            out.extend("\\\\?\\".encode_utf16());
            out.extend_from_slice(&u);
        }
        out.push(0);
        out
    }

    pub fn replace_file(tmp: &Path, dest: &Path) -> io::Result<()> {
        let (t, d) = (wide(tmp), wide(dest));
        // SAFETY: NUL-terminated wide paths that outlive the call; no backup file, no reserved arguments.
        let ok = unsafe {
            ReplaceFileW(d.as_ptr(), t.as_ptr(), std::ptr::null(), REPLACEFILE_IGNORE_MERGE_ERRORS | REPLACEFILE_IGNORE_ACL_ERRORS, std::ptr::null(), std::ptr::null())
        };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }

    pub fn move_file(from: &Path, to: &Path) -> io::Result<()> {
        let (f, t) = (wide(from), wide(to));
        // SAFETY: NUL-terminated wide paths that outlive the call.
        let ok = unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH) };
        if ok != 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        // `MoveFileExW` uses legacy non-POSIX rename semantics and fails with ACCESS_DENIED (5)
        // when `to` has an open handle or memory mapping (such as a large mapped tab saving edits
        // over itself). Fall back to `std::fs::rename`, which uses `FileRenameInfoEx` with
        // `FILE_RENAME_FLAG_POSIX_SEMANTICS` on Windows 10 1809+ NTFS and atomically unlinks the
        // mapped target while keeping its mapping valid until dropped.
        if err.raw_os_error() == Some(5) {
            std::fs::rename(from, to)?;
            let _ = std::fs::OpenOptions::new().write(true).open(to).and_then(|f| super::sync_file(&f));
            return Ok(());
        }
        Err(err)
    }

    /// Atomic no-replace move (omits `MOVEFILE_REPLACE_EXISTING`): fails with `AlreadyExists`
    /// if `to` already exists (T11-002).
    pub fn move_file_new(from: &Path, to: &Path) -> io::Result<()> {
        let (f, t) = (wide(from), wide(to));
        // SAFETY: NUL-terminated wide paths that outlive the call.
        let ok = unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if ok != 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
    }
}

/// Whether an `io::Error` from syncing a directory handle means the filesystem does not support
/// directory sync at all (non-fatal after rename). Real I/O errors (`EIO`, `ENOSPC`, `EDQUOT`,
/// `ESTALE`, `ECONNRESET`, ...) return `false` and are propagated.
#[cfg(unix)]
#[doc(hidden)]
pub fn dir_sync_unsupported(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::Unsupported | io::ErrorKind::InvalidInput | io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem
    ) || e.raw_os_error().is_some_and(|code| {
        code == libc::ENOTSUP
            || code == libc::EOPNOTSUPP
            || matches!(code, libc::EINVAL | libc::ENOTTY | libc::ENODEV | libc::EROFS | libc::EBADF)
    })
}

/// macOS: item replacement through `NSFileManager`. In the Mac App Store's sandbox a document
/// outside the app's container is only writable through a powerbox grant, which refuses a
/// sibling temporary file; `itemReplacementDirectory` gives a temporary folder on the same
/// volume that `replaceItemAtURL` can swap into the granted URL, keeping the file's metadata.
#[cfg(target_os = "macos")]
mod macos {
    use std::collections::HashMap;
    use std::ffi::CString;
    use std::fs::File;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::MetadataExt;
    use std::path::{Path, PathBuf};
    use std::ptr::NonNull;
    use std::sync::{Mutex, OnceLock};

    use objc2::rc::Retained;
    use objc2_foundation::{
        NSError, NSFileManager, NSFileManagerItemReplacementOptions, NSSearchPathDirectory, NSSearchPathDomainMask, NSURL,
    };

    static STAGED: OnceLock<Mutex<HashMap<PathBuf, PathBuf>>> = OnceLock::new();

    fn staged() -> &'static Mutex<HashMap<PathBuf, PathBuf>> {
        STAGED.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) fn use_sandbox_replacement() -> bool {
        cfg!(feature = "mas") || std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some_and(|v| !v.is_empty())
    }

    pub(super) fn permission_denied(e: &io::Error) -> bool {
        e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(libc::EACCES | libc::EPERM))
    }

    pub(super) fn dir_denied(dir: &Path) -> bool {
        let Ok(c) = CString::new(dir.as_os_str().as_encoded_bytes()) else { return false };
        // SAFETY: `c` is a valid NUL-terminated path string for the duration of the call.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::access(c.as_ptr(), libc::W_OK | libc::X_OK) };
        rc != 0 && matches!(io::Error::last_os_error().raw_os_error(), Some(libc::EACCES | libc::EPERM))
    }

    fn abs_path(path: &Path) -> io::Result<PathBuf> {
        if path.is_absolute() { Ok(path.to_path_buf()) } else { Ok(std::env::current_dir()?.join(path)) }
    }

    fn url_for(path: &Path, is_dir: bool) -> io::Result<Retained<NSURL>> {
        let c = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, format!("{} contains a NUL byte", path.display())))?;
        let ptr = NonNull::new(c.as_ptr().cast_mut())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, format!("{} is an empty path", path.display())))?;
        // SAFETY: `c` is a valid NUL-terminated path string that outlives the call.
        #[allow(unsafe_code)]
        let url = unsafe { NSURL::fileURLWithFileSystemRepresentation_isDirectory_relativeToURL(ptr, is_dir, None) };
        Ok(url)
    }

    fn err(e: &NSError) -> io::Error {
        let domain = e.domain().to_string();
        let code = e.code();
        let kind = match domain.as_str() {
            "NSCocoaErrorDomain" => {
                // Cocoa error codes from FoundationErrors.h, kept numeric so objc2-foundation's
                // FoundationErrors feature isn't needed.
                match code {
                    // NSFileWriteNoPermissionError (513), NSFileReadNoPermissionError (257)
                    513 | 257 => io::ErrorKind::PermissionDenied,
                    // NSFileNoSuchFileError (4), NSFileReadNoSuchFileError (260)
                    4 | 260 => io::ErrorKind::NotFound,
                    // NSFileWriteFileExistsError (516)
                    516 => io::ErrorKind::AlreadyExists,
                    // NSFileWriteOutOfSpaceError (640)
                    640 => io::ErrorKind::StorageFull,
                    _ => io::ErrorKind::Other,
                }
            }
            "NSPOSIXErrorDomain" => match code as libc::c_int {
                libc::EACCES | libc::EPERM => io::ErrorKind::PermissionDenied,
                libc::ENOENT => io::ErrorKind::NotFound,
                libc::EEXIST => io::ErrorKind::AlreadyExists,
                libc::EXDEV => io::ErrorKind::CrossesDevices,
                libc::ENOSPC => io::ErrorKind::StorageFull,
                _ => io::ErrorKind::Other,
            },
            _ => io::ErrorKind::Other,
        };
        let description = e.localizedDescription().to_string();
        io::Error::new(kind, format!("{domain} (code {code}): {description}"))
    }

    pub(super) fn is_staged(tmp: &Path) -> bool {
        match staged().lock() {
            Ok(m) => m.contains_key(tmp),
            Err(e) => e.into_inner().contains_key(tmp),
        }
    }

    pub(super) fn cleanup_staged(tmp: &Path) {
        let dir = match staged().lock() {
            Ok(mut m) => m.remove(tmp),
            Err(e) => e.into_inner().remove(tmp),
        };
        if let Some(dir) = dir {
            let _ = std::fs::remove_dir(&dir);
        }
    }

    fn staging_dir(dest: &Path) -> io::Result<PathBuf> {
        let abs = abs_path(dest)?;
        let dest_url = url_for(&abs, false)?;
        match NSFileManager::defaultManager().URLForDirectory_inDomain_appropriateForURL_create_error(
            NSSearchPathDirectory::ItemReplacementDirectory,
            NSSearchPathDomainMask::UserDomainMask,
            Some(&dest_url),
            true,
        ) {
            Ok(url) => {
                if let Some(path) = url.path() {
                    return Ok(PathBuf::from(path.to_string()));
                }
                Err(io::Error::other("no item replacement directory returned"))
            }
            Err(first_err) => {
                // Only a brand-new Save As target may stage under the private temp folder; an
                // existing destination must propagate the item-replacement error instead of
                // silently staging on another volume.
                let missing = matches!(
                    std::fs::symlink_metadata(&abs),
                    Err(ref e) if e.kind() == io::ErrorKind::NotFound
                );
                if missing {
                    let dir = std::env::temp_dir().join(format!("reader-stage-{}-{}", std::process::id(), reader_core::private::token()?));
                    reader_core::private::dir(&dir)?;
                    Ok(dir)
                } else {
                    Err(err(&first_err))
                }
            }
        }
    }

    pub(super) fn temp_name(dest: &Path, what: &str) -> String {
        super::temp_name(dest, what)
    }

    pub(super) fn create_staged(dest: &Path, what: &str) -> io::Result<(PathBuf, File)> {
        let dir = staging_dir(dest)?;
        let mut last = None;
        for _ in 0..16 {
            let tmp = dir.join(temp_name(dest, what));
            match reader_core::private::create(&tmp) {
                Ok(f) => {
                    match staged().lock() {
                        Ok(mut m) => {
                            m.insert(tmp.clone(), dir);
                        }
                        Err(e) => {
                            e.into_inner().insert(tmp.clone(), dir);
                        }
                    }
                    return Ok((tmp, f));
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => {
                    let _ = std::fs::remove_dir(&dir);
                    return Err(e);
                }
            }
        }
        let _ = std::fs::remove_dir(&dir);
        Err(last.unwrap_or_else(|| io::Error::from(io::ErrorKind::AlreadyExists)))
    }

    pub(super) fn path_staged(dest: &Path, what: &str) -> Option<PathBuf> {
        let dir = staging_dir(dest).ok()?;
        let tmp = dir.join(temp_name(dest, what));
        match staged().lock() {
            Ok(mut m) => {
                m.insert(tmp.clone(), dir);
            }
            Err(e) => {
                e.into_inner().insert(tmp.clone(), dir);
            }
        }
        Some(tmp)
    }

    pub(super) fn copy_new(tmp: &Path, dest: &Path, keep_new_metadata: bool) -> io::Result<()> {
        let mut src = super::open_nofollow(tmp)?;
        let mut dst = if keep_new_metadata { reader_core::private::create(dest)? } else { File::create_new(dest)? };
        if let Err(e) = io::copy(&mut src, &mut dst).and_then(|_| super::sync_file(&dst)) {
            drop(dst);
            let _ = std::fs::remove_file(dest);
            return Err(e);
        }
        drop(dst);
        super::remove_temp(tmp);
        super::sync_dir(dest)
    }

    pub(super) fn replace_item_atomic(tmp: &Path, dest: &Path, keep_new_metadata: bool) -> io::Result<()> {
        {
            let _src = super::open_nofollow(tmp)?;
        }
        match std::fs::symlink_metadata(dest) {
            Ok(m) if !m.is_file() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing to replace {}: it is not a regular file", dest.display()),
                ));
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => match copy_new(tmp, dest, keep_new_metadata) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    // `dest` appeared between the check and `create_new` (a race in `replace`):
                    // retry item replacement once if it is now a regular file on the same volume.
                    match std::fs::symlink_metadata(dest) {
                        Ok(m) if m.is_file() => {}
                        _ => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            },
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let tmp_meta = std::fs::symlink_metadata(tmp)?;
        let dest_meta = std::fs::symlink_metadata(dest)?;
        if !dest_meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("refusing to replace {}: it is not a regular file", dest.display()),
            ));
        }
        if tmp_meta.dev() != dest_meta.dev() {
            return Err(io::Error::new(
                io::ErrorKind::CrossesDevices,
                format!("{} and {} are on different volumes; item replacement needs the same volume", tmp.display(), dest.display()),
            ));
        }
        let tmp_url = url_for(&abs_path(tmp)?, false)?;
        let dest_url = url_for(&abs_path(dest)?, false)?;
        let options = if keep_new_metadata { NSFileManagerItemReplacementOptions::UsingNewMetadataOnly } else { NSFileManagerItemReplacementOptions::empty() };
        let fm = NSFileManager::defaultManager();
        match fm.replaceItemAtURL_withItemAtURL_backupItemName_options_resultingItemURL_error(&dest_url, &tmp_url, None, options, None) {
            Ok(()) => {
                cleanup_staged(tmp);
                super::sync_dir(dest)
            }
            Err(e) => Err(err(&e)),
        }
    }
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn replace_with_item_replacement(tmp: &Path, dest: &Path) -> io::Result<()> {
    macos::replace_item_atomic(tmp, dest, false)
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn create_in_replacement_dir(dest: &Path, what: &str) -> io::Result<(PathBuf, File)> {
    macos::create_staged(dest, what)
}

#[cfg(target_os = "macos")]
#[doc(hidden)]
pub fn is_staged(path: &Path) -> bool {
    macos::is_staged(path)
}

/// Sync the folder `path` is in, so a file made or renamed there stays after a power cut.
/// Uses `sync_file` (`F_FULLFSYNC` with `fsync` fallback on Apple systems) so SMB and other
/// network shares still get a real `fsync` on the parent directory; filesystems that cannot sync
/// a directory at all treat the unsupported error as non-fatal while still propagating I/O errors.
pub fn sync_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let dir = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let d = match File::open(dir) {
            Ok(d) => d,
            Err(e)
                if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported)
                    || e.raw_os_error().is_some_and(|c| c == libc::ENOTSUP || c == libc::EOPNOTSUPP || c == libc::EINVAL) =>
            {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        match sync_file(&d) {
            Err(e) if dir_sync_unsupported(&e) => Ok(()),
            r => r,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

/// Remove a temporary file made by `create_beside` or `temp_beside`, including its staging
/// directory's bookkeeping on macOS when it was staged for item replacement.
pub fn remove_temp(tmp: &Path) {
    let _ = std::fs::remove_file(tmp);
    #[cfg(target_os = "macos")]
    macos::cleanup_staged(tmp);
}

/// Write `bytes` to `dest` atomically (temporary file, synced, renamed, folder synced),
/// readable by this user only.
pub fn write(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let (tmp, mut f) = create_beside(dest, "w")?;
    let r = (|| {
        f.write_all(bytes)?;
        sync_file(&f)?;
        drop(f);
        #[cfg(target_os = "macos")]
        if macos::is_staged(&tmp) {
            return macos::replace_item_atomic(&tmp, dest, true);
        }
        match rename(&tmp, dest) {
            Ok(()) => {}
            Err(e) => {
                #[cfg(target_os = "macos")]
                {
                    let replaceable = match std::fs::symlink_metadata(dest) {
                        Ok(m) => m.is_file(),
                        Err(e) => e.kind() == io::ErrorKind::NotFound,
                    };
                    if matches!(e.kind(), io::ErrorKind::PermissionDenied | io::ErrorKind::CrossesDevices) && macos::use_sandbox_replacement() && replaceable {
                        return macos::replace_item_atomic(&tmp, dest, true);
                    }
                }
                return Err(e);
            }
        }
        sync_dir(dest)
    })();
    if r.is_err() {
        remove_temp(&tmp);
    }
    r
}

/// Extended attributes, best effort, from one open file to another (no path is looked up
/// again): an attribute the target can't take (a security label) is skipped.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[allow(unsafe_code)]
fn copy_xattrs(from: &File, to: &File) {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    let (f, t) = (from.as_raw_fd(), to.as_raw_fd());
    // SAFETY: every buffer passed is valid for the length given; the descriptors are open.
    unsafe {
        #[cfg(target_os = "macos")]
        let list = |buf: *mut libc::c_char, n: usize| libc::flistxattr(f, buf, n, 0);
        #[cfg(target_os = "linux")]
        let list = |buf: *mut libc::c_char, n: usize| libc::flistxattr(f, buf, n);
        let n = list(std::ptr::null_mut(), 0);
        if n <= 0 {
            return;
        }
        let mut names = vec![0u8; n as usize];
        let n = list(names.as_mut_ptr().cast(), names.len());
        if n <= 0 {
            return;
        }
        names.truncate(n as usize);
        for name in names.split(|b| *b == 0).filter(|n| !n.is_empty()) {
            let Ok(name) = CString::new(name) else { continue };
            #[cfg(target_os = "macos")]
            let get = |buf: *mut libc::c_void, n: usize| libc::fgetxattr(f, name.as_ptr(), buf, n, 0, 0);
            #[cfg(target_os = "linux")]
            let get = |buf: *mut libc::c_void, n: usize| libc::fgetxattr(f, name.as_ptr(), buf, n);
            let size = get(std::ptr::null_mut(), 0);
            if size < 0 {
                continue;
            }
            let mut value = vec![0u8; size as usize];
            let size = get(value.as_mut_ptr().cast(), value.len());
            if size < 0 {
                continue;
            }
            #[cfg(target_os = "macos")]
            libc::fsetxattr(t, name.as_ptr(), value.as_ptr().cast(), size as usize, 0, 0);
            #[cfg(target_os = "linux")]
            libc::fsetxattr(t, name.as_ptr(), value.as_ptr().cast(), size as usize, 0);
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn copy_xattrs(_: &File, _: &File) {}
