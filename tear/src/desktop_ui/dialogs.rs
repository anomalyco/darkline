//! Real desktop dialogs across their geometry, error, language and size states, checked step by
//! step with the shared geometry and stale-error invariants.
//!
//! Every trial opens a PDF whose file name is one long unbroken token, then opens dialog surfaces
//! through the app's own entry points: Page Size and Margins, Encrypt, Properties, Reduce File
//! Size, Flatten, PDF/A, Accessibility, Export, Replace pages, tab group rename, About, the
//! tool-palette dialog, Greyscale, Watermarks, Stamps/Page numbers/Header-footer, Split and
//! Impose. A random seed mixes windows 480x360, 640x480 and 1180x816, de/ru/ja/ar
//! (RTL), 1.5x and 2x text scale, validation failures, long unbroken messages and a real
//! failed write on close. `--plant-bug` (dialog-error-below-actions) wraps the view so
//! every dialog inline error is moved under its action footer; the shared error-order invariant
//! must catch it. `--bug-name closing-dialog-leaks-edit-error` renders the unrelated sidebar
//! failure in Save Changes, reproducing the original report.

use super::{Desktop, FRAME, Pdf, Rt, snap, stream};
use crate::common;
use crate::ui_geometry::{self, HOSTILE_URL};
use reader_desktop::app::App;
use reader_desktop::edit::accessibility::{self, Pane};
use reader_desktop::edit::{crop, document, flatten, pdfa, replace_pages, tool_palette};
use reader_desktop::groups;
use reader_desktop::rune::{Cx, El, Key, KeyEvent, Mods, TextEdit};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-dialogs";
pub(super) const BUG_ORDER: &str = "dialog-error-below-actions";
pub(super) const BUG_STALE: &str = "closing-dialog-leaks-edit-error";

/// A long unbroken file name exercises titles, descriptions and the rename field.
const FIXTURE: &str = "quarterly_engineering_specification_revision_for_dialog_geometry_and_overflow_audit_0123456789.pdf";
const VIEWPORTS: [(f32, f32); 3] = [(480.0, 360.0), (640.0, 480.0), (1180.0, 816.0)];
const LOCALES: [&str; 5] = ["en", "de", "ru", "ja", "ar"];
const TEXT_SCALES: [f32; 3] = [1.0, 1.5, 2.0];

const SIZE: u8 = 0;
const MARGINS: u8 = 1;
const ENCRYPT: u8 = 2;
const PROPERTIES: u8 = 3;
const REDUCE: u8 = 4;
const FLATTEN: u8 = 5;
const PDFA: u8 = 6;
const ACCESSIBILITY: u8 = 7;
const EXPORT: u8 = 8;
const REPLACE: u8 = 9;
const RENAME: u8 = 10;
const ABOUT: u8 = 11;
const PALETTE: u8 = 12;
const GREYSCALE: u8 = 13;
const WATERMARKS: u8 = 14;
const STAMPS: u8 = 15;
const NUMBER: u8 = 16;
const HEADER_FOOTER: u8 = 17;
const SPLIT: u8 = 18;
const IMPOSE: u8 = 19;
const CLOSING: u8 = 20;
const SIGNED: u8 = 21;
const CHANGED: u8 = 22;
const FAILED: u8 = 23;
const RESULT: u8 = 24;
const SIGN: u8 = 25;
const PRINT: u8 = 26;
const IMAGES: u8 = 27;
const REDACT: u8 = 28;
const EXPORT_BUSY: u8 = 29;
const EMBEDDED_EMPTY: u8 = 30;
const EMBEDDED_COUNTING: u8 = 31;
const SURFACES: u8 = 32;
const CANCEL_KEYS: [&str; 19] = [
    "size-cancel",
    "doc-cancel",
    "flatten-cancel",
    "pdfa-cancel",
    "a11y-close",
    "a11y-cancel",
    "export-cancel",
    "replace-pages-cancel",
    "tab-group-name-cancel",
    "tool-palette-dialog-cancel",
    "about-close",
    "grey-cancel",
    "grey-close",
    "wm-cancel",
    "wm-close",
    "stamp-cancel",
    "hf-cancel",
    "split-cancel",
    "impose-cancel",
];

