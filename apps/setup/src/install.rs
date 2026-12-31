//! Installing and uninstalling, shared by the window and `--silent`.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use reader_i18n::t;

pub const NAME: &str = env!("SETUP_NAME");
pub const ID: &str = env!("SETUP_ID");
pub const VERSION: &str = env!("SETUP_VERSION");
pub const MAKER: &str = env!("SETUP_MAKER");
pub const WEBSITE: &str = env!("SETUP_WEBSITE");

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_SUSPENDED: u32 = 0x0000_0004;
const DETACHED_PROCESS: u32 = 0x0000_0008;
/// How long a running copy has to close when asked.
const GRACE: Duration = Duration::from_secs(10);
/// How long an update waits for the previous app process to exit.
const WAIT_PID_TIMEOUT: Duration = Duration::from_secs(300);

/// The app's exe in the install folder (`<lower>-desktop.exe`, as releases name it).
pub fn app_exe() -> String {
    format!("{}-desktop.exe", NAME.to_lowercase())
}

/// The CLI's exe, relative to the install folder (`bin\<lower>.exe`).
pub fn cli_exe() -> PathBuf {
    Path::new("bin").join(format!("{}.exe", NAME.to_lowercase()))
}

/// The Windows Explorer shell extension DLL in the install folder (`<lower>-shell.dll`).
pub fn shell_dll() -> String {
    format!("{}-shell.dll", NAME.to_lowercase())
}

pub struct Args {
    pub silent: bool,
    pub uninstall: bool,
    pub dir: Option<PathBuf>,
    pub log: Option<PathBuf>,
    pub wait_pid: Option<u32>,
    pub relaunch: bool,
    pub notify_error: bool,
    pub language: Option<String>,
    pub snap: Option<PathBuf>,
    pub state: String,
    pub dark: bool,
    pub scale: f32,
}

static LOG: OnceLock<Option<PathBuf>> = OnceLock::new();

/// A line in `--log`'s file, if one was asked for.
pub fn log(line: &str) {
    let Some(Some(path)) = LOG.get() else { return };
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = std::io::Write::write_all(&mut f, format!("[setup {}] {line}\n", std::process::id()).as_bytes());
    }
}

pub fn main() -> i32 {
    let args = parse_args(std::env::args().skip(1));
    let _ = LOG.set(args.log.clone());
    // READER_LANGUAGE=de chooses the language, as for the app (captures and checks); the
    // updater's --language comes next, then the system's languages.
    let forced = std::env::var("READER_LANGUAGE").ok().and_then(|tag| reader_i18n::Language::from_tag(&tag));
    let chosen = forced.or_else(|| args.language.as_deref().and_then(reader_i18n::Language::from_tag));
    chosen.unwrap_or_else(|| reader_i18n::pick(reader_i18n::system_languages().iter().map(String::as_str))).set();
    if let Some(png) = args.snap.as_deref() {
        return match crate::window::snap(png, &args.state, args.dark, args.scale) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("{e}");
                1
            }
        };
    }
    let Some(root) = args.dir.clone().or_else(default_root) else {
        log("no folder to install in");
        if args.silent && args.notify_error {
            show_error(&Failure::Install("no folder to install in".into()).message());
        }
        return 1;
    };
    if !args.silent {
        return crate::window::run(&root, args.uninstall);
    }
    if let Some(pid) = args.wait_pid {
        let t = Instant::now();
        if !crate::running::wait_pid(pid, &root.join(app_exe()), WAIT_PID_TIMEOUT) {
            let msg = Failure::StillRunning.message();
            log(&msg);
            if args.notify_error {
                show_error(&msg);
            }
            return 1;
        }
        log(&format!("waited for pid {pid} in {} ms", t.elapsed().as_millis()));
    }
    let r = if args.uninstall { uninstall(&root, &|_| {}) } else { install(&root, &|_| {}) };
    if args.uninstall && r.is_ok() {
        remove_later(&root);
    }
    match r {
        Ok(()) => {
            if !args.uninstall && args.relaunch {
                launch(&root);
            }
            0
        }
        Err(e) => {
            let msg = e.message();
            log(&msg);
            if args.notify_error {
                show_error(&msg);
            }
            1
        }
    }
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Args {
    let mut parsed = Args {
        silent: false,
        uninstall: false,
        dir: None,
        log: None,
        wait_pid: None,
        relaunch: false,
        notify_error: false,
        language: None,
        snap: None,
        state: String::from("idle"),
        dark: false,
        scale: 1.0,
    };
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--silent" | "/S" => parsed.silent = true,
            "--uninstall" => parsed.uninstall = true,
            "--dir" => parsed.dir = it.next().map(PathBuf::from),
            "--log" => parsed.log = it.next().map(PathBuf::from),
            "--wait-pid" => parsed.wait_pid = it.next().and_then(|s| s.parse::<u32>().ok()).filter(|&p| p != 0),
            "--relaunch" => parsed.relaunch = true,
            "--notify-error" => parsed.notify_error = true,
            "--language" => parsed.language = it.next().filter(|s| !s.is_empty()),
            "--snap" => parsed.snap = it.next().map(PathBuf::from),
            "--state" => parsed.state = it.next().unwrap_or_default(),
            "--dark" => parsed.dark = true,
            "--scale" => parsed.scale = it.next().and_then(|s| s.parse().ok()).filter(|s: &f32| (0.5..=4.0).contains(s)).unwrap_or(1.0),
            _ => {}
        }
    }
    parsed
}

