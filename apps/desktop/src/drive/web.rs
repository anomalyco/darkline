//! Google Drive in the browser (`super`): the sign-in dialog, Drive's files opened, and saves of
//! them back to Drive, through assets/web/drive.js, imported once Drive opened the page. The
//! dialog asks before Google's sign-in window opens, since a browser lets a page open a window
//! only from a click.

use super::{File, Launch, file_name};
use crate::app::App;
use crate::brand::NAME;
use crate::chrome::Countdown;
use js_sys::{Array, Function, Promise, Reflect, Uint8Array};
use reader_i18n::t;
use rune::time::Instant;
use rune::{El, Transition, Tx};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, Toast};
use rune_theme_opencode::icons;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};

/// How long "Saved to Google Drive" stays.
const SHOWN: Duration = Duration::from_secs(4);

#[derive(Default)]
struct Drive {
    started: bool,
    /// drive.js, once imported.
    module: Option<JsValue>,
    /// The Drive user Google's sign-in is offered for (the launch's `userId`).
    user: Option<String>,
    /// What waits for the person to sign in: the dialog asks while it's here and no sign-in is
    /// under way (`signing`).
    ask: Option<Ask>,
    signing: bool,
    note: Option<Note>,
    /// The page's files that are Drive's, or go to Drive on their first save.
    places: HashMap<PathBuf, Place>,
    /// Open with's files still on their way.
    opening: usize,
    /// What drive.js finished, for `poll`.
    done: Vec<Done>,
}

struct Place {
    /// None until a new file's first save makes it.
    id: Option<String>,
    folder: Option<String>,
    keys: String,
    can_edit: bool,
    /// A save on its way, and the one after it (only the latest is kept): one at a time, so an
    /// older save never lands over a newer one and a new file's first save makes one file.
    sending: bool,
    next: Option<Vec<u8>>,
}

enum Ask {
    Open { files: Vec<File>, exported: bool },
    /// A save that needs a sign-in (the first, or the token's hour is up): its bytes wait here.
    Save { path: PathBuf, bytes: Vec<u8> },
}

enum Note {
    Busy(String),
    Saved(Countdown),
    ReadOnly(String),
    Failed { title: String, why: String, retry: Option<Retry> },
}

#[derive(Clone)]
enum Retry {
    Open(Vec<File>, bool),
    Save(PathBuf),
}

/// drive.js's failure: its code (`cancelled`, `signIn`, `notPdf`, `failed`) and its words.
type Failure = (String, String);

enum Done {
    Loaded(Result<JsValue, Failure>),
    SignedIn(Result<(), Failure>),
    Opened { file: File, exported: bool, got: Result<(String, bool, Vec<u8>), Failure> },
    Sent { path: PathBuf, bytes: Vec<u8>, got: Result<String, Failure> },
}

thread_local! {
    static DRIVE: RefCell<Drive> = RefCell::new(Drive::default());
}

fn with<R>(f: impl FnOnce(&mut Drive) -> R) -> R {
    DRIVE.with(|d| f(&mut d.borrow_mut()))
}

fn finish(done: Done) {
    with(|d| d.done.push(done));
    crate::boot::wake();
}

fn failure(e: JsValue) -> Failure {
    let field = |name: &str| Reflect::get(&e, &JsValue::from_str(name)).ok().and_then(|v| v.as_string());
    (field("code").unwrap_or_else(|| "failed".into()), field("message").or_else(|| e.as_string()).unwrap_or_default())
}

/// drive.js's `name`, called now (a sign-in has to start inside the click), its promise awaited later.
fn call(name: &str, args: &[JsValue]) -> Result<JsFuture, Failure> {
    let module = with(|d| d.module.clone()).ok_or_else(|| ("failed".to_string(), "drive.js isn't loaded".to_string()))?;
    let f: Function = Reflect::get(&module, &JsValue::from_str(name)).ok().and_then(|f| f.dyn_into().ok()).ok_or_else(|| ("failed".to_string(), format!("drive.js has no {name}")))?;
    let value = f.apply(&JsValue::UNDEFINED, &args.iter().collect::<Array>()).map_err(failure)?;
    Ok(JsFuture::from(Promise::resolve(&value)))
}

fn now(name: &str) -> Option<JsValue> {
    let module = with(|d| d.module.clone())?;
    let f: Function = Reflect::get(&module, &JsValue::from_str(name)).ok()?.dyn_into().ok()?;
    f.call0(&JsValue::UNDEFINED).ok()
}

fn signed_in() -> bool {
    now("signedIn").and_then(|v| v.as_bool()).unwrap_or(false)
}