fn error_capable(surface: u8) -> bool {
    matches!(
        surface,
        SIZE | MARGINS
            | ENCRYPT
            | FLATTEN
            | EXPORT
            | REPLACE
            | STAMPS
            | NUMBER
            | HEADER_FOOTER
            | CLOSING
    )
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    Viewport(u8),
    Locale(u8),
    TextScale(u8),
    Open(u8),
    Fail(u8),
    Close,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    open: Option<u8>,
}

fn fixture_pdf(signed: bool) -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(
        1,
        if signed {
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [9 0 R] >> >>"
        } else {
            "<< /Type /Catalog /Pages 2 0 R >>"
        },
    );
    p.str(
        2,
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 400 500] >>",
    );
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 7 0 R >> >> /Contents 5 0 R /Annots [8 0 R] >>",
    );
    p.str(
        4,
        "<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 7 0 R >> >> /Contents 6 0 R >>",
    );
    p.str(
        5,
        stream("BT /F1 14 Tf 40 440 Td (Quarterly report) Tj ET", ""),
    );
    p.str(6, stream("BT /F1 14 Tf 40 440 Td (Second page) Tj ET", ""));
    p.str(
        7,
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>",
    );
    p.str(
        8,
        "<< /Type /Annot /Subtype /Highlight /Rect [40 430 240 460] /QuadPoints [40 460 240 460 40 430 240 430] /C [1 0.85 0.2] >>",
    );
    if signed {
        p.str(9, "<< /FT /Sig /T (Signature) /V << /Type /Sig /SubFilter /ETSI.CAdES.detached /ByteRange [0 10 20 10] /Contents <0102> >> /Type /Annot /Subtype /Widget /Rect [20 10 120 30] /P 3 0 R >>");
    }
    p.finish()
}

// ---- The planted error-order view ---------------------------------------------------------------

fn take_alerts(e: &mut El, out: &mut Vec<El>) {
    let children = std::mem::take(&mut e.children);
    for mut child in children {
        if child.role.name() == Some("alert") {
            out.push(child);
        } else {
            take_alerts(&mut child, out);
            e.children.push(child);
        }
    }
}

fn move_dialog_alerts(e: &mut El) {
    if e.role.name() == Some("dialog") {
        let mut alerts = Vec::new();
        take_alerts(e, &mut alerts);
        e.children.extend(alerts);
    } else {
        for child in &mut e.children {
            move_dialog_alerts(child);
        }
    }
}

pub(super) fn view_error_below_actions(s: &App, cx: &mut Cx<App>) -> El {
    let mut root = reader_desktop::view(s, cx);
    move_dialog_alerts(&mut root);
    root
}

pub(super) fn view_leaked_error(s: &App, cx: &mut Cx<App>) -> El {
    fn leak(el: &mut El, why: &str) {
        if matches!(el.key_ref(), Some("closing-dialog" | "signed-save-dialog")) {
            let error = reader_desktop::chrome::inline_error(
                "closing-error",
                why.into(),
                reader_desktop::chrome::kit(false),
            );
            el.children.insert(1, error);
            return;
        }
        for child in &mut el.children {
            leak(child, why);
        }
    }
    let mut root = reader_desktop::view(s, cx);
    if let Some(why) = &s.edit.error {
        leak(&mut root, why);
    }
    root
}

fn settle_dialog(rt: &mut Rt) {
    rt.invalidate();
    for _ in 0..4 {
        rt.frame(FRAME);
        rt.settle_all();
    }
}

fn live_dialog_keys(rt: &Rt) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            !e.exiting
                && !e.virtual_extent
                && e.role == "dialog"
                && e.rect[2] > 1.0
                && e.rect[3] > 1.0
        })
        .map(|e| e.key.clone().unwrap_or_else(|| e.role.to_string()))
        .collect()
}

fn has_dialog(rt: &Rt) -> bool {
    !live_dialog_keys(rt).is_empty()
}