/// Shows a failure in a native error box for --notify-error in silent runs.
#[allow(unsafe_code)]
fn show_error(message: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
    use windows::core::HSTRING;
    // SAFETY: both strings live through the call and a null owner window is allowed.
    let _ = unsafe { MessageBoxW(None, &HSTRING::from(message), &HSTRING::from(t::setup_title(NAME)), MB_ICONERROR) };
}

/// `%LOCALAPPDATA%\Programs\<Name>`: per user, where Windows puts programs installed for one user.
/// Falls back to Win32 `FOLDERID_LocalAppData` (creating it if missing) and
/// `%USERPROFILE%\AppData\Local` when `LOCALAPPDATA` is unset or empty.
pub fn default_root() -> Option<PathBuf> {
    resolve_local_app_data(
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from),
        || crate::register::known_folder(&windows::Win32::UI::Shell::FOLDERID_LocalAppData, true),
        std::env::var_os("USERPROFILE").map(PathBuf::from),
    )
    .map(|d| d.join("Programs").join(NAME))
}

fn resolve_local_app_data(local_appdata: Option<PathBuf>, known: impl FnOnce() -> Option<PathBuf>, userprofile: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(dir) = local_appdata.filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir);
    }
    if let Some(dir) = known().filter(|p| !p.as_os_str().is_empty()) {
        return Some(dir);
    }
    userprofile.filter(|p| !p.as_os_str().is_empty()).map(|p| p.join("AppData").join("Local"))
}

/// A step the window shows: what's happening, and how far along the whole install is.
#[derive(Clone, Copy, PartialEq)]
pub enum Step {
    Closing,
    /// The app's files, written: how much of them.
    Copying(f32),
    /// Registering it, and Windows Defender's first check of it (seconds on a slow laptop:
    /// 4.7 s for the app on an i5-10210U), whose length isn't known.
    Finishing,
    Removing,
}

impl Step {
    /// The words in the bar, `secs` into the step.
    pub fn words(self, secs: f32) -> String {
        match self {
            Step::Closing => t::setup_closing(NAME),
            Step::Copying(f) => t::setup_installing((f * 100.0).round() as u32),
            // Defender's check takes most of it, 40 s on a slow laptop: said, after a while.
            Step::Finishing if secs >= 8.0 => t::setup_checking(NAME),
            Step::Finishing => t::setup_finishing(NAME),
            Step::Removing => t::setup_removing(NAME),
        }
    }

    /// How full the bar is, when that's known.
    pub fn fraction(self) -> Option<f32> {
        match self {
            Step::Copying(f) => Some(f),
            _ => None,
        }
    }
}

pub enum Failure {
    StillRunning,
    Empty,
    Install(String),
    Remove(String),
}

impl Failure {
    pub fn message(&self) -> String {
        match self {
            Failure::StillRunning => t::setup_still_running(NAME),
            Failure::Empty => t::setup_empty().to_string(),
            Failure::Install(why) => t::setup_failed(why),
            Failure::Remove(why) => t::setup_remove_failed(why),
        }
    }
}