fn opt(s: &Option<String>) -> JsValue {
    s.as_deref().map_or(JsValue::NULL, JsValue::from_str)
}

fn shown_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The launch, read once at the first frame; then what drive.js finished, and the toast's time.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = !with(|d| std::mem::replace(&mut d.started, true)) && start(s);
    for done in with(|d| std::mem::take(&mut d.done)) {
        settle(s, done);
        changed = true;
    }
    tick(tx) || changed
}

fn start(s: &mut App) -> bool {
    let search = Reflect::get(&js_sys::global(), &JsValue::from_str("location")).and_then(|l| Reflect::get(&l, &JsValue::from_str("search"))).ok().and_then(|v| v.as_string()).unwrap_or_default();
    let Some(launch) = super::launch(&search) else { return false };
    match launch {
        Launch::Open { files, exported, user } => with(|d| {
            d.user = user;
            d.ask = Some(Ask::Open { files, exported });
        }),
        Launch::Create { folder, keys, user } => {
            // New: a blank PDF at once, New blank's; signing in waits for its first save.
            crate::start::new_blank(s);
            if let Some(tab) = s.tab() {
                let path = tab.path.clone();
                with(|d| d.places.insert(path, Place { id: None, folder, keys, can_edit: true, sending: false, next: None }));
            }
            with(|d| d.user = user);
        }
    }
    spawn_local(async {
        let got = JsFuture::from(crate::web_assets::import("./drive.js")).await.map_err(failure);
        finish(Done::Loaded(got));
    });
    true
}

fn settle(s: &mut App, done: Done) {
    match done {
        Done::Loaded(Ok(module)) => {
            with(|d| d.module = Some(module));
            // A new file is open: a reload shouldn't make another.
            if with(|d| d.ask.is_none()) {
                now("forget");
            }
            let user = with(|d| d.user.clone());
            if let Ok(ready) = call("prepare", &[opt(&user)]) {
                spawn_local(async move {
                    if let Err(e) = ready.await {
                        tracing::warn!("Google's sign-in didn't load: {}", failure(e).1);
                    }
                });
            }
        }
        Done::Loaded(Err((_, why))) => with(|d| {
            d.ask = None;
            d.places.clear();
            d.note = Some(Note::Failed { title: t::drive_unreachable().into(), why, retry: None });
        }),
        Done::SignedIn(Ok(())) => {
            let ask = with(|d| {
                d.signing = false;
                d.ask.take()
            });
            if let Some(ask) = ask {
                run(ask);
            }
        }
        Done::SignedIn(Err((code, why))) => with(|d| {
            // The dialog again: the person can sign in or cancel.
            d.signing = false;
            if code != "cancelled" {
                d.note = Some(Note::Failed { title: t::drive_unreachable().into(), why, retry: None });
            }
        }),
        Done::Opened { file, exported, got: Ok((name, can_edit, bytes)) } => {
            // Drive's PDF of a Google Docs file can't be saved back over it.
            let can_edit = can_edit && !exported;
            let name = file_name(&name, t::untitled());
            let path = crate::files::hold(&name, bytes);
            let last = with(|d| {
                d.opening = d.opening.saturating_sub(1);
                if !can_edit {
                    d.note = Some(Note::ReadOnly(name));
                } else if d.opening == 0 && matches!(d.note, Some(Note::Busy(_))) {
                    d.note = None;
                }
                d.places.insert(path.clone(), Place { id: Some(file.id), folder: None, keys: file.keys, can_edit, sending: false, next: None });
                d.opening == 0
            });
            s.open_path(path);
            if last {
                now("forget");
            }
        }
        Done::Opened { file, exported, got: Err((code, why)) } => with(|d| {
            d.opening = d.opening.saturating_sub(1);
            if code == "signIn" {
                d.note = None;
                d.ask = Some(Ask::Open { files: vec![file], exported });
                return;
            }
            let (why, retry) = if code == "notPdf" { (t::drive_not_pdf(why), None) } else { (why, Some(Retry::Open(vec![file], exported))) };
            d.note = Some(Note::Failed { title: t::drive_open_failed().into(), why, retry });
        }),
        Done::Sent { path, bytes, got } => sent(s, path, bytes, got),
    }
}