fn surface_key(surface: u8) -> &'static str {
    match surface {
        SIZE | MARGINS => "page-size",
        ENCRYPT | PROPERTIES | REDUCE => "document",
        FLATTEN => "flatten",
        PDFA => "pdfa",
        ACCESSIBILITY => "accessibility",
        EXPORT | EXPORT_BUSY => "export",
        REPLACE => "replace-pages",
        RENAME => "tab-group-name",
        ABOUT => "about-",
        PALETTE => "tool-palette-dialog",
        GREYSCALE => "greyscale",
        WATERMARKS => "watermarks",
        STAMPS | NUMBER | HEADER_FOOTER => "stamps",
        SPLIT => "split",
        IMPOSE => "impose",
        CLOSING => "closing",
        SIGNED => "signed-save",
        CHANGED => "file-changed",
        FAILED => "save-failed",
        RESULT => "recovery-result",
        SIGN => "signature",
        PRINT => "print-options",
        IMAGES | EMBEDDED_EMPTY | EMBEDDED_COUNTING => "img-export",
        REDACT => "redact",
        _ => "",
    }
}

fn open_surface(rt: &mut Rt, surface: u8) -> Result<(), String> {
    rt.update(|app, tx| {
        app.activate(usize::from(surface == SIGNED));
        match surface {
            SIZE => crop::open_size(app, tx),
            MARGINS => crop::open_margins(app, tx),
            ENCRYPT => document::open(app, document::Which::Encrypt, tx),
            PROPERTIES => document::open(app, document::Which::Properties, tx),
            REDUCE => document::open(app, document::Which::Reduce, tx),
            FLATTEN => flatten::open(app, tx),
            PDFA => pdfa::open(app, tx),
            ACCESSIBILITY => accessibility::open(app, Pane::Repair, tx),
            EXPORT | EXPORT_BUSY => {
                reader_desktop::export::open(app, reader_desktop::export::Kind::Text);
                if surface == EXPORT_BUSY {
                    // Hold the export UI in its in-progress state without writing a file.
                    app.export.running = Some((
                        std::sync::mpsc::channel().1,
                        reader_core::CancelToken::new(),
                    ));
                }
            }
            REPLACE => replace_pages::open_dialog(app),
            RENAME => {
                app.rail.edit = Some(groups::Edit {
                    group: 1,
                    name: TextEdit::new(HOSTILE_URL),
                });
            }
            ABOUT => reader_desktop::about::open(app, tx),
            PALETTE => {
                app.edit.tp.dialog = Some(tool_palette::DialogKind::NewSet);
            }
            GREYSCALE => reader_desktop::edit::greyscale::open(app, tx),
            WATERMARKS => reader_desktop::edit::watermarks::open(app, tx),
            STAMPS => reader_desktop::edit::stamps::open(
                app,
                reader_desktop::edit::stamps::Kind::Stamp,
                tx,
            ),
            NUMBER => reader_desktop::edit::stamps::open(
                app,
                reader_desktop::edit::stamps::Kind::Number,
                tx,
            ),
            HEADER_FOOTER => reader_desktop::edit::stamps::open(
                app,
                reader_desktop::edit::stamps::Kind::HeaderFooter,
                tx,
            ),
            SPLIT => reader_desktop::edit::split_merge::open_split(app, tx),
            IMPOSE => {
                reader_desktop::edit::impose::open(app, reader_desktop::edit::impose::Mode::NUp, tx)
            }
            CLOSING | SIGNED => {
                reader_desktop::edit::rotate(app, 90);
                let i = app.active;
                if surface == SIGNED {
                    reader_desktop::edit::save_over(app, i);
                } else {
                    reader_desktop::edit::ask_before_closing(app, i);
                }
                app.edit.error = Some("Unrelated page operation failed".into());
            }
            CHANGED => reader_desktop::recovery::file_changed(app, app.active),
            FAILED => reader_desktop::recovery::save_failed(app, app.active, HOSTILE_URL),
            RESULT => app.recovery.result = Some(("Recovery".into(), HOSTILE_URL.into())),
            SIGN => reader_desktop::edit::sign::start(app),
            PRINT => reader_desktop::print::open(app, tx),
            IMAGES => reader_desktop::image_export::open_pages(app),
            EMBEDDED_EMPTY | EMBEDDED_COUNTING => {
                reader_desktop::image_export::open_pages(app);
                let images = &mut app.image_export;
                images.open = Some(reader_desktop::image_export::Mode::Embedded);
                images.counting = surface == EMBEDDED_COUNTING;
                images.count = (!images.counting).then_some((0, 0));
            }
            REDACT => {
                reader_desktop::edit::redact::add(app, 0, [10., 10., 20., 20.]);
                app.edit.rd.confirm = true;
            }
            _ => unreachable!(),
        }
    });
    settle_dialog(rt);
    let want = surface_key(surface);
    let keys = live_dialog_keys(rt);
    let opened = keys.iter().any(|k| {
        if surface == ABOUT {
            k.starts_with(want)
        } else {
            k == &format!("{want}-dialog")
        }
    });
    if !opened {
        return Err(format!(
            "surface {surface} did not open {want:?}; live dialogs={keys:?}"
        ));
    }
    Ok(())
}