/// Installs the app at `root` and registers it, telling `step` how far it is.
pub fn install(root: &Path, step: &dyn Fn(Step)) -> Result<(), Failure> {
    let exe = std::env::current_exe().map_err(|e| Failure::Install(e.to_string()))?;
    let mut file = std::fs::File::open(&exe).map_err(|e| Failure::Install(e.to_string()))?;
    let Some(overlay) = crate::archive::find_overlay(&mut file).map_err(Failure::Install)? else {
        return Err(Failure::Empty);
    };
    let started = Instant::now();
    log(&format!("installing {NAME} {VERSION} into {}", root.display()));
    let roots = [root.to_path_buf()];
    if !crate::running::under(&roots).is_empty() {
        step(Step::Closing);
        let t = Instant::now();
        if !crate::running::close(&roots, GRACE, Some(root)) {
            return Err(Failure::StillRunning);
        }
        log(&format!("checked the running copies in {} ms", t.elapsed().as_millis()));
    }
    let fail = |e: String| Failure::Install(e);
    let parent = root.parent().ok_or_else(|| fail("the install folder has no parent folder".into()))?;
    std::fs::create_dir_all(parent).map_err(|e| fail(format!("{}: {e}", parent.display())))?;
    let staging = beside(root, &format!("setup-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    let total = overlay.uncompressed_len.max(1);
    let mut shown = u32::MAX;
    step(Step::Copying(0.0));
    let unpacked = std::io::Seek::seek(&mut file, std::io::SeekFrom::Start(overlay.offset)).map_err(|e| e.to_string()).and_then(|_| {
        crate::archive::unpack(std::io::Read::take(file, overlay.len), &staging, &mut |done| {
            let percent = (done.saturating_mul(100) / total).min(100) as u32;
            if percent != shown {
                shown = percent;
                step(Step::Copying(percent as f32 / 100.0));
            }
        })
    });
    // Said of the install folder, not the hidden one beside it, and without Windows' error number.
    let plain = |e: String| {
        let e = e.replace(&staging.display().to_string(), &root.display().to_string());
        fail(e.split(" (os error").next().unwrap_or(&e).to_string())
    };
    let unpacked = unpacked.map_err(plain).and_then(|()| {
        let pids = crate::running::under(&roots);
        if !pids.is_empty() {
            if !crate::running::replaceable(&pids, root) {
                return Err(Failure::StillRunning);
            }
            return swap_programs(root, &staging).map_err(|e| plain(format!("{}: {e}", root.display())));
        }
        // Text recognition's models, which the app downloads into its folder, move with it.
        let models = root.join("ocr-models");
        let staged_models = staging.join("ocr-models");
        let moved_models = models.is_dir() && !staged_models.exists() && std::fs::rename(&models, &staged_models).is_ok();
        match swap(root, &staging) {
            Ok(()) => Ok(()),
            Err(e) => {
                // Swap restored the previous install at `root`; put its OCR models back before
                // retrying per-file replacement or removing `staging`.
                if moved_models && staged_models.is_dir() && root.is_dir() && !models.exists() {
                    let _ = rename(&staged_models, &models);
                }
                // Explorer's dllhost.exe / prevhost.exe can keep the shell extension DLL mapped,
                // which blocks renaming the parent folder while still allowing per-file renames.
                if root.is_dir() && swap_programs(root, &staging).is_ok() {
                    log("replaced installed files in place (a shell surrogate held the folder)");
                    Ok(())
                } else {
                    Err(plain(e))
                }
            }
        }
    });
    let _ = std::fs::remove_dir_all(&staging);
    unpacked?;
    let copied = started.elapsed();
    step(Step::Finishing);
    let flushed = flush(root);
    crate::register::register(root).map_err(fail)?;
    first_start(root);
    log(&format!("installed in {} ms ({} ms to put the files in place, {flushed} programs written to disk)", started.elapsed().as_millis(), copied.as_millis()));
    Ok(())
}

/// Removes the install at `root`: its registrations, then its files. Settings stay. When this is
/// the install's own `uninstall.exe` it stays until it exits; `remove_later` takes it and the folder.
pub fn uninstall(root: &Path, step: &dyn Fn(Step)) -> Result<(), Failure> {
    let roots = [root.to_path_buf()];
    if !crate::running::under(&roots).is_empty() {
        step(Step::Closing);
        if !crate::running::close(&roots, GRACE, None) {
            return Err(Failure::StillRunning);
        }
    }
    step(Step::Removing);
    for e in crate::register::unregister(root) {
        log(&e);
    }
    let me = std::env::current_exe().ok();
    let mut last = None;
    for attempt in 0..40 {
        match remove_all_but(root, me.as_deref()) {
            Ok(()) => {
                log(&format!("removed {}", root.display()));
                return Ok(());
            }
            Err(e) => {
                // If Explorer's dllhost.exe / prevhost.exe still holds the shell extension DLL
                // mapped after a few retries, move it aside to %TEMP% (same volume as
                // %LOCALAPPDATA% on standard installs) so the install folder can be removed.
                if attempt == 8 && park_in_use_shell_dlls(root) {
                    continue;
                }
                last = Some(e);
            }
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(Failure::Remove(format!("{}: {}", root.display(), last.map(|e| e.to_string()).unwrap_or_default())))
}

/// Moves any still-mapped shell extension DLL (at `root` or inside `.old-<pid>` backup folders
/// left by an earlier in-place upgrade) into `%TEMP%` with a unique name so `root` can be removed.
fn park_in_use_shell_dlls(root: &Path) -> bool {
    let name = shell_dll();
    let mut candidates = vec![root.join(&name)];
    if let Ok(entries) = std::fs::read_dir(root) {
        for e in entries.flatten() {
            let p = e.path();
            if crate::running::backup(&p) && e.file_type().is_ok_and(|t| t.is_dir()) {
                candidates.push(p.join(&name));
            }
        }
    }
    let tmp = std::env::temp_dir();
    let pid = std::process::id();
    let mut moved = false;
    for (idx, dll) in candidates.into_iter().enumerate() {
        if dll.is_file() {
            let parked = tmp.join(format!("{name}-removed-{pid}-{idx}.old"));
            if std::fs::rename(&dll, &parked).is_ok() {
                log(&format!("parked in-use shell DLL at {}", parked.display()));
                moved = true;
            }
        }
    }
    moved
}

/// Everything in `dir` but `keep` (the running uninstaller), and `dir` itself when it's empty.
/// Continues past individual failures so one locked file does not strand unrelated files, then
/// returns the first error encountered.
fn remove_all_but(dir: &Path, keep: Option<&Path>) -> std::io::Result<()> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let mut first_err: Option<std::io::Error> = None;
    for e in entries.flatten() {
        let p = e.path();
        if keep.is_some_and(|k| k.eq(&p)) {
            continue;
        }
        let res = match e.file_type() {
            Ok(ft) if ft.is_dir() => remove_all_but(&p, keep),
            Ok(_) => std::fs::remove_file(&p),
            Err(err) => Err(err),
        };
        if let Err(err) = res
            && first_err.is_none()
        {
            first_err = Some(err);
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }
    if keep.is_none_or(|k| !k.starts_with(dir)) {
        std::fs::remove_dir(dir)?;
    }
    Ok(())
}

/// After uninstalling from the install's own `uninstall.exe`: once this process has exited, a
/// command removes it and the folder (Windows won't delete a running program). Run in place: a
/// copy of itself in the temporary folder waited 9.7 s for Windows Defender's verdict on a new
/// program there before its window showed.
pub fn remove_later(root: &Path) {
    let Ok(me) = std::env::current_exe() else { return };
    if !me.starts_with(root) {
        return;
    }
    let _ = removal(root).current_dir(std::env::temp_dir()).creation_flags(CREATE_NO_WINDOW).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn();
}

/// The folder reaches cmd.exe only through the environment, read with delayed expansion
/// (`!R!`), whose result cmd doesn't parse again: `%VAR%`, `&` or `!` in a folder's name stay
/// its name. And cmd.exe is System32's, not one beside this program.
fn removal(root: &Path) -> Command {
    let system = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from).join("System32");
    let mut c = Command::new(system.join("cmd.exe"));
    c.args(["/d", "/v:on", "/c"]).raw_arg(r#"ping -n 3 127.0.0.1 >nul & rmdir /s /q "!READER_SETUP_REMOVE!""#).env("READER_SETUP_REMOVE", root);
    c
}

/// The files under `dir`, relative to it, in deterministic order.
fn files_under(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = PathBuf::from(entry.file_name());
        if entry.file_type()?.is_dir() {
            files.extend(files_under(&entry.path())?.into_iter().map(|f| name.join(f)));
        } else {
            files.push(name);
        }
    }
    files.sort();
    Ok(files)
}

/// Creates a fresh `.old-<u32>` backup folder under `root`, skipping any backup folder still held
/// by a process from an earlier update (including after PID reuse).
fn create_backup_dir(root: &Path) -> std::io::Result<PathBuf> {
    let base = std::process::id();
    for offset in 0u32..1024 {
        let candidate = root.join(format!(".old-{}", base.wrapping_add(offset)));
        match std::fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(std::io::ErrorKind::AlreadyExists, "too many backup folders"))
}

/// A stdio MCP server can hold the install folder, or `bin`, as its working directory. Windows
/// still lets us rename the running executable, but can refuse to rename a folder holding one:
/// replace the staged files one by one, leaving OCR models in place. A still-mapped image stays
/// in its backup until a later install can remove it.
fn swap_programs(root: &Path, staging: &Path) -> std::io::Result<()> {
    swap_programs_with(root, staging, rename)
}

fn swap_programs_with(root: &Path, staging: &Path, mut move_file: impl FnMut(&Path, &Path) -> std::io::Result<()>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(root)?.flatten() {
        if crate::running::backup(&entry.path()) && entry.file_type().is_ok_and(|t| t.is_dir()) {
            let _ = remove_all_but(&entry.path(), None);
        }
    }
    let old = create_backup_dir(root)?;
    let mut moved = Vec::new();
    let mut move_one = |from: PathBuf, to: PathBuf| {
        move_file(&from, &to)?;
        moved.push((from, to));
        Ok::<_, std::io::Error>(())
    };
    let result = files_under(staging).and_then(|files| {
        files.into_iter().try_for_each(|file| {
            let (dest, aside) = (root.join(&file), old.join(&file));
            for folder in [dest.parent(), aside.parent()].into_iter().flatten() {
                std::fs::create_dir_all(folder)?;
            }
            if dest.symlink_metadata().is_ok() {
                move_one(dest.clone(), aside)?;
            }
            move_one(staging.join(&file), dest)
        })
    });
    if let Err(e) = result {
        let mut all_restored = true;
        for (from, to) in moved.into_iter().rev() {
            if let Err(restore_err) = move_file(&to, &from) {
                log(&format!("couldn't restore {} from {}: {restore_err}", from.display(), to.display()));
                all_restored = false;
            }
        }
        if all_restored {
            // Every file is back in place: only empty folders are left in `old`.
            let _ = remove_all_but(&old, None);
        }
        return Err(e);
    }
    // Remove every unlocked backup file even when one mapped executable or DLL stays busy.
    let _ = remove_all_but(&old, None);
    Ok(())
}

/// Puts `app` at `root` with renames on one volume; an installed version goes aside first and
/// comes back if the new one can't take its place.
fn swap(root: &Path, app: &Path) -> Result<(), String> {
    if !root.exists() {
        return rename(app, root).map_err(|e| format!("{}: {e}", root.display()));
    }
    let old = beside(root, &format!("old-{}", std::process::id()));
    rename(root, &old).map_err(|e| format!("{}: {e}", root.display()))?;
    if let Err(e) = rename(app, root) {
        let _ = rename(&old, root);
        return Err(format!("{}: {e}", root.display()));
    }
    log("replaced the installed version");
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut last = None;
    // A virus scanner may hold a new file for a moment.
    for _ in 0..40 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e) => last = Some(e),
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(last.unwrap_or_else(|| std::io::Error::other("rename failed")))
}

/// `<parent>\.<folder>.<what>`, beside the install.
fn beside(root: &Path, what: &str) -> PathBuf {
    let name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    root.parent().unwrap_or(root).join(format!(".{name}.{what}"))
}

/// Has Windows write the install's programs to the disk now, while the bar shows: Windows doesn't
/// map a file as a program while bytes of it are only in its cache, so the app's first start
/// would wait for that instead (OpenCode (Rune)'s setup measured 775-1,481 ms against 26-29 ms).
fn flush(root: &Path) -> usize {
    [root.to_path_buf(), root.join("bin")]
        .iter()
        .flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten())
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("dll")))
        .filter(|p| std::fs::OpenOptions::new().write(true).open(p).and_then(|f| f.sync_all()).is_ok())
        .count()
}