fn sent(s: &mut App, path: PathBuf, bytes: Vec<u8>, got: Result<String, Failure>) {
    // Drive's answer is the file's ID, which later saves put in their paths: Drive's alphabet only.
    let got = got.and_then(|id| if super::valid(&id) { Ok(id) } else { Err(("failed".into(), format!("Drive answered with no file ID: {id:?}"))) });
    let next = with(|d| {
        let place = d.places.get_mut(&path)?;
        place.sending = false;
        let next = place.next.take();
        match &got {
            Ok(id) => {
                place.id = Some(id.clone());
                if next.is_none() {
                    d.note = Some(Note::Saved(Countdown::new(SHOWN, Instant::now())));
                }
            }
            Err((code, _)) if code == "signIn" => {
                d.note = None;
                d.ask = Some(Ask::Save { path: path.clone(), bytes: next.unwrap_or(bytes) });
                return None;
            }
            Err((_, why)) => {
                d.note = Some(Note::Failed { title: t::drive_save_failed(shown_name(&path)), why: why.clone(), retry: Some(Retry::Save(path.clone())) });
                return None;
            }
        }
        next
    });
    match (got, next) {
        (Ok(_), Some(next)) => upload(path, next),
        (Err((code, _)), _) if code != "signIn" => crate::edit::not_saved(s, &path),
        _ => {}
    }
}

fn run(ask: Ask) {
    match ask {
        Ask::Open { files, exported } => {
            with(|d| {
                d.opening += files.len();
                d.note = Some(Note::Busy(t::drive_opening().into()));
            });
            for file in files {
                let started = call("open", &[JsValue::from_str(&file.id), JsValue::from_str(&file.keys), JsValue::from_bool(exported)]);
                spawn_local(async move {
                    let got = match started {
                        Ok(p) => p.await.map_err(failure).and_then(|v| {
                            let field = |n: &str| Reflect::get(&v, &JsValue::from_str(n)).unwrap_or(JsValue::UNDEFINED);
                            let bytes = field("bytes").dyn_into::<Uint8Array>().map_err(|_| ("failed".to_string(), "no bytes".to_string()))?.to_vec();
                            Ok((field("name").as_string().unwrap_or_default(), field("canEdit").as_bool().unwrap_or(false), bytes))
                        }),
                        Err(e) => Err(e),
                    };
                    finish(Done::Opened { file, exported, got });
                });
            }
        }
        Ask::Save { path, bytes } => upload(path, bytes),
    }
}

/// What the dialog's waiting for, unless it can go now.
fn go(ask: Ask) {
    if signed_in() {
        run(ask);
    } else {
        with(|d| d.ask = Some(ask));
    }
}

fn upload(path: PathBuf, bytes: Vec<u8>) {
    let place = with(|d| {
        let p = d.places.get_mut(&path)?;
        if p.sending {
            return Some(None);
        }
        p.sending = true;
        Some(Some((p.id.clone(), p.folder.clone(), p.keys.clone())))
    });
    let (id, folder, keys) = match place {
        None => return,
        // One on its way: this one goes after it.
        Some(None) => {
            with(|d| {
                if let Some(p) = d.places.get_mut(&path) {
                    p.next = Some(bytes);
                }
            });
            return;
        }
        Some(Some(p)) => p,
    };
    let name = shown_name(&path);
    with(|d| d.note = Some(Note::Busy(t::drive_saving(&name))));
    let started = call("upload", &[opt(&id), opt(&folder), JsValue::from_str(&keys), JsValue::from_str(&name), Uint8Array::from(&bytes[..]).into()]);
    spawn_local(async move {
        let got = match started {
            Ok(p) => p.await.map(|v| v.as_string().unwrap_or_default()).map_err(failure),
            Err(e) => Err(e),
        };
        finish(Done::Sent { path, bytes, got });
    });
}

/// A save of `path` (files/memory.rs, `deliver`): to Drive when it's a Drive file the person may
/// change, the sign-in asked first when the page has no token. False for any other file.
pub fn send(path: &Path, bytes: &[u8]) -> bool {
    if !writable(path) {
        return false;
    }
    let sending = with(|d| d.places.get(path).is_some_and(|p| p.sending));
    if sending { upload(path.to_path_buf(), bytes.to_vec()) } else { go(Ask::Save { path: path.to_path_buf(), bytes: bytes.to_vec() }) }
    true
}

/// Whether saves of `path` go to Drive.
pub fn writable(path: &Path) -> bool {
    with(|d| d.places.get(path).is_some_and(|p| p.can_edit))
}

/// Whether `path` is Drive's New's file, which its first save makes in Drive.
pub fn new_place(path: &Path) -> bool {
    with(|d| d.places.get(path).is_some_and(|p| p.can_edit && p.id.is_none()))
}

/// Saves on their way to Drive, or waiting for a sign-in: leaving the page now would lose them.
pub fn sending() -> bool {
    with(|d| matches!(d.ask, Some(Ask::Save { .. })) || d.places.values().any(|p| p.sending))
}