/// Check the painted edge of the actual dialog viewport, including renderers that
/// store its fade on the spatial node shared by the form's draw instances.
fn check_encrypt_scroll(rt: &mut Rt) -> Result<(), String> {
    use reader_desktop::rune::render::unpack_fade;

    let element = |rt: &Rt, key: &str| {
        rt.elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .ok_or_else(|| format!("Encrypt is missing {key}"))
    };
    let viewport = element(rt, "dialog-scroll")?.rect;
    let footer = element(rt, "encrypt-ok")?.rect;
    let last = element(rt, "enc-encrypt-metadata")?;
    let bottom = viewport[1] + viewport[3];
    if last.rect[1] + last.rect[3] <= bottom + 0.5 {
        return Ok(());
    }

    let has_fade = |rt: &Rt, side: usize, y: f32| {
        let scale = rt.input_scale();
        let faded = |clip: [f32; 4], fade| {
            let (width, offset) = unpack_fade(fade);
            (clip[0] - viewport[0] * scale).abs() < 1.0
                && (clip[2] - (viewport[0] + viewport[2]) * scale).abs() < 1.0
                && (clip[side] - y * scale).abs() < 1.0
                && width[side] > 0.0
                && offset[side] < 1.0
        };
        rt.instances().iter().any(|i| {
            faded(i.clip, i.fade)
                || rt.spatial_nodes().get(i.spatial_id() as usize).is_some_and(|n| faded(n.clip, n.fade))
        })
    };
    if !has_fade(rt, 3, bottom) {
        return Err(format!("Encrypt has content below {bottom} but no bottom fade"));
    }

    rt.wheel(viewport[0] + 8.0, viewport[1] + viewport[3] / 2.0, -10000.0);
    rt.wheel_ended();
    settle_dialog(rt);
    let last = element(rt, "enc-encrypt-metadata")?;
    if last.visible[3] < last.rect[3] - 0.5 || element(rt, "encrypt-ok")?.rect != footer {
        return Err("Encrypt must reveal its last checkbox without moving the actions".into());
    }
    if !has_fade(rt, 1, viewport[1]) {
        return Err("Encrypt has content above the viewport but no top fade".into());
    }
    ui_geometry::require_clean(rt, "scrolled Encrypt")
}

fn force_error(rt: &mut Rt, surface: u8) -> Result<(), String> {
    let error = HOSTILE_URL.to_string();
    rt.update(|app, tx| match surface {
        CLOSING => {
            // A file cannot also be a directory. Force a write failure without permissions
            // assumptions, then restore the path so the same document can be retried.
            let i = app.active;
            let path = app.tabs[i].path.clone();
            app.tabs[i].path = path.with_file_name("signed.pdf").join("copy.pdf");
            reader_desktop::edit::settle(app, Some(true), tx);
            app.tabs[i].path = path;
        }
        SIZE => app.edit.cr.error = Some(error),
        MARGINS => app.edit.cr.m_top = TextEdit::new("99999999"),
        ENCRYPT => app.edit.dc.error = Some(error),
        FLATTEN => app.edit.fl.error = Some(error),
        EXPORT => app.export.error = Some(error),
        REPLACE => app.edit.rpg.error = Some(error),
        STAMPS | NUMBER | HEADER_FOOTER => app.edit.st.error = Some(error),
        _ => {}
    });
    settle_dialog(rt);
    let alerts = ui_geometry::dialog_alert_texts(&rt.elements());
    let expected = match surface {
        CLOSING => Some("closing-error"),
        ENCRYPT => Some("doc-error"),
        _ => None,
    };
    if let Some(key) = expected
        && !rt
            .elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some(key) && e.visible[3] >= 12.0)
    {
        return Err(format!("{key} is out of view"));
    }
    if alerts.is_empty() {
        return Err(format!(
            "failure state on surface {surface} showed no inline alert"
        ));
    }
    Ok(())
}