/// Makes a process from each of the install's programs that start from a click (the app, and the
/// uninstaller Apps & features runs) and ends it before a line of it runs: Windows Defender checks
/// a new program inside the first `CreateProcess` of it, and keeps the answer, so their first
/// starts don't wait for it. The two at once: the app's check is the long one (4.7 s here).
fn first_start(root: &Path) {
    std::thread::scope(|s| {
        for exe in [root.join(app_exe()), root.join("uninstall.exe")] {
            s.spawn(move || check(&exe));
        }
    });
}

fn check(exe: &Path) {
    let t = Instant::now();
    match Command::new(exe).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW).spawn() {
        Ok(mut child) => {
            let _ = child.kill();
            let _ = child.wait();
            log(&format!("Windows checked {} in {} ms", exe.display(), t.elapsed().as_millis()));
        }
        Err(e) => log(&format!("couldn't check {} ahead: {e}", exe.display())),
    }
}

/// Starts the installed app as its Start menu shortcut would: in the home folder, and without the
/// compatibility layer Windows gives a setup (a process started with `__COMPAT_LAYER` runs every
/// module through the shim engine).
pub fn launch(root: &Path) {
    let exe = root.join(app_exe());
    let home = std::env::var_os("USERPROFILE")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| crate::register::known_folder(&windows::Win32::UI::Shell::FOLDERID_Profile, false))
        .unwrap_or_else(|| root.to_path_buf());
    match Command::new(&exe).current_dir(home).env_remove("__COMPAT_LAYER").creation_flags(DETACHED_PROCESS).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn() {
        Ok(child) => log(&format!("started {} (pid {})", exe.display(), child.id())),
        Err(e) => log(&format!("couldn't start {}: {e}", exe.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Security (H-2): the folder to remove reaches cmd.exe only as data. Formatted into its
    /// command line, cmd expanded `%VAR%` in it: uninstalling from a folder named
    /// `a%USERNAME%b` removed the folder `arootkb` beside it instead.
    #[test]
    fn the_folder_to_remove_is_never_part_of_the_shell_command() {
        let root = Path::new(r"C:\Users\a%USERNAME%b&x\Programs\App");
        let c = removal(root);
        assert!(c.get_args().all(|a| !a.to_string_lossy().contains("%USERNAME%")), "{:?}", c.get_args().collect::<Vec<_>>());
        assert!(c.get_envs().any(|(_, v)| v == Some(root.as_os_str())));
    }

    #[test]
    fn local_app_data_falls_back_when_env_is_missing_or_empty() {
        let env_dir = PathBuf::from(r"C:\Users\alice\AppData\Local");
        let known_dir = PathBuf::from(r"D:\Profiles\alice\AppData\Local");
        let profile = PathBuf::from(r"C:\Users\alice");

        // LOCALAPPDATA wins when set and non-empty without invoking the Win32 fallback.
        assert_eq!(
            resolve_local_app_data(Some(env_dir.clone()), || panic!("known folder should not be called"), Some(profile.clone())),
            Some(env_dir)
        );

        // Missing or empty LOCALAPPDATA falls back to FOLDERID_LocalAppData.
        assert_eq!(resolve_local_app_data(None, || Some(known_dir.clone()), Some(profile.clone())), Some(known_dir.clone()));
        assert_eq!(resolve_local_app_data(Some(PathBuf::new()), || Some(known_dir.clone()), Some(profile.clone())), Some(known_dir));

        // When both LOCALAPPDATA and known folder fail, falls back to USERPROFILE\AppData\Local.
        assert_eq!(resolve_local_app_data(None, || None, Some(profile.clone())), Some(profile.join("AppData").join("Local")));
        assert_eq!(resolve_local_app_data(Some(PathBuf::new()), || Some(PathBuf::new()), Some(profile.clone())), Some(profile.join("AppData").join("Local")));

        // Nothing available returns None.
        assert_eq!(resolve_local_app_data(None, || None, None), None);
        assert_eq!(resolve_local_app_data(Some(PathBuf::new()), || None, Some(PathBuf::new())), None);
    }

    #[test]
    fn parse_args_handles_update_flags_and_defaults() {
        let defaults = parse_args(std::iter::empty::<String>());
        assert!(!defaults.silent);
        assert!(!defaults.uninstall);
        assert!(defaults.dir.is_none());
        assert!(defaults.log.is_none());
        assert!(defaults.wait_pid.is_none());
        assert!(!defaults.relaunch);
        assert!(!defaults.notify_error);
        assert!(defaults.language.is_none());
        assert!(defaults.snap.is_none());
        assert_eq!(defaults.state, "idle");
        assert!(!defaults.dark);
        assert_eq!(defaults.scale, 1.0);

        let flags = [
            "--silent",
            "--uninstall",
            "--dir",
            r"C:\Apps\Reader",
            "--log",
            r"C:\Temp\setup.log",
            "--wait-pid",
            "4321",
            "--relaunch",
            "--notify-error",
            "--language",
            "de",
            "--snap",
            r"C:\Temp\shot.png",
            "--state",
            "done",
            "--dark",
            "--scale",
            "1.5",
        ];
        let parsed = parse_args(flags.map(String::from));
        assert!(parsed.silent);
        assert!(parsed.uninstall);
        assert_eq!(parsed.dir.as_deref(), Some(Path::new(r"C:\Apps\Reader")));
        assert_eq!(parsed.log.as_deref(), Some(Path::new(r"C:\Temp\setup.log")));
        assert_eq!(parsed.wait_pid, Some(4321));
        assert!(parsed.relaunch);
        assert!(parsed.notify_error);
        assert_eq!(parsed.language.as_deref(), Some("de"));
        assert_eq!(parsed.snap.as_deref(), Some(Path::new(r"C:\Temp\shot.png")));
        assert_eq!(parsed.state, "done");
        assert!(parsed.dark);
        assert_eq!(parsed.scale, 1.5);

        let ignored = parse_args(["--wait-pid", "0", "--language", "", "--scale", "9"].map(String::from));
        assert!(ignored.wait_pid.is_none());
        assert!(ignored.language.is_none());
        assert_eq!(ignored.scale, 1.0);

        let short = parse_args(["/S"].map(String::from));
        assert!(short.silent);
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("reader-setup-{label}-{}-{n}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    struct ChildGuard(std::process::Child);

    impl Drop for ChildGuard {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn swap_programs_rolls_back_all_moved_files_on_failure() {
        let dir = TempDir::new("rollback");
        let root = dir.0.join("install");
        let staging = dir.0.join("staging");
        let cli = cli_exe();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("ocr-models")).unwrap();
        std::fs::create_dir_all(staging.join("bin")).unwrap();

        std::fs::write(root.join(app_exe()), b"app-v1").unwrap();
        std::fs::write(root.join(&cli), b"cli-v1").unwrap();
        std::fs::write(root.join("ocr-models/keep.bin"), b"model").unwrap();
        std::fs::write(staging.join(app_exe()), b"app-v2").unwrap();
        std::fs::write(staging.join(&cli), b"cli-v2").unwrap();

        // Fail when placing the second file (sorted order: bin/<cli> comes before <app>-desktop.exe).
        let fail_target = root.join(app_exe());
        let mut moves = 0usize;
        let err = swap_programs_with(&root, &staging, |from, to| {
            moves += 1;
            if to == fail_target && from.starts_with(&staging) {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "injected"));
            }
            std::fs::rename(from, to)
        })
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(moves >= 3);

        // Every original file and OCR model is intact, staging is restored, and `.old-*` is gone.
        assert_eq!(std::fs::read(root.join(app_exe())).unwrap(), b"app-v1");
        assert_eq!(std::fs::read(root.join(&cli)).unwrap(), b"cli-v1");
        assert_eq!(std::fs::read(root.join("ocr-models/keep.bin")).unwrap(), b"model");
        assert_eq!(std::fs::read(staging.join(app_exe())).unwrap(), b"app-v2");
        assert_eq!(std::fs::read(staging.join(&cli)).unwrap(), b"cli-v2");
        let backups: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .filter(|e| crate::running::backup(&e.path()))
            .collect();
        assert!(backups.is_empty(), "rollback left backup folders behind: {backups:?}");
    }

    #[test]
    fn swap_programs_replaces_files_while_cli_runs_across_consecutive_updates() {
        let dir = TempDir::new("live-cli");
        let root = dir.0.join("install");
        let cli = cli_exe();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("ocr-models")).unwrap();

        // Copy a real Windows executable to `root\bin\<cli>` and run it with `root\bin` as cwd
        // (matching `bin\darkline.exe mcp` held open by an MCP host).
        let system = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32");
        std::fs::copy(system.join("ping.exe"), root.join(&cli)).unwrap();
        std::fs::write(root.join(app_exe()), b"app-v1").unwrap();
        std::fs::write(root.join(shell_dll()), b"shell-v1").unwrap();
        std::fs::write(root.join("uninstall.exe"), b"uninst-v1").unwrap();
        std::fs::write(root.join("ocr-models/model.bin"), b"ocr-data").unwrap();

        let mut child = ChildGuard(
            Command::new(root.join(&cli))
                .args(["-n", "60", "127.0.0.1"])
                .current_dir(root.join("bin"))
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap(),
        );
        let pid = child.0.id();
        let roots = [root.clone()];

        let make_stage = |tag: &str| {
            let s = dir.0.join(format!("stage-{tag}"));
            std::fs::create_dir_all(s.join("bin")).unwrap();
            std::fs::write(s.join(app_exe()), format!("app-{tag}")).unwrap();
            std::fs::write(s.join(&cli), format!("cli-{tag}")).unwrap();
            std::fs::write(s.join(shell_dll()), format!("shell-{tag}")).unwrap();
            std::fs::write(s.join("uninstall.exe"), format!("uninst-{tag}")).unwrap();
            s
        };

        // 1. Update while `root\bin\<cli>` is actively running.
        let pids = crate::running::under(&roots);
        assert!(pids.contains(&pid), "expected running CLI pid {pid} in {pids:?}");
        assert!(crate::running::replaceable(&pids, &root));
        assert!(crate::running::close(&roots, Duration::from_secs(2), Some(&root)));
        assert!(child.0.try_wait().unwrap().is_none(), "update must not terminate running CLI");

        swap_programs(&root, &make_stage("v2")).unwrap();
        assert_eq!(std::fs::read(root.join(app_exe())).unwrap(), b"app-v2");
        assert_eq!(std::fs::read(root.join(&cli)).unwrap(), b"cli-v2");
        assert_eq!(std::fs::read(root.join(shell_dll())).unwrap(), b"shell-v2");
        assert_eq!(std::fs::read(root.join("uninstall.exe")).unwrap(), b"uninst-v2");
        assert_eq!(std::fs::read(root.join("ocr-models/model.bin")).unwrap(), b"ocr-data");
        assert!(child.0.try_wait().unwrap().is_none(), "CLI should still run after first swap");

        // Unlocked backup files (desktop exe, shell dll, uninstaller) should already be removed,
        // leaving only the still-mapped CLI image inside `.old-<id>`.
        let backups: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| crate::running::backup(p))
            .collect();
        assert_eq!(backups.len(), 1, "expected 1 backup holding running CLI: {backups:?}");
        assert!(!backups[0].join(app_exe()).exists(), "unlocked backup desktop exe should be cleaned up");
        assert!(backups[0].join(&cli).is_file(), "running CLI image should remain in backup");

        // 2. Second consecutive update while the same process is still running from `.old-<id>\bin\<cli>`.
        let pids = crate::running::under(&roots);
        assert!(pids.contains(&pid), "expected running CLI pid {pid} after first swap in {pids:?}");
        assert!(crate::running::replaceable(&pids, &root));
        assert!(crate::running::close(&roots, Duration::from_secs(2), Some(&root)));
        assert!(child.0.try_wait().unwrap().is_none());

        swap_programs(&root, &make_stage("v3")).unwrap();
        assert_eq!(std::fs::read(root.join(app_exe())).unwrap(), b"app-v3");
        assert_eq!(std::fs::read(root.join(&cli)).unwrap(), b"cli-v3");
        assert_eq!(std::fs::read(root.join("ocr-models/model.bin")).unwrap(), b"ocr-data");
        assert!(child.0.try_wait().unwrap().is_none(), "CLI should still run after second swap");

        // 3. Uninstall (`updating = None`) must still refuse while the CLI is running.
        assert!(!crate::running::close(&roots, Duration::from_millis(50), None));

        // 4. Once the CLI exits, the next update cleans up every `.old-*` backup completely.
        let _ = child.0.kill();
        let _ = child.0.wait();
        swap_programs(&root, &make_stage("v4")).unwrap();
        let remaining_backups: Vec<_> = std::fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| crate::running::backup(p))
            .collect();
        assert!(remaining_backups.is_empty(), "stale backups should be cleaned once CLI exits: {remaining_backups:?}");
    }
}