/// Save of a Drive file the person can only view goes to this device instead: the toast says why.
pub fn saving_copy(path: &Path) {
    with(|d| {
        if d.places.get(path).is_some_and(|p| !p.can_edit) {
            d.note = Some(Note::ReadOnly(shown_name(path)));
        }
    });
}

fn sign_in(_: &mut App) {
    match call("signIn", &[]) {
        Ok(p) => {
            with(|d| d.signing = true);
            spawn_local(async move { finish(Done::SignedIn(p.await.map(|_| ()).map_err(failure))) });
        }
        Err((_, why)) => with(|d| d.note = Some(Note::Failed { title: t::drive_unreachable().into(), why, retry: None })),
    }
}

fn cancel(s: &mut App) {
    match with(|d| d.ask.take()) {
        // The start screen, and a reload starts there too.
        Some(Ask::Open { .. }) => {
            now("forget");
        }
        Some(Ask::Save { path, .. }) => crate::edit::not_saved(s, &path),
        None => {}
    }
}

fn retry(s: &mut App, what: Retry) {
    with(|d| d.note = None);
    match what {
        Retry::Open(files, exported) => go(Ask::Open { files, exported }),
        Retry::Save(path) => {
            if let Some(i) = s.tabs.iter().position(|t| t.path == path) {
                crate::edit::save(s, i, None);
            }
        }
    }
}

fn tick(tx: &mut Tx) -> bool {
    let Some(until) = with(|d| match &d.note {
        Some(Note::Saved(c)) => c.until,
        _ => None,
    }) else {
        return false;
    };
    let now = Instant::now();
    if now >= until {
        with(|d| d.note = None);
        return true;
    }
    tx.wake_after(until - now);
    false
}

/// Before Google's sign-in window: what it's for, Sign in with Google and Cancel.
pub fn dialog(_: &App, k: &Kit, layer: &mut Vec<El>) {
    let asked = with(|d| match (&d.ask, d.signing) {
        (Some(Ask::Open { .. }), false) => Some((t::drive_open_title().to_string(), t::drive_open_about(NAME))),
        (Some(Ask::Save { path, .. }), false) => Some((t::drive_save_title(shown_name(path)), t::drive_save_about().to_string())),
        _ => None,
    });
    let Some((title, about)) = asked else { return };
    let actions = rune::row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .child(rune::el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(cancel).build(k).key("drive-cancel"))
        .child(Button::new(t::drive_sign_in()).variant(ButtonVariant::Submit).shortcut("↩").on_press(sign_in).build(k).key("drive-sign-in").default_button());
    Dialog::new("drive", title).close_button(false).description(about).width(420.0).fit().open(true).on_close(cancel).child(actions).build(k, layer);
}

/// Drive's toast, bottom right where the others show: opening or saving, saved, view only, or
/// what failed.
pub fn toast(_: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    let close = |_: &mut App| with(|d| d.note = None);
    let toast = with(|d| {
        Some(match d.note.as_ref()? {
            Note::Busy(words) => Toast::new("drive-toast", words.clone()).wrap_title(true).lead(rune_kit::Spinner::new().size(14.0).color(crate::chrome::progress(k, k.c.text_muted)).build(k)).build(k),
            Note::Saved(c) => Toast::new("drive-toast", t::drive_saved())
                .lead(rune::icon(&icons::CIRCLE_CHECK, 16.0).color(crate::chrome::progress(k, k.c.icon_base)))
                .on_close(close)
                .build(k)
                // The kit's toast is 320 pt wide, its corners 8.
                .child(c.line("drive-toast-time", 320.0, 8.0, k))
                .on_hover_change(|_: &mut App, over: bool, tx: &mut Tx| {
                    with(|d| {
                        if let Some(Note::Saved(c)) = d.note.as_mut() {
                            c.hover(over, tx);
                        }
                    })
                }),
            Note::ReadOnly(name) => Toast::new("drive-toast", t::drive_read_only(name)).wrap_title(true).icon(k, &icons::LOCK).description(t::drive_read_only_about()).on_close(close).build(k),
            Note::Failed { title, why, retry: again } => {
                let toast = Toast::new("drive-toast", title.clone()).wrap_title(true).lead(rune::icon(&icons::WARNING, 16.0).color(k.c.danger.fg)).description(why.clone()).on_close(close);
                match again.clone() {
                    Some(what) => toast.action(k, t::drive_try_again(), true, move |s: &mut App, _: &mut Tx| retry(s, what.clone())),
                    None => toast,
                }
                .build(k)
            }
        })
    })?;
    let toast = toast.transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}