fn close_dialog(rt: &mut Rt) -> Result<(), String> {
    let closed = ui_geometry::dialog_alert_texts(&rt.elements());
    rt.key(KeyEvent {
        key: Key::Escape,
        mods: Mods::default(),
    });
    settle_dialog(rt);
    if has_dialog(rt) {
        for k in CANCEL_KEYS {
            if rt.find(k).is_some() {
                let _ = rt.try_click(k);
                settle_dialog(rt);
                break;
            }
        }
    }
    let keys = live_dialog_keys(rt);
    if !keys.is_empty() {
        return Err(format!("the dialog did not close: {keys:?}"));
    }
    let elems = rt.elements();
    let stale = ui_geometry::stale_alert_violations(&elems, &closed);
    if !stale.is_empty() {
        return Err(stale.join(" | "));
    }
    if !closed.is_empty() {
        let remaining = ui_geometry::visible_alert_texts(&elems);
        if !remaining.is_empty() {
            return Err(format!(
                "after closing a failed dialog, alerts remain: {}",
                remaining.join(" | ")
            ));
        }
    }
    ui_geometry::require_clean(rt, "after-close")?;
    Ok(())
}

fn check_configure(
    rt: &mut Rt,
    had_dialog: bool,
    had_alert: bool,
    label: &str,
) -> Result<(), String> {
    let elems = rt.elements();
    if had_dialog {
        let keys = live_dialog_keys(rt);
        if keys.is_empty() {
            return Err(format!(
                "{label}: the open dialog closed on reconfiguration"
            ));
        }
        let has_alert = !ui_geometry::dialog_alert_texts(&elems).is_empty();
        if has_alert != had_alert {
            return Err(format!(
                "{label}: inline alert presence changed from {had_alert} to {has_alert}"
            ));
        }
    } else {
        let live = ui_geometry::visible_alert_texts(&elems);
        if !live.is_empty() {
            return Err(format!(
                "{label}: alerts linger with no dialog: {}",
                live.join(" | ")
            ));
        }
    }
    ui_geometry::require_clean(rt, label)
}

fn apply(rt: &mut Rt, action: &Action) -> Result<(), String> {
    let before_elems = rt.elements();
    let had_dialog = has_dialog(rt);
    let had_alert = !ui_geometry::dialog_alert_texts(&before_elems).is_empty();
    match action {
        Action::Viewport(i) => {
            let (w, h) = *VIEWPORTS
                .get(*i as usize)
                .ok_or_else(|| format!("viewport index {i} out of range"))?;
            rt.set_viewport((w, h), 1.0);
            settle_dialog(rt);
            check_configure(
                rt,
                had_dialog,
                had_alert,
                &format!("viewport {w:.0}x{h:.0}"),
            )?;
        }
        Action::Locale(i) => {
            let tag = *LOCALES
                .get(*i as usize)
                .ok_or_else(|| format!("locale index {i} out of range"))?;
            reader_desktop::config::set("language", Some(tag));
            reader_desktop::i18n::reread();
            settle_dialog(rt);
            check_configure(rt, had_dialog, had_alert, &format!("locale {tag}"))?;
        }
        Action::TextScale(i) => {
            let scale = *TEXT_SCALES
                .get(*i as usize)
                .ok_or_else(|| format!("text scale index {i} out of range"))?;
            rt.set_system_text_scale(scale);
            settle_dialog(rt);
            check_configure(rt, had_dialog, had_alert, &format!("text scale {scale}"))?;
        }
        Action::Open(surface) => {
            if has_dialog(rt) {
                close_dialog(rt)?;
            }
            open_surface(rt, *surface)?;
            let elems = rt.elements();
            let alerts = ui_geometry::dialog_alert_texts(&elems);
            if !alerts.is_empty() {
                return Err(format!(
                    "fresh surface {surface} showed a stale alert: {}",
                    alerts.join(" | ")
                ));
            }
            ui_geometry::require_clean(rt, &format!("open/{surface}"))?;
            if *surface == ENCRYPT {
                check_encrypt_scroll(rt)?;
            }
        }
        Action::Fail(surface) => {
            if !error_capable(*surface) {
                return Err(format!("surface {surface} has no settable inline error"));
            }
            if has_dialog(rt) {
                close_dialog(rt)?;
            }
            open_surface(rt, *surface)?;
            let fresh = ui_geometry::dialog_alert_texts(&rt.elements());
            if !fresh.is_empty() {
                return Err(format!(
                    "fresh surface {surface} showed a stale alert before failing: {}",
                    fresh.join(" | ")
                ));
            }
            force_error(rt, *surface)?;
            ui_geometry::require_clean(rt, &format!("fail/{surface}"))?;
        }
        Action::Close => {
            if has_dialog(rt) {
                close_dialog(rt)?;
            }
        }
    }
    Ok(())
}

// ---- The host -----------------------------------------------------------------------------------

pub(super) struct DialogsHost;

impl Host for DialogsHost {
    type App = Desktop;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(FIXTURE);
        let signed = dir.join("signed.pdf");
        std::fs::write(&path, fixture_pdf(false))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        std::fs::write(&signed, fixture_pdf(true))
            .map_err(|e| Failure::assert(HOST, e.to_string()))?;
        let app = Desktop::start_with_bug(dir, ctx.bug.clone())?;
        app.run(move |rt| {
            reader_desktop::config::set("language", None::<&str>);
            reader_desktop::i18n::reread();
            rt.state.open_path(path);
            rt.state.open_path(signed);
            rt.state.activate(0);
            rt.state.sidebar = false;
            settle_dialog(rt);
            if rt.state.tabs.len() != 2 || rt.state.tabs.iter().any(|tab| tab.doc.is_none()) {
                return Err("dialog fixtures did not open".into());
            }
            Ok(snap(rt))
        })
        .map_err(|e| Failure::assert(HOST, e))?;
        Ok(app)
    }

    fn act(&self, app: &mut Desktop, action: Action, _: &HostCtx) -> Result<(), Failure> {
        app.run(move |rt| {
            apply(rt, &action)?;
            Ok(snap(rt))
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(HOST, e))
    }
}

pub(super) struct Dialogs;

impl Test for Dialogs {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Desktop dialogs across default, error, empty and busy states, long unbroken text, de/ru/ja/ar, text scale and desktop widths, checking geometry, alert order and stale alerts".into()),
            max_steps: Some(20),
            bug: Some(BUG_ORDER.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, DialogsHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let m = &*w.state;
        let mut c = Vec::new();
        let config_weight = if m.open.is_some() { 2 } else { 1 };
        for i in 0..VIEWPORTS.len() as u8 {
            c.push(Choice::exact(Action::Viewport(i)).weight(config_weight));
        }
        for i in 0..LOCALES.len() as u8 {
            c.push(Choice::exact(Action::Locale(i)).weight(config_weight));
        }
        for i in 0..TEXT_SCALES.len() as u8 {
            c.push(Choice::exact(Action::TextScale(i)).weight(config_weight));
        }
        if m.open.is_some() {
            c.push(Choice::exact(Action::Close).weight(8));
        } else {
            for s in 0..SURFACES {
                c.push(
                    Choice::exact(Action::Open(s)).weight(if s == CLOSING || s == SIGNED {
                        12
                    } else {
                        4
                    }),
                );
                if error_capable(s) {
                    c.push(Choice::exact(Action::Fail(s)).weight(5));
                }
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::Open(s) => {
                if *s >= SURFACES {
                    return Err(Failure::assert(HOST, format!("unknown surface {s}")));
                }
                m.open = Some(*s);
            }
            Action::Fail(s) => {
                if *s >= SURFACES || !error_capable(*s) {
                    return Err(Failure::assert(
                        HOST,
                        format!("surface {s} has no failure state"),
                    ));
                }
                m.open = Some(*s);
            }
            Action::Close => {
                m.open = None;
            }
            Action::Viewport(_) | Action::Locale(_) | Action::TextScale(_) => {}
        }
        w.send(HOST, action);
        Ok(())
    }
}
