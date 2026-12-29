//! Signing a copy and inspecting it through the desktop commands, form widgets and dialogs.
//! The host answers Rune's native pickers with the CLI's test identity and a trial-local PDF.
//!
//! Randomized certificate placement previews drive the real certificate options dialog and the
//! placement overlay/cursor over rotated, cropped, light, dark and custom-themed pages: preview
//! pixels and polarity, clamping and bounds, gutter hiding, metadata/details/artwork edits,
//! Escape and tab-switch cancellation, and exact parity with the saved copy's signature widget.
//! By --bug-name, desktop-ui-cert-preview-missing simulates the pre-fix crosshair-only placement
//! (no preview), desktop-ui-cert-preview-bounds shifts the preview rect from the click rect, and
//! desktop-ui-eutl-badge-when-off keeps the QES badge visible while the EU Trusted List is off.
//! The Cloud keychain scenario drives opt-in session storage through the real Rune dialog and the
//! in-memory keychain: default OFF keeps tokens in memory and out of plaintext files, opt-in stores
//! only the refresh token (or access token), restores and rotates it, disconnect and provider
//! removal delete it, transient errors keep it, revoked tokens purge it, and an unavailable
//! keychain still signs in with a calm non-blocking notice. By --bug-name,
//! csc-keychain-persists-when-unchecked writes a session even with the checkbox off,
//! csc-keychain-survives-disconnect keeps the entry after Disconnect, and
//! csc-keychain-drops-rotated-refresh fails to store a refreshed rotating token.
use super::{Desktop, FRAME, Pdf, Rt, Snap, WINDOW, field_index, page, page_text, settle, stream};
use crate::common;
use crate::ui_geometry;
use reader_core::{PagePreset, PageTheme};
use reader_desktop::rune::{Cursor, Env, FileDialogKind, Key, KeyEvent, Mods, Tx};
use reader_ops::Bytes;
use reader_ops::edit::{self, annots, certificate, forms};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, g};

const HOST: &str = "desktop-ui-signatures";
const BUG: &str = "desktop-ui-signed-copy-in-background";
const BUG_PREVIEW_MISSING: &str = "desktop-ui-cert-preview-missing";
const BUG_PREVIEW_BOUNDS: &str = "desktop-ui-cert-preview-bounds";
const BUG_EUTL_BADGE_WHEN_OFF: &str = "desktop-ui-eutl-badge-when-off";
const BUG_HIDES_INELIGIBLE: &str = "desktop-ui-hides-ineligible-cert";
const BUG_ALLOWS_UNMARKED_OFF: &str = "desktop-ui-allows-unmarked-cert-off";
const BUG_KEYCHAIN_UNCHECKED: &str = "csc-keychain-persists-when-unchecked";
const BUG_KEYCHAIN_DISCONNECT: &str = "csc-keychain-survives-disconnect";
const BUG_KEYCHAIN_ROTATE: &str = "csc-keychain-drops-rotated-refresh";
static CAPTURED_KEYCHAIN_SHOTS: AtomicBool = AtomicBool::new(false);
const ORIGINAL: &str = "approval.pdf";
const FILLED: &str = "filled.pdf";
const COPY: &str = "approved.pdf";
const REASON: &str = "Reviewed";
// A right-to-left mark flips a paragraph shown with automatic direction. The PDF keeps
// what was typed; the panel shows the reason without it.
const TYPED_REASON: &str = "\u{200F}Reviewed";

pub(super) struct Signatures;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) enum Action {
    FillAndSave,
    Sign,
    SignField,
    PickFile,
    PickPem,
    Local,
    CancelPicker,
    WrongPassword,
    Unlock,
    ChangeIdentity,
    Reason,
    Certify(u8),
    ToggleTimestamp,
    CancelSave,
    FailSave(bool),
    SaveCopy,
    CancelSigning,
    SwitchTab,
    ShowSignatures,
    Toolbar,
    HideSignatures,
    InspectField,
    InspectRow,
    ViewCertificate,
    ChooseRoot,
    ClearRoot,
    ViewVersion,
    TurnPage,
    Back,
    Close,
    // Fixed sequences from the trial's first step, each ending the trial: a failed save
    // re-placed and then left for another tab; an encrypted document asked to be signed;
    // an inline validation error cleared by editing, and not kept as a failed-save retry.
    RetryAfterPlacing,
    EncryptedRefused,
    InvalidDetailsError,
    // Fixed checks for Cloud provider validation, the keychain session lifecycle and the
    // Signature Inspector's EU Trusted List.
    CloudCertificate,
    CloudKeychain,
    EutlInspector,
    // Non-document signing opt-in: visible, locked while off, reloads on opt-in, sorts mixed bundles.
    NonDocumentCert,
    // A randomized certificate placement preview scenario from the initial document screen.
    PreviewPlacement(PreviewCase),
}

/// The randomized dimensions of one certificate placement preview scenario.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub(super) struct PreviewCase {
    /// 0 details only, 1 artwork only, 2 artwork and details.
    mode: u8,
    /// /Rotate in quarter turns.
    rotation: u8,
    cropped: bool,
    /// 0 Original, 1 Sepia, 2 Sage, 3 Night, 4 NightInverted, 5 Custom light, 6 Custom dark
    /// (keep images), 7 Custom dark (invert images).
    theme: u8,
    /// 0 = 50%, 1 = 100%, 2 = 200%.
    zoom: u8,
    edge: bool,
    corner: u8,
    reason: u8,
    location: u8,
    /// 0 place+save, 1 toggle details and re-place, 2 edit reason/location and re-place,
    /// 3 switch artwork and re-place, 4 Escape cancel, 5 switch-tab cancel.
    outcome: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
enum Screen {
    #[default]
    Document,
    Source,
    Credentials,
    Options,
    List,
    Details,
    Certificate,
    Version,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
enum Provider {
    #[default]
    Pkcs12,
    Pem,
    Local,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub(super) struct Model {
    screen: Screen,
    field: bool,
    provider: Provider,
    certify: Option<u8>,
    bad_password: bool,
    reason: bool,
    timestamp: bool,
    failed: bool,
    rewritten: bool,
    appended: bool,
    saved: bool,
    on_copy: bool,
    root: bool,
    second_page: bool,
    scenario: Option<Action>,
}

impl Test for Signatures {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "Certificate signing from a command or field, cancellation, retry, saved copy, signatures, trust and signed pages".into(),
            ),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Signatures)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m = &*w.state;
        if m.scenario.is_some() {
            return Vec::new();
        }
        let mut choices = match m.screen {
            Screen::Document if !m.saved => {
                vec![Choice::exact(Sign).weight(4), Choice::exact(SignField).weight(5), Choice::exact(ShowSignatures).weight(2)]
            }
            Screen::Document => {
                let mut c = vec![Choice::exact(ShowSignatures).weight(5), Choice::exact(SwitchTab).weight(2)];
                if m.on_copy {
                    c.push(Choice::exact(Toolbar).weight(3));
                }
                if m.on_copy && m.field {
                    c.push(Choice::exact(InspectField).weight(4));
                }
                c
            }
            Screen::Source => vec![
                Choice::exact(PickFile).weight(7),
                Choice::exact(PickPem).weight(3),
                Choice::exact(Local).weight(3),
                Choice::exact(CancelPicker),
                Choice::exact(CancelSigning),
            ],
            Screen::Credentials if m.provider != Provider::Pkcs12 => vec![Choice::exact(Unlock).weight(8), Choice::exact(CancelSigning)],
            Screen::Credentials => {
                vec![Choice::exact(Unlock).weight(8), Choice::exact(WrongPassword).weight(3), Choice::exact(CancelSigning)]
            }
            // Exercise the server controls without ever contacting a timestamp service.
            Screen::Options if m.timestamp => vec![Choice::exact(ToggleTimestamp).weight(5), Choice::exact(CancelSigning)],
            Screen::Options => {
                let mut c = vec![
                    Choice::exact(SaveCopy).weight(9),
                    Choice::exact(CancelSave).weight(2),
                    Choice::exact(ChangeIdentity),
                    Choice::exact(ToggleTimestamp).weight(2),
                    Choice::exact(CancelSigning),
                ];
                if m.certify.is_none() {
                    for permission in 1..=3 {
                        c.push(Choice::exact(Certify(permission)).weight(2));
                    }
                }
                if !m.reason {
                    c.push(Choice::exact(Reason).weight(8));
                }
                c
            }
            Screen::List if !m.on_copy => vec![Choice::exact(Close)],
            Screen::List => vec![Choice::exact(InspectRow).weight(7), Choice::exact(Close)],
            Screen::Details => vec![
                Choice::exact(ViewCertificate).weight(5),
                Choice::exact(ViewVersion).weight(4),
                Choice::exact(Back),
                Choice::exact(Close),
            ],
            Screen::Certificate => vec![
                Choice::exact(if m.root { ClearRoot } else { ChooseRoot }).weight(4),
                Choice::exact(Back).weight(3),
                Choice::exact(Close),
            ],
            Screen::Version => vec![Choice::exact(TurnPage).weight(3), Choice::exact(Back).weight(4)],
        };
        if m.screen == Screen::Document && ((!m.saved && !m.rewritten) || (m.on_copy && !m.appended && matches!(m.certify, Some(2 | 3)))) {
            choices.push(Choice::exact(FillAndSave).weight(6));
        }
        if m.screen == Screen::Options && !m.timestamp && !m.failed {
            choices.push(Choice::exact(FailSave(false)).weight(3));
            choices.push(Choice::exact(FailSave(true)).weight(2));
        }
        if matches!(m.screen, Screen::List | Screen::Details | Screen::Certificate) {
            choices.push(Choice::exact(HideSignatures));
            if m.saved {
                choices.push(Choice::exact(SwitchTab));
            }
        }
        if m.screen == Screen::Document && !m.saved && !m.rewritten && !m.failed {
            choices.extend(
                [RetryAfterPlacing, EncryptedRefused, InvalidDetailsError, CloudCertificate, EutlInspector, NonDocumentCert]
                    .map(Choice::exact),
            );
            choices.push(Choice::exact(CloudKeychain).weight(6));
            choices.push(
                Choice::generated(
                    "preview-placement",
                    g::object([(
                        "PreviewPlacement",
                        g::object([
                            ("mode", g::int(0, 2)),
                            ("rotation", g::int(0, 3)),
                            ("cropped", g::boolean()),
                            ("theme", g::int(0, 7)),
                            ("zoom", g::int(0, 2)),
                            ("edge", g::boolean()),
                            ("corner", g::int(0, 3)),
                            ("reason", g::int(0, 3)),
                            ("location", g::int(0, 3)),
                            ("outcome", g::int(0, 5)),
                        ]),
                    )]),
                )
                .weight(12),
            );
        }
        choices
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        use Action::*;
        let m = &mut *w.state;
        match action {
            FillAndSave if m.on_copy => m.appended = true,
            FillAndSave => m.rewritten = true,
            FailSave(_) => m.failed = true,
            ChangeIdentity => m.failed = false,
            Sign | SignField => m.field = matches!(action, SignField),
            PickPem => m.provider = Provider::Pem,
            Local => m.provider = Provider::Local,
            WrongPassword => m.bad_password = true,
            Certify(level) => {
                m.failed = false;
                m.certify = Some(level);
            }
            Unlock => m.bad_password = false,
            Reason => m.reason = true,
            ToggleTimestamp => {
                m.failed = false;
                m.timestamp = !m.timestamp;
            }
            SaveCopy => {
                m.failed = false;
                m.saved = true;
                m.on_copy = true;
            }
            CancelSigning => *m = Model { rewritten: m.rewritten, ..Default::default() },
            SwitchTab => {
                m.on_copy = !m.on_copy;
                m.root = false;
            }
            ChooseRoot => m.root = true,
            ClearRoot | Close | HideSignatures => m.root = false,
            ViewVersion => m.second_page = false,
            TurnPage => m.second_page = !m.second_page,
            RetryAfterPlacing | EncryptedRefused | InvalidDetailsError | CloudCertificate | CloudKeychain | EutlInspector | NonDocumentCert | PreviewPlacement(_) => m.scenario = Some(action),
            _ => {}
        }
        m.screen = match action {
            Sign | SignField | CancelPicker => Screen::Source,
            PickFile | PickPem | Local | ChangeIdentity | WrongPassword => Screen::Credentials,
            Unlock | Reason | Certify(_) | ToggleTimestamp | CancelSave | FailSave(_) => Screen::Options,
            FillAndSave | SaveCopy | CancelSigning | SwitchTab | Close | HideSignatures => Screen::Document,
            ShowSignatures | Toolbar => Screen::List,
            InspectRow | InspectField => Screen::Details,
            ViewCertificate | ChooseRoot | ClearRoot => Screen::Certificate,
            ViewVersion | TurnPage => Screen::Version,
            Back if m.screen == Screen::Details => Screen::List,
            Back => Screen::Details,
            RetryAfterPlacing | EncryptedRefused | InvalidDetailsError | CloudCertificate | CloudKeychain | EutlInspector | NonDocumentCert | PreviewPlacement(_) => Screen::Document,
        };
        w.send(HOST, (action, *w.state));
        Ok(())
    }
}

fn approval() -> Vec<u8> {
    let mut pdf = Pdf::new();
    pdf.str(1, "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [8 0 R 9 0 R] >> >>");
    pdf.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    pdf.str(3, page(600.0, 800.0, 7, 5, &[8, 9]));
    pdf.str(4, page(600.0, 800.0, 7, 6, &[]));
    pdf.str(5, stream(&page_text("Approval"), ""));
    pdf.str(6, stream(&page_text("Appendix"), ""));
    pdf.str(7, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    pdf.str(8, "<< /Type /Annot /Subtype /Widget /FT /Sig /T (Approval) /Rect [60 550 300 630] /P 3 0 R /F 4 >>");
    pdf.str(9, "<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /V /Off /Rect [60 490 82 512] /P 3 0 R /F 4 /AS /Off /AP << /N << /Yes 10 0 R /Off 11 0 R >> >> >>");
    pdf.str(10, stream("0 g 2 2 18 18 re f", "/Type /XObject /Subtype /Form /BBox [0 0 22 22]"));
    pdf.str(11, stream("", "/Type /XObject /Subtype /Form /BBox [0 0 22 22]"));
    pdf.finish()
}

impl Host for Signatures {
    type App = Desktop;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        reader_desktop::test_keychain::reset_memory();
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(ORIGINAL);
        common::ok(HOST, std::fs::write(&path, approval()))?;
        let desktop = Desktop::start(dir)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                rt.state.open_path(path);
                settle(rt);
                Ok(Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(&self, app: &mut Desktop, (action, m): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        let dir = app.dir.clone();
        let planted = ctx.bug.as_deref() == Some(BUG);
        let empty_pane = ctx.bug.as_deref() == Some("signature-empty-pane");
        let preview_missing = ctx.bug.as_deref() == Some(BUG_PREVIEW_MISSING);
        let preview_bounds = ctx.bug.as_deref() == Some(BUG_PREVIEW_BOUNDS);
        let eutl_badge_when_off = ctx.bug.as_deref() == Some(BUG_EUTL_BADGE_WHEN_OFF);
        let hides_ineligible = ctx.bug.as_deref() == Some(BUG_HIDES_INELIGIBLE);
        let allows_unmarked_off = ctx.bug.as_deref() == Some(BUG_ALLOWS_UNMARKED_OFF);
        let keychain_bugs = KeychainBugs {
            unchecked: ctx.bug.as_deref() == Some(BUG_KEYCHAIN_UNCHECKED),
            disconnect: ctx.bug.as_deref() == Some(BUG_KEYCHAIN_DISCONNECT),
            rotate: ctx.bug.as_deref() == Some(BUG_KEYCHAIN_ROTATE),
        };
        let fail_label = match action {
            Action::PreviewPlacement(_) => format!("{HOST}/PreviewPlacement"),
            _ => format!("{HOST}/{action:?}"),
        };
        app.run(move |rt| {
            if hides_ineligible || allows_unmarked_off {
                non_document_cert(rt, &dir, hides_ineligible, allows_unmarked_off)?;
            } else {
                match action {
                    Action::RetryAfterPlacing => retry_after_placing(rt, &dir)?,
                    Action::EncryptedRefused => encrypted_refused(rt, &dir)?,
                    Action::InvalidDetailsError => invalid_details_error(rt, &dir)?,
                    Action::PreviewPlacement(case) => preview_placement(rt, &dir, case, preview_missing, preview_bounds)?,
                    Action::CloudCertificate => cloud_certificate(rt, &dir)?,
                    Action::CloudKeychain => cloud_keychain(rt, &dir, keychain_bugs)?,
                    Action::EutlInspector => eutl_inspector(rt, &dir, eutl_badge_when_off)?,
                    Action::NonDocumentCert => non_document_cert(rt, &dir, false, false)?,
                    _ => perform(rt, action, &dir, empty_pane)?,
                }
                if planted && matches!(action, Action::SaveCopy) {
                    // The copy opened, but the user is still looking at the unsigned original.
                    rt.state.activate(0);
                    settle(rt);
                }
            }
            check(rt, &dir, action, m)?;
            Ok(Snap::default())
        })
        .map_err(|e| Failure::assert(fail_label, e))?;
        Ok(())
    }
}

fn command(rt: &mut Rt, id: &str) -> Result<(), String> {
    let cmd = reader_desktop::commands::by_id(id).ok_or_else(|| format!("no command {id}"))?;
    if !cmd.is_enabled(&rt.state) {
        return Err(format!("command {id} unavailable"));
    }
    cmd.run(&mut rt.state, &mut Tx::default());
    settle(rt);
    Ok(())
}

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    Ok(())
}

fn type_into(rt: &mut Rt, key: &str, text: &str) -> Result<(), String> {
    click(rt, key)?;
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    settle(rt);
    Ok(())
}

fn choose(rt: &mut Rt, kind: FileDialogKind, ext: &str, path: Option<PathBuf>) -> Result<(), String> {
    let (actual, options) = rt.file_dialog().ok_or("no file picker")?;
    if actual != kind || !options.filters.iter().any(|(_, exts)| exts.iter().any(|e| e == ext)) {
        return Err(format!("expected {kind:?} for {ext}, got {actual:?} {:?}", options.filters));
    }
    rt.resolve_file_dialog(path).map_err(|e| e.to_string())?;
    settle(rt);
    Ok(())
}

// Signing, verification and preview rendering run on the app's workers. Pump the real
// window until it publishes their result rather than assuming a frame count or a delay.
fn until(rt: &mut Rt, done: impl Fn(&Rt) -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !done(rt) {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if rt.find("signature-error").is_some() || rt.find("signature-page-error").is_some() {
            return Err("signature panel reported a failure".into());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err("signature job did not finish".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    Ok(())
}

fn check_compare_first_frame(rt: &Rt, planted: bool) -> Result<(), String> {
    let elements = rt.elements();
    let keys = ["signature-signed-page", "signature-current-page"];
    let mut local = [[0.0_f32; 4]; 2];
    for (side, key) in keys.into_iter().enumerate() {
        let pane = elements
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(key))
            .ok_or_else(|| format!("the first comparison frame has no {key} pane"))?;
        if pane.rect[2] <= 0.0 || pane.rect[3] <= 0.0 {
            return Err(format!("the first comparison frame's {key} pane is {:?}", pane.rect));
        }
        let image = elements
            .iter()
            .find(|e| !e.exiting && e.role == "img" && e.path.contains(key))
            .ok_or_else(|| format!("the first comparison frame has no page in {key}"))?;
        // Planted: the old current pane was built from measured_size() before the first layout,
        // which leaves its page at the zero pane's tiny fit instead of filling the pane.
        let rect = if planted && side == 1 { [0.0; 4] } else { image.rect };
        if !rect.iter().all(|v| v.is_finite()) || rect[2] <= pane.rect[2] * 0.5 || rect[3] <= pane.rect[3] * 0.5 {
            return Err(format!("the first comparison frame's {key} page is {rect:?} in pane {:?}", pane.rect));
        }
        local[side] = [rect[0] - pane.rect[0], rect[1] - pane.rect[1], rect[2], rect[3]];
    }
    if (0..4).any(|i| (local[0][i] - local[1][i]).abs() > 1.0) {
        return Err(format!("the first comparison frame's two panes differ: {:?} vs {:?}", local[0], local[1]));
    }
    Ok(())
}

fn perform(rt: &mut Rt, a: Action, dir: &Path, planted: bool) -> Result<(), String> {
    use Action::*;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/cli/tests/fixtures/signing");
    match a {
        FillAndSave => {
            let i = field_index(&rt.state, "agree").ok_or("missing checkbox")?;
            click(rt, &format!("form-{i}-0"))?;
            if !rt.state.tab().is_some_and(|t| t.edit.dirty()) {
                return Err("form change not applied".into());
            }
            if rt.state.active == 0 {
                super::key(rt, Key::Text("s".into()), Mods { shift: true, ..super::primary_mod() });
                choose(rt, FileDialogKind::Save, "pdf", Some(dir.join(FILLED)))?;
            } else {
                command(rt, "save")?;
            }
            command(rt, "undo")?;
            if !rt.state.tab().is_some_and(|t| t.edit.dirty()) {
                return Err("undo did not leave the saved form".into());
            }
            command(rt, "redo")
        }
        Sign => command(rt, "sign-with-a-certificate"),
        SignField | InspectField => {
            let i = field_index(&rt.state, "Approval").ok_or("missing Approval field")?;
            click(rt, &format!("form-{i}-0"))?;
            if matches!(a, InspectField) {
                until(rt, |rt| rt.find("signature-view-cert").is_some())?;
            }
            Ok(())
        }
        PickFile | PickPem | CancelPicker => {
            click(rt, "cert-ok")?;
            let ext = if matches!(a, PickPem) { "pem" } else { "p12" };
            choose(rt, FileDialogKind::Open, ext, (!matches!(a, CancelPicker)).then(|| fixtures.join(format!("test.{ext}"))))
        }
        Local => click(rt, "cert-local"),
        WrongPassword | Unlock => {
            if rt.find("cert-local-name").is_some() {
                click(rt, "cert-local-name")?;
                super::mod_key(rt, 'a');
                rt.key(KeyEvent { key: Key::Text("Reviewer".into()), mods: Mods::default() });
                settle(rt);
            } else if rt.find("cert-key-row").is_none() {
                type_into(rt, "cert-secret", if matches!(a, Unlock) { "fixture" } else { "wrong" })?;
            }
            click(rt, "cert-ok")?;
            until(rt, |rt| rt.find("cert-error").is_some() || rt.find("cert-reason").is_some())
        }
        ChangeIdentity => click(rt, "cert-back"),
        Reason => type_into(rt, "cert-reason", TYPED_REASON),
        Certify(level) => {
            click(rt, "cert-purpose-trigger")?;
            click(rt, &format!("cert-purpose-option-{level}"))
        }
        ToggleTimestamp => click(rt, "cert-add-time"),
        CancelSave | FailSave(_) | SaveCopy => {
            if rt.find("cert-service").is_some() {
                return Err("timestamp must be off for an offline save".into());
            }
            click(rt, "cert-ok")?;
            let path = match a {
                SaveCopy => Some(dir.join(COPY)),
                FailSave(true) => {
                    // Switch documents as soon as the picker dispatches the save.
                    let other = dir.join("other.pdf");
                    std::fs::write(&other, approval()).map_err(|e| e.to_string())?;
                    rt.resolve_file_dialog(Some(dir.join(ORIGINAL))).map_err(|e| e.to_string())?;
                    rt.frame(FRAME);
                    rt.state.open_path(other);
                    settle(rt);
                    until(rt, |rt| rt.find("cert-error-pill").is_some())?;
                    click(rt, "cert-retry")?;
                    rt.state.close_tab(1);
                    settle(rt);
                    return Ok(());
                }
                FailSave(false) => Some(dir.join(ORIGINAL)),
                _ => None,
            };
            choose(rt, FileDialogKind::Save, "pdf", path)?;
            if matches!(a, FailSave(_)) {
                until(rt, |rt| rt.find("cert-error").is_some())?;
            }
            if matches!(a, SaveCopy) {
                until(rt, |rt| rt.state.tabs.len() == 2)?;
            }
            Ok(())
        }
        CancelSigning => click(rt, "cert-cancel"),
        SwitchTab => {
            let id = rt.state.tabs.iter().enumerate().find(|(i, _)| *i != rt.state.active).ok_or("no other tab")?.1.id;
            click(rt, &format!("t-{id}"))
        }
        HideSignatures => command(rt, "signatures"),
        ShowSignatures | Toolbar => {
            if matches!(a, Toolbar) {
                click(rt, "signatures")?;
            } else {
                command(rt, "signatures")?;
            }
            until(rt, |rt| {
                rt.find("signature-row-0").is_some()
                    || rt.elements().iter().any(|e| !e.exiting && !e.inert && e.role == "status" && e.path.contains("signature-list"))
            })
        }
        InspectRow => click(rt, "signature-row-0"),
        ViewCertificate => click(rt, "signature-view-cert"),
        ChooseRoot => {
            click(rt, "signature-root")?;
            choose(rt, FileDialogKind::Open, "pem", Some(fixtures.join("test.pem")))?;
            until(rt, |rt| rt.find("signature-clear").is_some())
        }
        ClearRoot => {
            click(rt, "signature-clear")?;
            until(rt, |rt| rt.find("signature-clear").is_none())
        }
        ViewVersion => {
            // Click without settling: the frame on which the split first appears must already
            // show both panes' pages at full fit, before layout feedback can repair them.
            rt.try_click("signature-view-version").map_err(|e| format!("signature-view-version: {e}"))?;
            let start = Instant::now();
            while rt.find("signature-split").is_none() {
                if let Some(e) = &rt.state.edit.error {
                    return Err(e.clone());
                }
                if rt.find("signature-error").is_some() || rt.find("signature-page-error").is_some() {
                    return Err("signature panel reported a failure".into());
                }
                if start.elapsed() > Duration::from_secs(10) {
                    return Err("signature preview did not finish".into());
                }
                std::thread::yield_now();
                rt.frame(FRAME);
            }
            check_compare_first_frame(rt, planted)?;
            settle(rt);
            Ok(())
        }
        TurnPage => {
            let button = if rt.find("signature-next").is_some() { "signature-next" } else { "signature-previous" };
            click(rt, button)?;
            until(rt, |rt| rt.find(button).is_none())
        }
        Back if rt.find("signature-split").is_some() => click(rt, "signature-version-tools/signature-back"),
        Back => click(rt, "signature-back"),
        Close => click(rt, "signature-close"),
        RetryAfterPlacing | EncryptedRefused | InvalidDetailsError | CloudCertificate | CloudKeychain | EutlInspector | NonDocumentCert | PreviewPlacement(_) => Err("a scenario runs on its own".into()),
    }
}

fn check(rt: &Rt, dir: &Path, action: Action, m: Model) -> Result<(), String> {
    use Screen::*;
    match m.scenario {
        Some(Action::RetryAfterPlacing) => return check_retry(rt, dir),
        Some(Action::EncryptedRefused) => return check_encrypted(rt, dir),
        Some(Action::InvalidDetailsError) => return check_invalid_details(rt, dir),
        Some(Action::CloudCertificate) | Some(Action::CloudKeychain) => return check_cloud_certificate(rt, dir),
        Some(Action::EutlInspector) => return check_eutl_inspector(rt, dir),
        Some(Action::NonDocumentCert) => return check_non_document_cert(rt, dir),
        Some(Action::PreviewPlacement(case)) => return check_preview_clean(rt, dir, case),
        _ => {}
    }
    let s = &rt.state;
    if s.tabs.len() != 1 + usize::from(m.saved) || s.active != usize::from(m.on_copy) {
        return Err(format!("{} tabs, active {}; expected saved={}, on copy={}", s.tabs.len(), s.active, m.saved, m.on_copy));
    }
    let source = if m.rewritten { FILLED } else { ORIGINAL };
    for (tab, file) in s.tabs.iter().zip([source, COPY]) {
        if tab.path != dir.join(file) || tab.edit.dirty() || tab.doc.as_ref().map(|d| d.page_count()) != Some(2) {
            return Err(format!("expected clean two-page {file}, got {}", tab.path.display()));
        }
        let widget = tab.edit.fields.iter().find(|f| f.name == "Approval").and_then(|f| f.widgets.first()).ok_or("no approval widget")?;
        let signed = file == COPY && m.field;
        let signable = !signed && (file == source || m.certify != Some(1));
        if widget.signed != signed || widget.signable != signable {
            return Err(format!("{file}: expected signed={signed}, got signed={} signable={}", widget.signed, widget.signable));
        }
    }
    if std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())? != approval() || dir.join(COPY).exists() != m.saved {
        return Err("original changed or copy published at the wrong step".into());
    }
    if matches!(action, Action::SaveCopy) {
        let bytes = std::fs::read(dir.join(COPY)).map_err(|e| e.to_string())?;
        if !bytes.starts_with(&std::fs::read(dir.join(source)).map_err(|e| e.to_string())?) {
            return Err("signature did not cover the saved file".into());
        }
        let pdf = s.tab().and_then(|t| t.doc.as_ref()).and_then(|doc| doc.engine_file()).ok_or("copy did not open")?;
        let doc = edit::open_engine(pdf, None, None).map_err(|e| e.to_string())?;
        let reports = certificate::verify(&doc, &certificate::Trust::default()).map_err(|e| e.to_string())?;
        let [report] = reports.as_slice() else { return Err(format!("expected one signature, got {}", reports.len())) };
        let signer = report.verification.signer_name().unwrap_or_default();
        if !signer.contains(if m.provider == Provider::Local { "Reviewer" } else { "Test Signer" }) {
            return Err(format!("wrong signer for {:?}: {signer}", m.provider));
        }
        if !report.valid()
            || report.later_revision != Some(false)
            || report.doc_mdp != m.certify
            || (report.field == "Approval") != m.field
            || report.reason.as_deref().unwrap_or_default() != if m.reason { TYPED_REASON } else { "" }
        {
            return Err(format!(
                "expected {m:?}, got field {} permission {:?} reason {:?} coverage {}",
                report.field, report.doc_mdp, report.reason, report.coverage
            ));
        }
    }
    let screen = m.screen;
    let signing = matches!(screen, Source | Credentials | Options);
    let panel = matches!(screen, List | Details | Certificate | Version);
    let details = matches!(screen, Details | Version);
    for (key, expected) in [
        ("cert-cancel", signing),
        ("cert-ok", signing),
        ("cert-source", matches!(screen, Source | Credentials)),
        ("cert-local-name", screen == Credentials && m.provider == Provider::Local),
        ("cert-secret", screen == Credentials && m.provider != Provider::Local),
        ("cert-key-row", screen == Credentials && m.provider == Provider::Pem),
        ("cert-error", m.bad_password || m.failed),
        ("cert-purpose-row", screen == Options),
        ("cert-reason", screen == Options),
        ("cert-field-row", screen == Options && !m.field),
        ("cert-service", m.timestamp),
        ("signatures", m.on_copy),
        ("signature-panel", panel),
        ("signature-close", panel),
        ("signature-back", matches!(screen, Details | Certificate | Version)),
        ("signature-list", screen == List),
        ("signature-details", details),
        ("signature-certificate", screen == Certificate),
        ("signature-row-0", screen == List && m.on_copy),
        ("signature-row-1", false),
        ("signature-view-cert", details),
        ("signature-view-version", details),
        ("signature-copy-fingerprint", screen == Certificate),
        ("signature-clear", m.root && (details || screen == Certificate)),
        ("signature-split", screen == Version),
        ("signature-signed-page", screen == Version),
        ("signature-current-page", screen == Version),
        ("signature-next", screen == Version && !m.second_page),
        ("signature-previous", screen == Version && m.second_page),
        ("signature-error", false),
        ("signature-page-error", false),
    ] {
        if rt.find(key).is_some() != expected {
            return Err(format!("{screen:?}: expected {key} visible={expected}"));
        }
    }
    if screen == Credentials
        && m.provider != Provider::Local
        && !rt.elements().iter().any(|e| e.path.contains("cert-secret") && rt.element_is_secure(&e.path))
    {
        return Err("password entry is not secure".into());
    }
    if screen == Details
        && m.reason
        && !rt.elements().iter().any(|e| !e.exiting && e.path.contains("signature-details") && e.text.as_deref() == Some(REASON))
    {
        return Err("signature details lost the reason".into());
    }
    if rt.file_dialog().is_some() || s.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", s.edit.error));
    }
    Ok(())
}


// ---- Randomized certificate placement preview ---------------------------------------------------

const PREVIEW_REASONS: [&str; 4] = [
    "",
    "Reviewed",
    "Approved for release after independent review of the complete report",
    "Révision approuvée — Проверено",
];
const PREVIEW_LOCATIONS: [&str; 4] = ["", "London", "\n\tPadded office location\t", "Εγκρίθηκε Αθήνα"];

#[derive(Clone, Debug)]
struct HoveredPreview {
    rect: [f64; 4],
    wx: f32,
    wy: f32,
    pixels: Option<Vec<u8>>,
    cursor: Cursor,
}

fn preview_fixture_pdf(rotation: u8, cropped: bool) -> Vec<u8> {
    let mut pdf = Pdf::new();
    pdf.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    pdf.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    let rot = (rotation % 4) as i32 * 90;
    let dict = if cropped {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 800 1050] /CropBox [100 150 700 950] /Rotate {rot} >>")
    } else {
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Rotate {rot} >>")
    };
    pdf.str(3, dict);
    pdf.finish()
}

fn window_at(rt: &Rt, page: usize, pt: [f64; 2]) -> Result<(f32, f32), String> {
    let vp = rt.presented("viewport").ok_or("the pages aren't shown")?.0;
    let t = rt.state.tab().ok_or("no tab")?;
    let p = t.view.layout.to_view(page, reader_core::Point::new(pt[0] as f32, pt[1] as f32));
    Ok((vp[0] + p.x - t.view.scroll[0], vp[1] + p.y - t.view.scroll[1]))
}

fn reveal_page_point(rt: &mut Rt, page: usize, pt: [f64; 2]) -> Result<(), String> {
    let (viewport, scale) = (rt.state.viewport, rt.state.scale);
    if let Some(t) = rt.state.tab_mut() {
        if t.view.layout.len() <= page {
            return Err(format!("page {page} is not laid out"));
        }
        let target = t.view.layout.to_view(page, reader_core::Point::new(pt[0] as f32, pt[1] as f32));
        t.view.scroll = [target.x - viewport[0] * 0.5, target.y - viewport[1] * 0.5];
        t.view.apply_scroll(viewport, scale);
    }
    settle(rt);
    Ok(())
}

fn active_page_size(rt: &Rt) -> Result<reader_core::Size, String> {
    let t = rt.state.tab().ok_or("no tab")?;
    t.view.layout.sizes.first().copied().ok_or_else(|| "the page has no size".to_string())
}

fn ui_dimensions([w, h]: [f32; 2], size: reader_core::Size, details: bool) -> [f64; 2] {
    if details {
        let [w, h] = [w, h].map(f64::from);
        let scale = (size.w as f64 / w).min(size.h as f64 / h).min(1.0);
        return [w * scale, h * scale];
    }
    let aspect = w.max(1e-3) as f64 / h.max(1e-3) as f64;
    let height = 36.0_f64.min(size.h as f64).min(220.0_f64.min(size.w as f64) / aspect);
    [height * aspect, height]
}

fn ui_bounds(size: reader_core::Size, pt: [f64; 2], [w, h]: [f64; 2]) -> [f64; 4] {
    let x = (pt[0] - w / 2.0).clamp(0.0, (size.w as f64 - w).max(0.0));
    let y = (pt[1] - h / 2.0).clamp(0.0, (size.h as f64 - h).max(0.0));
    [x, y, x + w, y + h]
}

/// The certificate dialog's footer uses busy_button, whose transparent layout placeholder is
/// a second text element at the same spot; only visible text should count for overlap checks.
fn require_preview_geometry(rt: &Rt, label: &str) -> Result<(), String> {
    let elems: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| !(e.role == "text" && e.text_color.is_some_and(|c| c.a <= 0.01)))
        .collect();
    let violations = ui_geometry::check_elements(&elems, rt.viewport());
    if violations.is_empty() {
        Ok(())
    } else {
        Err(format!("{label}: {} layout violation(s): {}", violations.len(), violations.join(" | ")))
    }
}

fn target_page_point(case: PreviewCase, size: reader_core::Size) -> [f64; 2] {
    let (w, h) = (size.w as f64, size.h as f64);
    if case.edge {
        match case.corner % 4 {
            0 => [16.0, 16.0],
            1 => [w - 16.0, 16.0],
            2 => [w - 16.0, h - 16.0],
            _ => [16.0, h - 16.0],
        }
    } else {
        [w * 0.5, h * 0.5]
    }
}

fn placement_preview_rect(rt: &Rt) -> Option<[f32; 4]> {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("placement-preview"))
        .map(|e| e.rect)
}

fn capture_preview_pixels(rt: &mut Rt) -> Result<(u32, u32, Vec<u8>), String> {
    let px = rt.capture_subtree_pixels("placement-preview").map_err(|e| format!("capture placement-preview: {e}"))?;
    px.to_rgba().ok_or_else(|| "captured placement preview has no RGBA pixels".to_string())
}

fn ui_luma(rgb: [u8; 3]) -> f32 {
    0.2126 * rgb[0] as f32 + 0.7152 * rgb[1] as f32 + 0.0722 * rgb[2] as f32
}

fn check_ui_preview_pixels(
    data: &[u8],
    w: u32,
    h: u32,
    details: bool,
    art: bool,
    theme: PageTheme,
    label: &str,
) -> Result<(), String> {
    if w < 2 || h < 2 || data.len() != (w as usize) * (h as usize) * 4 {
        return Err(format!("{label}: rendered preview pixels are {w}x{h} with {} bytes", data.len()));
    }
    let alpha = |x: u32, y: u32| data[((y * w + x) * 4 + 3) as usize];
    for (x, y) in [(0, 0), (w - 1, 0), (0, h - 1), (w - 1, h - 1)] {
        if alpha(x, y) != 0 {
            return Err(format!("{label}: preview corner ({x},{y}) has alpha {}", alpha(x, y)));
        }
    }
    let mut ink = 0usize;
    let mut transparent = 0usize;
    for p in data.chunks_exact(4) {
        if p[3] > 0 {
            ink += 1;
        } else {
            transparent += 1;
        }
    }
    if ink == 0 {
        return Err(format!("{label}: rendered preview has no ink pixels"));
    }
    if transparent * 4 < (w as usize) * (h as usize) {
        return Err(format!("{label}: rendered preview looks like an opaque paper box ({transparent}/{} transparent)", w as usize * h as usize));
    }
    if details {
        let paper = ui_luma([theme.paper()[0], theme.paper()[1], theme.paper()[2]]);
        let x0 = if art { (w as f32 * 0.4).ceil() as u32 } else { 0 };
        let (mut lo, mut hi, mut n) = (255.0f32, 0.0f32, 0usize);
        for y in 0..h {
            for x in x0..w {
                let p = &data[((y * w + x) * 4) as usize..][..4];
                if p[3] < 40 {
                    continue;
                }
                let l = ui_luma([p[0], p[1], p[2]]);
                lo = lo.min(l);
                hi = hi.max(l);
                n += 1;
            }
        }
        if n < 5 {
            return Err(format!("{label}: rendered preview text region has only {n} ink pixels"));
        }
        if theme.is_dark() {
            if hi - paper < 30.0 {
                return Err(format!("{label}: dark theme preview text is not light ink (max {hi:.1}, paper {paper:.1})"));
            }
        } else if paper - lo < 30.0 {
            return Err(format!("{label}: light theme preview text is not dark ink (min {lo:.1}, paper {paper:.1})"));
        }
    }
    Ok(())
}

fn set_ui_text(rt: &mut Rt, key: &str, text: &str) -> Result<(), String> {
    click(rt, key)?;
    super::mod_key(rt, 'a');
    if text.is_empty() {
        rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    } else {
        rt.key(KeyEvent { key: Key::Text(text.to_string()), mods: Mods::default() });
    }
    settle(rt);
    Ok(())
}

fn set_preview_theme(rt: &mut Rt, index: u8) -> Result<PageTheme, String> {
    let active = rt.state.active;
    let expected = match index % 8 {
        0 => {
            rt.state.set_keep_image_colours(true);
            rt.state.set_page_preset(active, Some(PagePreset::Original));
            PageTheme::Original
        }
        1 => {
            rt.state.set_page_preset(active, Some(PagePreset::Sepia));
            PageTheme::Sepia
        }
        2 => {
            rt.state.set_page_preset(active, Some(PagePreset::Sage));
            PageTheme::Sage
        }
        3 => {
            rt.state.set_keep_image_colours(true);
            rt.state.set_page_preset(active, Some(PagePreset::Dark));
            PageTheme::Night
        }
        4 => {
            rt.state.set_keep_image_colours(false);
            rt.state.set_page_preset(active, Some(PagePreset::Dark));
            PageTheme::NightInverted
        }
        5 => {
            let (paper, ink) = ([0xFA, 0xF4, 0xE8], [0x3B, 0x30, 0x26]);
            rt.state.set_custom_page_colours(paper, ink, false);
            rt.state.set_keep_image_colours(true);
            rt.state.set_page_preset(active, Some(PagePreset::Custom));
            PageTheme::custom(paper, ink, true)
        }
        6 => {
            let (paper, ink) = ([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3]);
            rt.state.set_custom_page_colours(paper, ink, false);
            rt.state.set_keep_image_colours(true);
            rt.state.set_page_preset(active, Some(PagePreset::Custom));
            PageTheme::custom(paper, ink, true)
        }
        _ => {
            let (paper, ink) = ([0x1E, 0x22, 0x2A], [0xDC, 0xE2, 0xEC]);
            rt.state.set_custom_page_colours(paper, ink, false);
            rt.state.set_keep_image_colours(false);
            rt.state.set_page_preset(active, Some(PagePreset::Custom));
            PageTheme::custom(paper, ink, false)
        }
    };
    settle(rt);
    let got = rt.state.tab().ok_or("no tab after setting theme")?.view.page_theme;
    if got != expected {
        return Err(format!("page theme is {got:?}, expected {expected:?}"));
    }
    Ok(got)
}

fn open_certificate_options(rt: &mut Rt) -> Result<(), String> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../apps/cli/tests/fixtures/signing");
    command(rt, "sign-with-a-certificate")?;
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Open, "p12", Some(fixtures.join("test.p12")))?;
    until(rt, |rt| {
        rt.find("cert-secret").is_some()
            || rt.find("cert-key-row").is_some()
            || rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error"))
    })?;
    if rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error")) {
        return Err("certificate fixture failed to open".into());
    }
    type_into(rt, "cert-secret", "fixture")?;
    click(rt, "cert-ok")?;
    until(rt, |rt| rt.find("cert-reason").is_some() || rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error")))?;
    if rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error")) {
        return Err("certificate options rejected the fixture identity".into());
    }
    Ok(())
}

fn create_artwork(rt: &mut Rt) -> Result<[f32; 2], String> {
    click(rt, "cert-art-trigger")?;
    click(rt, "cert-art-option-1")?;
    until(rt, |rt| rt.find("sign-pad").is_some())?;
    let pad = rt.presented("sign-pad").ok_or("signature pad is not shown")?.0;
    let (x0, y0) = (pad[0] + 90.0, pad[1] + 70.0);
    let (x1, y1) = (pad[0] + 330.0, pad[1] + 90.0);
    rt.pointer_move(x0, y0);
    settle(rt);
    rt.pointer_down(x0, y0);
    rt.frame(FRAME);
    rt.pointer_move(x1, y1);
    rt.frame(FRAME);
    rt.pointer_up(x1, y1);
    settle(rt);
    if rt.find("sign-save").is_none() {
        return Err("signature pad did not offer Save".into());
    }
    let strokes = rt.state.edit.sg.create.as_ref().ok_or("signature dialog closed before saving")?.strokes.clone();
    let pts: Vec<[f32; 2]> = strokes.iter().flatten().copied().collect();
    if pts.is_empty() {
        return Err("drawn signature has no points".into());
    }
    let min_x = pts.iter().map(|p| p[0]).fold(f32::MAX, f32::min);
    let max_x = pts.iter().map(|p| p[0]).fold(f32::MIN, f32::max);
    let min_y = pts.iter().map(|p| p[1]).fold(f32::MAX, f32::min);
    let max_y = pts.iter().map(|p| p[1]).fold(f32::MIN, f32::max);
    let art_size = [max_x - min_x + 5.0, max_y - min_y + 5.0];
    click(rt, "sign-save")?;
    until(rt, |rt| rt.find("sign-pad").is_none() && rt.find("cert-reason").is_some())?;
    Ok(art_size)
}

fn select_artwork(rt: &mut Rt, index: usize) -> Result<(), String> {
    click(rt, "cert-art-trigger")?;
    click(rt, &format!("cert-art-option-{index}"))?;
    Ok(())
}

fn wait_enter_placement(rt: &mut Rt) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error")) {
            return Err("certificate options refused placement".into());
        }
        if rt.find("cert-ok").is_none() && rt.find("cert-cancel").is_none() {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("certificate dialog did not enter placement".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    Ok(())
}

fn gutter_point(rt: &Rt) -> Result<Option<(f32, f32)>, String> {
    let vp = rt.presented("viewport").ok_or("the pages aren't shown")?.0;
    let size = active_page_size(rt)?;
    let (px0, py0) = window_at(rt, 0, [0.0, 0.0])?;
    let (px1, py1) = window_at(rt, 0, [size.w as f64, size.h as f64])?;
    let (x_min, x_max) = (px0.min(px1), px0.max(px1));
    let (y_min, y_max) = (py0.min(py1), py0.max(py1));
    let cy = ((y_min.max(vp[1]) + y_max.min(vp[1] + vp[3])) * 0.5).clamp(vp[1] + 2.0, vp[1] + vp[3] - 2.0);
    if x_min - vp[0] > 12.0 {
        return Ok(Some(((vp[0] + x_min) * 0.5, cy)));
    }
    if vp[0] + vp[2] - x_max > 12.0 {
        return Ok(Some(((vp[0] + vp[2] + x_max) * 0.5, cy)));
    }
    let cx = ((x_min.max(vp[0]) + x_max.min(vp[0] + vp[2])) * 0.5).clamp(vp[0] + 2.0, vp[0] + vp[2] - 2.0);
    if y_min - vp[1] > 12.0 {
        return Ok(Some((cx, (vp[1] + y_min) * 0.5)));
    }
    if vp[1] + vp[3] - y_max > 12.0 {
        return Ok(Some((cx, (vp[1] + vp[3] + y_max) * 0.5)));
    }
    Ok(None)
}

fn hover_and_check_preview(
    rt: &mut Rt,
    case: PreviewCase,
    details: bool,
    art: bool,
    art_size: [f32; 2],
    theme: PageTheme,
    bug_missing: bool,
    bug_bounds: bool,
) -> Result<HoveredPreview, String> {
    let size = active_page_size(rt)?;
    let target = target_page_point(case, size);
    reveal_page_point(rt, 0, target)?;
    let (wx, wy) = window_at(rt, 0, target)?;
    let vp = rt.presented("viewport").ok_or("the pages aren't shown")?.0;
    if wx < vp[0] || wx > vp[0] + vp[2] || wy < vp[1] || wy > vp[1] + vp[3] {
        return Err(format!("target hover point ({wx},{wy}) is outside viewport {vp:?}"));
    }
    rt.pointer_move(wx, wy);
    settle(rt);
    let zoom = rt.state.tab().ok_or("no tab")?.view.layout.zoom as f64;
    let pt = {
        let t = rt.state.tab().ok_or("no tab")?;
        let world = reader_core::Point::new(wx - vp[0] + t.view.scroll[0], wy - vp[1] + t.view.scroll[1]);
        let (page, p) = t.view.layout.to_page(world);
        if page != 0 {
            return Err(format!("hover pointer landed on page {page}"));
        }
        [p.x as f64, p.y as f64]
    };
    let natural = match (details, art) {
        (true, true) => [264.0f32, 60.0],
        (true, false) => [160.0f32, 60.0],
        (false, _) => art_size,
    };
    let dims = ui_dimensions(natural, size, details);
    let expected_bounds = ui_bounds(size, pt, dims);
    let expected_overlay = if case.edge {
        true
    } else {
        let ex = dims[0] * zoom;
        let ey = dims[1] * zoom;
        ex.max(ey) > 256.0
            || ex.min(ey) < 2.0
            || (expected_bounds[0] - (pt[0] - dims[0] * 0.5)).abs() > 1e-6
            || (expected_bounds[1] - (pt[1] - dims[1] * 0.5)).abs() > 1e-6
    };
    let real_overlay = placement_preview_rect(rt);
    let real_cursor = rt.cursor();
    let mut overlay = real_overlay;
    let mut cursor = real_cursor;
    let mut pixels: Option<(u32, u32, Vec<u8>)> = None;
    if bug_missing {
        overlay = None;
        cursor = Cursor::Crosshair;
    } else if let Some(rect) = overlay {
        pixels = Some(capture_preview_pixels(rt)?);
        if bug_bounds {
            overlay = Some([rect[0] + 6.0, rect[1] - 4.0, rect[2], rect[3]]);
        }
    }
    let preview_rect = if expected_overlay {
        let rect = overlay.ok_or_else(|| {
            format!("expected placement-preview overlay (edge={}, zoom={zoom:.2}, details={details}, art={art}), got cursor {cursor:?}", case.edge)
        })?;
        if cursor != Cursor::Default {
            return Err(format!("placement overlay is shown with cursor {cursor:?} instead of Default"));
        }
        let (px0, py0) = window_at(rt, 0, [0.0, 0.0])?;
        let x0 = (rect[0] - px0) as f64 / zoom;
        let y0 = (rect[1] - py0) as f64 / zoom;
        let page_rect = [x0, y0, x0 + rect[2] as f64 / zoom, y0 + rect[3] as f64 / zoom];
        let dims_for_rect = if details { dims } else { [page_rect[2] - page_rect[0], page_rect[3] - page_rect[1]] };
        let bounds = ui_bounds(size, pt, dims_for_rect);
        let tol = 1.0 / zoom.max(0.1) + 0.01;
        for i in 0..4 {
            if (page_rect[i] - bounds[i]).abs() > tol {
                return Err(format!(
                    "placement preview rect {page_rect:?} does not match expected page bounds {bounds:?} (tol {tol:.3})"
                ));
            }
        }
        if page_rect[0] < -tol || page_rect[1] < -tol || page_rect[2] > size.w as f64 + tol || page_rect[3] > size.h as f64 + tol {
            return Err(format!("placement preview rect {page_rect:?} overflows the page ({},{})", size.w, size.h));
        }
        let (pw, ph, data) = pixels.as_ref().ok_or_else(|| "placement overlay had no rendered pixels".to_string())?;
        check_ui_preview_pixels(data, *pw, *ph, details, art, theme, "placement-preview")?;
        page_rect
    } else {
        if real_overlay.is_some() {
            return Err(format!("overlay shown although the centered preview fits the cursor (zoom {zoom:.2})"));
        }
        if !matches!(cursor, Cursor::Image(_)) || cursor == Cursor::Default || cursor == Cursor::Crosshair {
            return Err(format!("expected Cursor::Image for centered preview, got {cursor:?}"));
        }
        let centered = [pt[0] - dims[0] * 0.5, pt[1] - dims[1] * 0.5, pt[0] + dims[0] * 0.5, pt[1] + dims[1] * 0.5];
        for i in 0..4 {
            if (expected_bounds[i] - centered[i]).abs() > 1e-6 {
                return Err(format!("centered preview is clamped: bounds {expected_bounds:?} vs centered {centered:?}"));
            }
        }
        let mut recorded = expected_bounds;
        if bug_bounds {
            recorded[0] += 6.0;
            recorded[1] -= 4.0;
            return Err(format!("placement preview rect {recorded:?} does not match expected page bounds {expected_bounds:?}"));
        }
        recorded
    };
    if let Some((gx, gy)) = gutter_point(rt)? {
        rt.pointer_move(gx, gy);
        settle(rt);
        if placement_preview_rect(rt).is_some() {
            return Err("placement-preview overlay stayed visible in the gutter".into());
        }
        if rt.cursor() != Cursor::Default {
            return Err(format!("gutter cursor is {:?} instead of Default", rt.cursor()));
        }
        rt.pointer_move(wx, wy);
        settle(rt);
        let returned = placement_preview_rect(rt).is_some() || matches!(rt.cursor(), Cursor::Image(_));
        if !returned {
            return Err("placement preview did not return after leaving the gutter".into());
        }
    }
    Ok(HoveredPreview {
        rect: preview_rect,
        wx,
        wy,
        pixels: pixels.map(|(_, _, data)| data),
        cursor,
    })
}

fn unsigned_edit(t: &reader_desktop::tab::Tab) -> Option<String> {
    if t.edit.dirty() {
        return Some("document is dirty".into());
    }
    if let Some(ed) = &t.edit.editor {
        for page in 0..ed.doc.page_count() {
            if let Ok(list) = annots::list(&ed.doc, page)
                && list.iter().any(|a| a.subtype == "Stamp")
            {
                return Some(format!("unsigned Stamp annotation on page {}", page + 1));
            }
        }
    }
    None
}

fn check_no_unsigned_edit(rt: &Rt, label: &str) -> Result<(), String> {
    let t = rt.state.tab().ok_or("no tab")?;
    if let Some(why) = unsigned_edit(t) {
        return Err(format!("{label}: certificate placement left an unsigned edit: {why}"));
    }
    Ok(())
}

fn wait_placed(rt: &mut Rt) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("cert-error")) {
            return Err("placing the certificate signature failed".into());
        }
        if rt.find("cert-move").is_some() {
            break;
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("clicking the page did not place the certificate signature".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    Ok(())
}

fn place_and_check_options(rt: &mut Rt, obs: &HoveredPreview) -> Result<(), String> {
    rt.pointer_move(obs.wx, obs.wy);
    settle(rt);
    rt.pointer_down(obs.wx, obs.wy);
    rt.frame(FRAME);
    rt.pointer_up(obs.wx, obs.wy);
    settle(rt);
    wait_placed(rt)?;
    if placement_preview_rect(rt).is_some() {
        return Err("placement-preview overlay remained after placing".into());
    }
    check_no_unsigned_edit(rt, "after placing")?;
    require_preview_geometry(rt, "certificate-placed")?;
    Ok(())
}

fn save_and_verify(
    rt: &mut Rt,
    dir: &Path,
    fixture: &Path,
    preview_rect: [f64; 4],
    reason: &str,
    location: &str,
) -> Result<(), String> {
    let out = dir.join("preview-signed.pdf");
    if out.exists() {
        std::fs::remove_file(&out).map_err(|e| e.to_string())?;
    }
    let before = rt.state.tabs.len();
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Save, "pdf", Some(out.clone()))?;
    let start = Instant::now();
    while rt.state.tabs.len() != before + 1 || rt.state.tab().is_none_or(|t| t.path != out) {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err("signed copy did not open".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    if rt.find("cert-ok").is_some() || rt.find("cert-cancel").is_some() {
        return Err("certificate dialog stayed open after saving the copy".into());
    }
    let fixture_bytes = std::fs::read(fixture).map_err(|e| e.to_string())?;
    let bytes = std::fs::read(&out).map_err(|e| e.to_string())?;
    if !bytes.starts_with(&fixture_bytes) {
        return Err("saved copy did not incrementally extend the fixture".into());
    }
    let doc = edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| e.to_string())?;
    let reports = certificate::verify(&doc, &certificate::Trust::default()).map_err(|e| e.to_string())?;
    let [report] = reports.as_slice() else {
        return Err(format!("expected one certificate signature, got {}", reports.len()));
    };
    if !report.valid()
        || report.verification.integrity != "valid"
        || report.field != "Signature1"
        || report.subfilter.as_deref() != Some("ETSI.CAdES.detached")
    {
        return Err(format!(
            "saved certificate signature is not valid: field {} integrity {} subfilter {:?}",
            report.field, report.verification.integrity, report.subfilter
        ));
    }
    if report.reason.as_deref().unwrap_or("") != reason.trim() || report.location.as_deref().unwrap_or("") != location.trim() {
        return Err(format!(
            "saved metadata mismatch: reason {:?} (want {:?}), location {:?} (want {:?})",
            report.reason,
            reason.trim(),
            report.location,
            location.trim()
        ));
    }
    let fields = forms::fields(&doc);
    let field = fields.iter().find(|f| f.name == report.field).ok_or("signed widget field missing")?;
    let widget = field.widgets.first().ok_or("signed widget missing")?;
    if widget.page != Some(0) {
        return Err(format!("signed widget is on page {:?}", widget.page));
    }
    let tol = 0.02f64;
    for i in 0..4 {
        if (widget.rect[i] - preview_rect[i]).abs() > tol {
            return Err(format!(
                "saved widget rect {:?} differs from placement preview rect {:?} on axis {i}",
                widget.rect, preview_rect
            ));
        }
    }
    let copy_id = rt.state.tab().ok_or("no active tab after saving")?.id;
    let fixture_id = rt.state.tabs.iter().find(|t| t.path == fixture).map(|t| t.id).ok_or("fixture tab disappeared")?;
    if copy_id == fixture_id {
        return Err("saved copy did not take over the view".into());
    }
    let ft = rt.state.tabs.iter().find(|t| t.id == fixture_id).ok_or("fixture tab disappeared")?;
    if let Some(why) = unsigned_edit(ft) {
        return Err(format!("saving left an unsigned edit on the fixture: {why}"));
    }
    Ok(())
}

fn check_cancelled(rt: &mut Rt, obs: &HoveredPreview, case: PreviewCase, fixture: &Path, label: &str) -> Result<(), String> {
    if placement_preview_rect(rt).is_some() {
        return Err(format!("{label}: placement-preview overlay remained"));
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err(format!("{label}: signature placement stayed armed"));
    }
    if let Some((gx, gy)) = gutter_point(rt)? {
        rt.pointer_move(gx, gy);
        settle(rt);
    }
    rt.pointer_move(obs.wx, obs.wy);
    settle(rt);
    if placement_preview_rect(rt).is_some() {
        return Err(format!("{label}: preview reappeared after hovering the page"));
    }
    let cursor = rt.cursor();
    if cursor == Cursor::Crosshair || matches!(cursor, Cursor::Image(_)) {
        return Err(format!("{label}: cursor {cursor:?} after cancelling placement"));
    }
    check_no_unsigned_edit(rt, label)?;
    let bytes = std::fs::read(fixture).map_err(|e| e.to_string())?;
    if bytes != preview_fixture_pdf(case.rotation, case.cropped) {
        return Err(format!("{label}: cancelled placement changed the fixture file"));
    }
    Ok(())
}

fn preview_placement(
    rt: &mut Rt,
    dir: &Path,
    case: PreviewCase,
    bug_missing: bool,
    bug_bounds: bool,
) -> Result<(), String> {
    let mode = case.mode % 3;
    let outcome = case.outcome % 6;
    let fixture = dir.join("preview.pdf");
    std::fs::write(&fixture, preview_fixture_pdf(case.rotation, case.cropped)).map_err(|e| e.to_string())?;
    rt.state.open_path(fixture.clone());
    settle(rt);
    let start = Instant::now();
    while rt.state.tab().is_none_or(|t| t.path != fixture || t.doc.is_none()) {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err("preview fixture did not open".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    let fixture_id = rt.state.tab().ok_or("no preview fixture tab")?.id;
    let mut other_id: Option<u64> = None;
    if outcome == 5 {
        let other = dir.join("preview-other.pdf");
        std::fs::write(&other, approval()).map_err(|e| e.to_string())?;
        rt.state.open_path(other);
        settle(rt);
        let start = Instant::now();
        while rt.state.tab().is_none_or(|t| t.doc.is_none()) {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("second preview tab did not open".into());
            }
            std::thread::yield_now();
            rt.frame(FRAME);
        }
        settle(rt);
        other_id = Some(rt.state.tab().ok_or("no second tab")?.id);
        click(rt, &format!("t-{fixture_id}"))?;
        if rt.state.tab().map(|t| t.id) != Some(fixture_id) {
            return Err("could not return to the preview fixture tab".into());
        }
    }
    let theme = set_preview_theme(rt, case.theme)?;
    let zoom = match case.zoom % 3 {
        0 => 0.5f32,
        1 => 1.0f32,
        _ => 2.0f32,
    };
    rt.state.set_zoom(zoom, None);
    settle(rt);
    let actual_zoom = rt.state.tab().ok_or("no tab after zoom")?.view.layout.zoom;
    if (actual_zoom - zoom).abs() > 0.05 {
        return Err(format!("zoom is {actual_zoom}, expected {zoom}"));
    }

    open_certificate_options(rt)?;
    require_preview_geometry(rt, "certificate-options")?;

    let need_art = match outcome {
        1 | 2 | 3 => true,
        _ => mode != 0,
    };
    let mut art_size = [1.0f32, 1.0];
    if need_art {
        art_size = create_artwork(rt)?;
    }
    let (initial_details, initial_art) = match outcome {
        1 => (true, 1usize),
        2 | 3 => (true, if mode == 0 { 0 } else { 1 }),
        _ => (mode != 1, usize::from(mode != 0)),
    };
    if need_art && initial_art == 0 {
        select_artwork(rt, 0)?;
    }
    if initial_details {
        click(rt, "cert-details")?;
    }
    let reason0 = PREVIEW_REASONS[case.reason as usize % PREVIEW_REASONS.len()];
    let location0 = PREVIEW_LOCATIONS[case.location as usize % PREVIEW_LOCATIONS.len()];
    set_ui_text(rt, "cert-reason", reason0)?;
    set_ui_text(rt, "cert-location", location0)?;
    require_preview_geometry(rt, "certificate-options-filled")?;

    click(rt, "cert-ok")?;
    wait_enter_placement(rt)?;

    let mut details_now = initial_details;
    let mut art_now = need_art && initial_art == 1;
    let mut reason_now = reason0.to_string();
    let mut location_now = location0.to_string();
    let obs1 = hover_and_check_preview(rt, case, details_now, art_now, art_size, theme, bug_missing, bug_bounds)?;
    match outcome {
        0 => {
            place_and_check_options(rt, &obs1)?;
            save_and_verify(rt, dir, &fixture, obs1.rect, &reason_now, &location_now)?;
        }
        1 => {
            place_and_check_options(rt, &obs1)?;
            click(rt, "cert-move")?;
            click(rt, "cert-details")?;
            details_now = false;
            click(rt, "cert-ok")?;
            wait_enter_placement(rt)?;
            let obs2 = hover_and_check_preview(rt, case, details_now, art_now, art_size, theme, bug_missing, bug_bounds)?;
            let (w1, h1) = (obs1.rect[2] - obs1.rect[0], obs1.rect[3] - obs1.rect[1]);
            let (w2, h2) = (obs2.rect[2] - obs2.rect[0], obs2.rect[3] - obs2.rect[1]);
            if (w2 - w1).abs() < 0.5 && (h2 - h1).abs() < 0.5 {
                return Err(format!("toggling details did not change preview size: {:?} vs {:?}", obs1.rect, obs2.rect));
            }
            place_and_check_options(rt, &obs2)?;
            save_and_verify(rt, dir, &fixture, obs2.rect, &reason_now, &location_now)?;
        }
        2 => {
            place_and_check_options(rt, &obs1)?;
            click(rt, "cert-move")?;
            let new_reason = "Revised reason after preview";
            let new_location = "Revised location after preview";
            set_ui_text(rt, "cert-reason", new_reason)?;
            set_ui_text(rt, "cert-location", new_location)?;
            reason_now = new_reason.to_string();
            location_now = new_location.to_string();
            click(rt, "cert-ok")?;
            wait_enter_placement(rt)?;
            let obs2 = hover_and_check_preview(rt, case, details_now, art_now, art_size, theme, bug_missing, bug_bounds)?;
            let changed = match (&obs1.pixels, &obs2.pixels) {
                (Some(a), Some(b)) => a != b,
                _ => obs1.cursor != obs2.cursor || obs1.rect != obs2.rect,
            };
            if !changed {
                return Err("editing reason/location did not update the preview".into());
            }
            place_and_check_options(rt, &obs2)?;
            save_and_verify(rt, dir, &fixture, obs2.rect, &reason_now, &location_now)?;
        }
        3 => {
            place_and_check_options(rt, &obs1)?;
            click(rt, "cert-move")?;
            let next_art = if initial_art == 0 { 1 } else { 0 };
            select_artwork(rt, next_art)?;
            art_now = next_art == 1;
            click(rt, "cert-ok")?;
            wait_enter_placement(rt)?;
            let obs2 = hover_and_check_preview(rt, case, details_now, art_now, art_size, theme, bug_missing, bug_bounds)?;
            let (w1, h1) = (obs1.rect[2] - obs1.rect[0], obs1.rect[3] - obs1.rect[1]);
            let (w2, h2) = (obs2.rect[2] - obs2.rect[0], obs2.rect[3] - obs2.rect[1]);
            if (w2 - w1).abs() < 0.5 && (h2 - h1).abs() < 0.5 {
                return Err(format!("switching artwork did not change preview size: {:?} vs {:?}", obs1.rect, obs2.rect));
            }
            place_and_check_options(rt, &obs2)?;
            save_and_verify(rt, dir, &fixture, obs2.rect, &reason_now, &location_now)?;
        }
        4 => {
            rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
            settle(rt);
            check_cancelled(rt, &obs1, case, &fixture, "Escape")?;
        }
        _ => {
            let other = other_id.ok_or("missing second tab")?;
            click(rt, &format!("t-{other}"))?;
            if placement_preview_rect(rt).is_some() {
                return Err("placement preview survived switching tabs".into());
            }
            click(rt, &format!("t-{fixture_id}"))?;
            settle(rt);
            check_cancelled(rt, &obs1, case, &fixture, "tab switch")?;
        }
    }
    require_preview_geometry(rt, "certificate-preview-end")?;
    Ok(())
}

fn check_preview_clean(rt: &Rt, dir: &Path, _: PreviewCase) -> Result<(), String> {
    require_preview_geometry(rt, "certificate-preview")?;
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    let original = std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())?;
    if original != approval() {
        return Err("the original changed during the certificate preview scenario".into());
    }
    if placement_preview_rect(rt).is_some() {
        return Err("placement-preview overlay remained after the scenario".into());
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err("signature placement stayed armed after the scenario".into());
    }
    for tab in &rt.state.tabs {
        if let Some(why) = unsigned_edit(tab) {
            return Err(format!("scenario left an edit on {}: {why}", tab.path.display()));
        }
    }
    Ok(())
}

// ---- Fixed sequences ----

const OTHER: &str = "other.pdf";
const SECRET: &str = "secret.pdf";
const SIGNED: &str = "signed.pdf";
const PASSWORD: &str = "let-in";

// A failed save keeps its retry with its document, also when the signature is being
// placed again at the moment the person switches to another tab.
fn retry_after_placing(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    perform(rt, Action::Sign, dir, false)?;
    perform(rt, Action::PickFile, dir, false)?;
    perform(rt, Action::Unlock, dir, false)?;
    // The open original can't be replaced by its signed copy: the save fails.
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Save, "pdf", Some(dir.join(ORIGINAL)))?;
    until(rt, |rt| rt.find("cert-error").is_some())?;
    click(rt, "cert-details")?;
    click(rt, "cert-ok")?;
    until(rt, |rt| !rt.elements().iter().any(|e| !e.exiting && e.path.contains("cert-ok")))?;
    let other = dir.join(OTHER);
    std::fs::write(&other, approval()).map_err(|e| e.to_string())?;
    rt.state.open_path(other);
    settle(rt);
    if rt.find("cert-error-pill").is_none() {
        return Err("switching tabs while placing dropped the failed save's retry".into());
    }
    rt.state.activate(0);
    settle(rt);
    Ok(())
}

// A signer-details validation problem shows inline under the metadata fields and clears as
// the field is edited; it never becomes a failed-save retry pill on another tab.
fn invalid_details_error(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    open_certificate_options(rt)?;
    click(rt, "cert-details")?;
    if rt.find("cert-reason").is_none() || rt.find("cert-location").is_none() {
        return Err("enabling signer details did not show reason and location".into());
    }
    let glyph = ['\u{F0123}', '\u{10FFFF}', '\u{F8FF}', '\u{E000}', '\u{0378}'].into_iter().find(|&c| {
        let reason = format!("Approved {c}");
        certificate::SignerDetails::for_preview("Test".into(), &reason, "").validate().is_err()
    });
    let Some(glyph) = glyph else {
        click(rt, "cert-cancel")?;
        return Ok(());
    };
    set_ui_text(rt, "cert-reason", &format!("Approved {glyph}"))?;
    click(rt, "cert-ok")?;
    check_details_error(rt, "on invalid reason")?;
    if rt.state.edit.sg.placing.is_some() {
        return Err("invalid signer details armed placement".into());
    }
    let meta = element_rect(rt, "cert-metadata").ok_or("no cert-metadata element")?;
    let err = element_rect(rt, "cert-details-error").ok_or("no cert-details-error element")?;
    if err[1] < meta[1] + meta[3] - 1.0 {
        return Err(format!("inline details error {err:?} is not below cert-metadata {meta:?}"));
    }

    click(rt, "cert-details")?;
    if rt.find("cert-details-error").is_some() {
        return Err("hiding signer details kept the validation error".into());
    }
    click(rt, "cert-details")?;
    click(rt, "cert-ok")?;
    check_details_error(rt, "after toggling details back on")?;

    set_ui_text(rt, "cert-reason", "Approved")?;
    if rt.find("cert-details-error").is_some() {
        return Err("editing the reason did not clear the inline error".into());
    }

    set_ui_text(rt, "cert-location", &glyph.to_string())?;
    click(rt, "cert-ok")?;
    check_details_error(rt, "on invalid location")?;

    let other = dir.join(OTHER);
    std::fs::write(&other, approval()).map_err(|e| e.to_string())?;
    rt.state.open_path(other.clone());
    until(rt, |rt| {
        rt.state.tab().is_some_and(|t| t.path == other && t.doc.is_some())
    })?;
    if rt.find("cert-error-pill").is_some() {
        return Err("a validation error became a failed-save retry pill on tab switch".into());
    }
    if rt.find("cert-cancel").is_some() || rt.find("cert-details-error").is_some() {
        return Err("the certificate dialog with a validation error stayed open on tab switch".into());
    }
    Ok(())
}

fn element_rect(rt: &Rt, key: &str) -> Option<[f32; 4]> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)).map(|e| e.rect)
}

fn check_details_error(rt: &Rt, label: &str) -> Result<(), String> {
    let Some(err) = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some("cert-details-error")) else {
        return Err(format!("{label}: no inline cert-details-error"));
    };
    if err.rect[2] <= 0.0 || err.rect[3] <= 0.0 {
        return Err(format!("{label}: inline cert-details-error has empty rect {:?}", err.rect));
    }
    if rt.find("cert-error").is_some() {
        return Err(format!("{label}: validation error also shows as a failed save (cert-error)"));
    }
    if rt.find("cert-ok").is_none() || rt.find("cert-cancel").is_none() {
        return Err(format!("{label}: certificate dialog closed on a validation error"));
    }
    let words = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("cert-details-error") && e.role == "text")
        .filter_map(|e| e.text)
        .collect::<String>();
    if words.is_empty() {
        return Err(format!("{label}: inline details error has no words"));
    }
    if words.contains("invalid_argument") {
        return Err(format!("{label}: inline details error shows an internal code: {words:?}"));
    }
    Ok(())
}

fn check_invalid_details(rt: &Rt, dir: &Path) -> Result<(), String> {
    if dir.join(COPY).exists() || dir.join(SIGNED).exists() {
        return Err("a validation error published a signed copy".into());
    }
    if std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())? != approval() {
        return Err("the original changed during the validation error scenario".into());
    }
    if rt.find("cert-error-pill").is_some() || rt.find("cert-cancel").is_some() || rt.find("cert-details-error").is_some() {
        return Err("a validation error stayed in the dialog or became a retry pill".into());
    }
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err("signature placement stayed armed after the scenario".into());
    }
    for tab in &rt.state.tabs {
        if tab.edit.dirty() {
            return Err(format!("scenario left {} dirty", tab.path.display()));
        }
        if let Some(why) = unsigned_edit(tab) {
            return Err(format!("scenario left an edit on {}: {why}", tab.path.display()));
        }
    }
    Ok(())
}

// An encrypted document is refused before any certificate, PIN or server is asked for:
// the appended signature couldn't keep its encryption.
fn encrypted_refused(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    let secret = dir.join(SECRET);
    let plain = edit::open(Arc::new(Bytes::Owned(approval())), None, None).map_err(|e| e.to_string())?;
    let options = edit::SaveOptions {
        mode: edit::SaveMode::Rewrite,
        new_file: true,
        encrypt: Some(edit::EncryptOptions {
            user_password: PASSWORD.into(),
            owner_password: PASSWORD.into(),
            print: true,
            print_high_quality: true,
            modify: true,
            copy: true,
            annotate: true,
            fill_forms: true,
            accessibility: true,
            assemble: true,
            encrypt_metadata: true,
        }),
        ..Default::default()
    };
    plain.save(&secret, false, &options).map_err(|e| e.to_string())?;
    rt.state.open_path(secret);
    until(rt, |rt| rt.find("open-pw").is_some())?;
    type_into(rt, "open-pw", PASSWORD)?;
    click(rt, "open-pw-ok")?;
    until(rt, |rt| rt.state.tab().is_some_and(|t| t.doc.is_some()))?;
    command(rt, "sign-with-a-certificate")?;
    if rt.find("cert-ok").is_some() || rt.file_dialog().is_some() {
        return Err("the encrypted document reached the signing steps".into());
    }
    if rt.find("cert-error").is_none() {
        return Err("the encrypted document was refused without saying why".into());
    }
    click(rt, "cert-cancel")
}

fn clean_tab(t: &reader_desktop::tab::Tab, dir: &Path, file: &str) -> bool {
    t.path == dir.join(file) && !t.edit.dirty() && t.doc.as_ref().is_some_and(|d| d.page_count() == 2)
}

fn check_tabs(rt: &Rt, dir: &Path, files: &[&str], active: usize) -> Result<(), String> {
    let s = &rt.state;
    if s.tabs.len() != files.len() || s.active != active || !s.tabs.iter().zip(files).all(|(t, f)| clean_tab(t, dir, f)) {
        return Err(format!("{} tabs, active {}; expected {files:?}, active {active}", s.tabs.len(), s.active));
    }
    if std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())? != approval() {
        return Err("the original changed".into());
    }
    if rt.file_dialog().is_some() || s.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", s.edit.error));
    }
    Ok(())
}

fn check_retry(rt: &Rt, dir: &Path) -> Result<(), String> {
    check_tabs(rt, dir, &[ORIGINAL, OTHER], 0)?;
    if dir.join(COPY).exists() || rt.find("cert-error-pill").is_some() || rt.find("cert-secret").is_some() {
        return Err("a copy appeared, or the retry stayed a pill or kept its PIN".into());
    }
    if rt.find("cert-cancel").is_none() || rt.find("cert-error").is_none() {
        return Err("the retry did not come back with its document".into());
    }
    Ok(())
}

fn check_encrypted(rt: &Rt, dir: &Path) -> Result<(), String> {
    check_tabs(rt, dir, &[ORIGINAL, SECRET], 1)?;
    if dir.join(SIGNED).exists() || rt.find("cert-cancel").is_some() {
        return Err("the encrypted document was signed or its dialog left open".into());
    }
    Ok(())
}

// ---- Non-document certificate opt-in ---------------------------------------------------------

static NON_DOC_CAPTURED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn non_doc_capture_enabled() -> bool {
    std::env::var_os("READER_CAPTURE_SIG_SHOTS").is_some()
        && !NON_DOC_CAPTURED.load(std::sync::atomic::Ordering::Relaxed)
}

struct NonDocRestore<'a> {
    rt: &'a mut Rt,
}

impl Drop for NonDocRestore<'_> {
    fn drop(&mut self) {
        reader_desktop::config::set("signatures.allow-non-document-certs", None::<bool>);
        reader_desktop::config::set("language", None::<&str>);
        reader_desktop::i18n::reread();
        self.rt.invalidate();
        self.rt.set_system_dark(false);
        settle(self.rt);
    }
}

fn set_language(rt: &mut Rt, tag: Option<&str>) {
    reader_desktop::config::set("language", tag);
    reader_desktop::i18n::reread();
    rt.invalidate();
    settle(rt);
}

fn capture_variants(
    rt: &mut Rt,
    dir: &Path,
    shots: &[(&str, &str)],
    dark: bool,
    languages: bool,
    geo_label: Option<&str>,
    capture: bool,
) -> Result<(), String> {
    for &(key, name) in shots {
        if capture {
            capture_shot(rt, dir, key, &format!("{name}-light"));
        }
    }
    if dark && capture {
        rt.set_system_dark(true);
        settle(rt);
        for &(key, name) in shots {
            capture_shot(rt, dir, key, &format!("{name}-dark"));
        }
        rt.set_system_dark(false);
        settle(rt);
    }
    if languages || geo_label.is_some() {
        for (tag, suffix) in [("de", "de"), ("ar", "ar")] {
            set_language(rt, Some(tag));
            if let Some(label) = geo_label {
                require_preview_geometry(rt, &format!("{label}/{suffix}"))?;
            }
            if capture {
                for &(key, name) in shots {
                    capture_shot(rt, dir, key, &format!("{name}-{suffix}"));
                }
            }
        }
        set_language(rt, Some("en"));
    }
    Ok(())
}

fn open_pem(rt: &mut Rt, path: &Path) -> Result<(), String> {
    command(rt, "sign-with-a-certificate")?;
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Open, "pem", Some(path.to_path_buf()))?;
    click(rt, "cert-ok")?;
    until(rt, |rt| rt.find("cert-holder").is_some() || rt.find("cert-error").is_some())?;
    Ok(())
}

fn non_document_cert(rt: &mut Rt, dir: &Path, hides_ineligible: bool, allows_unmarked_off: bool) -> Result<(), String> {
    reader_desktop::config::set("signatures.allow-non-document-certs", None::<bool>);
    settle(rt);
    let restore = NonDocRestore { rt };
    let rt = &mut *restore.rt;
    set_language(rt, Some("en"));
    let capture = non_doc_capture_enabled();
    let fx = crate::signatures::non_doc_eku::write_fixture_pems(dir)?;

    // 1. A smart-card certificate alone, with the opt-in off: visible, explained, and locked.
    if allows_unmarked_off {
        // Simulate the opt-in defaulting on so the real dialog renders the signing action.
        reader_desktop::config::set("signatures.allow-non-document-certs", Some(true));
    }
    open_pem(rt, &fx.smart_card)?;
    if hides_ineligible {
        // Simulate the pre-fix picker returning to the source step when no eligible cert exists.
        click(rt, "cert-back")?;
    }
    if rt.find("cert-holder").is_none() {
        return Err("the smart-card certificate is hidden while non-document signing is off".into());
    }
    if rt.find("cert-error").is_some() {
        let words = texts_in(rt, "cert-error").join(" ");
        return Err(format!("opening the smart-card certificate failed: {words}"));
    }
    require_visible(rt, "cert-status-badge", "smart-card status badge")?;
    require_visible(rt, "cert-status-notice", "smart-card status notice")?;
    require_visible(rt, "cert-issued-for", "smart-card issued-for line")?;
    if rt.find("cert-ok").is_some() {
        return Err("an unmarked certificate offers Save while non-document signing is off".into());
    }
    require_clickable(rt, "cert-open-settings", "Open settings for non-document signing")?;
    require_visible(rt, "cert-cancel", "certificate Cancel button")?;
    if rt.find("cert-reason").is_some() || rt.find("cert-add-time").is_some() {
        return Err("signing fields are shown for an unmarked certificate while off".into());
    }
    require_preview_geometry(rt, "non-doc/sc-off")?;
    capture_variants(rt, dir, &[("certificate-dialog", "cert-sc-off")], true, true, Some("non-doc/sc-off"), capture)?;
    let focused_before = rt.elements().into_iter().find(|e| e.focused).map(|e| e.path);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    settle(rt);
    if rt.file_dialog().is_some() {
        return Err("Return opened a save dialog for an unmarked certificate".into());
    }
    if rt.find("settings-screen").is_some() {
        return Err(format!("Return triggered Open settings (focused: {focused_before:?})"));
    }
    if rt.find("cert-id-content").is_some() {
        // Pressing Return on the focused certificate picker opens its menu; close it.
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        settle(rt);
    }
    if rt.find("certificate-dialog").is_none() {
        // Pressing Return while Cancel holds focus closes the dialog cleanly without signing.
        open_pem(rt, &fx.smart_card)?;
    }
    if rt.find("cert-open-settings").is_none() {
        return Err(format!("Return dismissed cert-open-settings (focused: {focused_before:?})"));
    }

    // 2. Open Settings from the notice, then Escape with no change.
    click(rt, "cert-open-settings")?;
    require_visible(rt, "settings-screen", "Settings opened from the certificate dialog")?;
    if rt.find("certificate-dialog").is_some() {
        return Err("the certificate dialog stayed visible behind Settings".into());
    }
    require_visible(rt, "settings-non-doc-certs-toggle", "non-document certificates switch")?;
    if reader_desktop::config::switch("signatures.allow-non-document-certs").is_some() {
        return Err("non-document certificates were already saved before toggling".into());
    }
    ui_geometry::require_clean(rt, "non-doc/settings-off")?;
    capture_variants(rt, dir, &[("settings-screen", "settings-sig-off")], true, true, Some("non-doc/settings-off"), capture)?;
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(rt);
    if rt.find("settings-screen").is_some() {
        return Err("Escape did not close Settings".into());
    }
    require_visible(rt, "certificate-dialog", "certificate dialog after closing Settings")?;
    require_visible(rt, "cert-open-settings", "Open settings button after closing Settings")?;
    if rt.find("cert-ok").is_some() {
        return Err("Escape from Settings made the unmarked certificate signable".into());
    }

    // 3. Open Settings from the notice, enable non-document signing, and sign with the same cert.
    click(rt, "cert-open-settings")?;
    require_visible(rt, "settings-screen", "Settings reopened for the switch")?;
    require_clickable(rt, "settings-non-doc-certs-toggle", "non-document certificates switch")?;
    click(rt, "settings-non-doc-certs-toggle")?;
    if reader_desktop::config::switch("signatures.allow-non-document-certs") != Some(true) {
        return Err(format!(
            "the switch did not save Some(true), got {:?}",
            reader_desktop::config::switch("signatures.allow-non-document-certs")
        ));
    }
    capture_variants(rt, dir, &[("settings-screen", "settings-sig-on")], true, false, None, capture)?;
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(rt);
    let start = Instant::now();
    while rt.find("cert-ok").is_none() {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if rt.find("cert-error").is_some() {
            let words = texts_in(rt, "cert-error").join(" ");
            return Err(format!("reloading the certificate after opting in failed: {words}"));
        }
        if start.elapsed() > Duration::from_secs(5) {
            return Err("the certificate dialog did not reload after enabling non-document signing".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    require_visible(rt, "cert-status-badge", "allowed smart-card status badge")?;
    require_visible(rt, "cert-status-notice", "allowed smart-card status notice")?;
    require_visible(rt, "cert-issued-for", "allowed smart-card issued-for line")?;
    if rt.find("cert-open-settings").is_some() {
        return Err("Open settings stayed visible after enabling non-document signing".into());
    }
    require_visible(rt, "cert-reason", "signer details for the allowed smart-card certificate")?;
    require_clickable(rt, "cert-ok", "Save button for the allowed smart-card certificate")?;
    require_preview_geometry(rt, "non-doc/sc-on")?;
    capture_variants(rt, dir, &[("certificate-dialog", "cert-sc-on")], true, true, Some("non-doc/sc-on"), capture)?;
    click(rt, "cert-ok")?;
    let sc_signed = dir.join("sc-signed.pdf");
    let _ = std::fs::remove_file(&sc_signed);
    choose(rt, FileDialogKind::Save, "pdf", Some(sc_signed.clone()))?;
    let start = Instant::now();
    while rt.file_dialog().is_some() || !sc_signed.is_file() || rt.state.tabs.len() != 2 {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if rt.find("cert-error").is_some() {
            let words = texts_in(rt, "cert-error").join(" ");
            return Err(format!("signing with the allowed smart-card certificate failed: {words}"));
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err("the smart-card signed copy did not appear".into());
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    let trust = certificate::Trust::new(Some(&fx.root_der), None).map_err(|e| format!("trust root: {e}"))?;
    let bytes = Bytes::open(&sc_signed).map_err(|e| e.to_string())?;
    let reports = certificate::verify_bytes(Arc::new(bytes), None, &trust).map_err(|e| e.to_string())?;
    let [report] = reports.as_slice() else {
        return Err(format!("expected one signature in sc-signed.pdf, got {}", reports.len()));
    };
    if report.verification.integrity != "valid"
        || report.verification.certificate_usage != Some(false)
        || report.verification.trust != "untrusted"
        || report.verification.trust_reason.as_deref() != Some("invalid_usage")
        || report.valid()
    {
        return Err(format!(
            "smart-card signature verification changed: integrity {}, usage {:?}, trust {}, reason {:?}, valid {}",
            report.verification.integrity,
            report.verification.certificate_usage,
            report.verification.trust,
            report.verification.trust_reason,
            report.valid()
        ));
    }
    rt.state.activate(0);
    settle(rt);

    // 4. Hard-ineligible certificates stay locked even with the opt-in on.
    let cases: [(&str, &PathBuf, &str, bool); 3] = [
        ("expired", &fx.expired, "cert-expired", true),
        ("server", &fx.server_auth, "cert-server", true),
        ("qwac", &fx.qwac, "cert-qwac", false),
    ];
    for (label, path, shot, dark) in cases {
        open_pem(rt, path)?;
        require_visible(rt, "cert-holder", &format!("{label} certificate card"))?;
        require_visible(rt, "cert-status-badge", &format!("{label} status badge"))?;
        require_visible(rt, "cert-status-notice", &format!("{label} status notice"))?;
        if rt.find("cert-open-settings").is_some() {
            return Err(format!("{label} certificate offers Open settings despite being ineligible"));
        }
        if rt.find("cert-ok").is_some() {
            return Err(format!("{label} certificate offers Save despite being ineligible"));
        }
        if rt.find("cert-reason").is_some() {
            return Err(format!("{label} certificate shows signing fields"));
        }
        ui_geometry::require_clean(rt, &format!("non-doc/{label}"))?;
        capture_variants(rt, dir, &[("certificate-dialog", shot)], dark, false, None, capture)?;
        click(rt, "cert-cancel")?;
        if rt.find("certificate-dialog").is_some() || rt.find("cert-cancel").is_some() {
            return Err(format!("{label} certificate dialog did not close"));
        }
    }

    // 5. Turning the switch off writes nothing, and a mixed bundle sorts and groups correctly.
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-nav-signatures")?;
    require_visible(rt, "settings-screen", "Settings for turning non-document signing off")?;
    require_clickable(rt, "settings-non-doc-certs-toggle", "non-document certificates switch on")?;
    click(rt, "settings-non-doc-certs-toggle")?;
    if reader_desktop::config::switch("signatures.allow-non-document-certs").is_some() {
        return Err("turning non-document signing off kept a saved value".into());
    }
    if reader_desktop::config::export().contains("allow-non-document-certs") {
        return Err("signatures.allow-non-document-certs was kept in settings.toml at its default".into());
    }
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    settle(rt);
    if rt.find("settings-screen").is_some() {
        return Err("Escape did not close Settings after turning the switch off".into());
    }
    open_pem(rt, &fx.mixed)?;
    require_clickable(rt, "cert-ok", "Save button after choosing the eligible working certificate")?;
    if rt.find("cert-status-badge").is_some() {
        return Err("the eligible document-signing certificate shows a status badge".into());
    }
    if rt.find("cert-open-settings").is_some() {
        return Err("the eligible document-signing certificate offers Open settings".into());
    }
    click(rt, "cert-id-trigger")?;
    require_visible(rt, "cert-id-content", "certificate identity menu")?;
    for index in 0..4 {
        require_visible(rt, &format!("cert-id-option-{index}"), &format!("certificate identity option {index}"))?;
    }
    let menu_texts = texts_in(rt, "cert-id-content");
    for heading in ["Ready to sign", "Not marked for signing", "Can’t sign"] {
        if !menu_texts.iter().any(|line| line.as_str() == heading) {
            return Err(format!("certificate identity menu is missing group heading {heading:?}: {menu_texts:?}"));
        }
    }
    capture_variants(
        rt,
        dir,
        &[("certificate-dialog", "cert-mixed-dialog"), ("cert-id-content", "cert-mixed-menu")],
        true,
        capture,
        None,
        capture,
    )?;
    if rt.find("cert-id-option-1").is_none() {
        click(rt, "cert-id-trigger")?;
    }
    click(rt, "cert-id-option-1")?;
    if rt.find("cert-ok").is_some() {
        return Err("the unmarked smart-card certificate became signable while the setting is off".into());
    }
    require_clickable(rt, "cert-open-settings", "Open settings after choosing the unmarked smart-card certificate")?;
    require_visible(rt, "cert-status-badge", "unmarked smart-card certificate status badge")?;
    require_visible(rt, "cert-status-notice", "unmarked smart-card certificate status notice")?;
    click(rt, "cert-id-trigger")?;
    click(rt, "cert-id-option-2")?;
    if rt.find("cert-ok").is_some() {
        return Err("a hard-ineligible certificate became signable in the mixed bundle".into());
    }
    if rt.find("cert-open-settings").is_some() {
        return Err("a hard-ineligible certificate in the mixed bundle offers Open settings".into());
    }
    require_visible(rt, "cert-status-badge", "hard-ineligible certificate status badge")?;
    if rt.find("cert-id-content").is_some() {
        return Err("the certificate identity menu stayed open after choosing an option".into());
    }
    click(rt, "cert-cancel")?;
    if rt.find("certificate-dialog").is_some() || rt.find("cert-cancel").is_some() {
        return Err("the mixed bundle dialog did not close".into());
    }
    if capture {
        NON_DOC_CAPTURED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(())
}

fn check_non_document_cert(rt: &Rt, dir: &Path) -> Result<(), String> {
    if rt.find("certificate-dialog").is_some() || rt.find("cert-cancel").is_some() || rt.find("cert-ok").is_some() {
        return Err("the certificate dialog stayed open after the non-document check".into());
    }
    if rt.find("settings-screen").is_some() {
        return Err("Settings stayed open after the non-document check".into());
    }
    if reader_desktop::config::switch("signatures.allow-non-document-certs").is_some() {
        return Err("the non-document certificates switch stayed saved after the check".into());
    }
    if reader_desktop::config::string("language").is_some() {
        return Err("the interface language stayed switched after the non-document check".into());
    }
    if rt.state.system_dark {
        return Err("dark mode stayed on after the non-document check".into());
    }
    if !dir.join("sc-signed.pdf").is_file() {
        return Err("the smart-card signed copy is missing after the check".into());
    }
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err("the non-document check left placement armed".into());
    }
    check_tabs(rt, dir, &[ORIGINAL, "sc-signed.pdf"], 0)
}

// ---- Certificate Signing Cloud and Signature Inspector EUTL checks ----------------------------

const PRIVACY_NOTE_TEXT: &str = "Your PDF stays on this device.";
const HTTPS_ONLY_TEXT: &str = "https://";
const URL_NEEDED_TEXT: &str = "Enter a server address";
const NOT_CHECKED_TEXT: &str = "Not checked against EU Trusted List";
const ADES_QC_TEXT: &str = "Advanced signature, qualified certificate";
const QES_TEXT: &str = "Qualified electronic signature";
const QESEAL_TEXT: &str = "Qualified electronic seal";
const EUTL_ABOUT_TEXT: &str = "Checks European qualified signatures";
const EUTL_UPDATED_TEXT: &str = "Updated";
const EUTL_DOWNLOADING_TEXT: &str = "Downloading EU Trusted List";

fn live_element(rt: &Rt, key: &str) -> Option<reader_desktop::rune::ElementInfo> {
    rt.elements().into_iter().find(|e| {
        !e.exiting
            && e.key.as_deref() == Some(key)
            && e.opacity > 0.01
            && e.layer_opacity > 0.01
            && e.rect.iter().all(|v| v.is_finite())
            && e.rect[2] > 1.0
            && e.rect[3] > 1.0
    })
}

fn require_visible(rt: &Rt, key: &str, label: &str) -> Result<(), String> {
    if live_element(rt, key).is_some() {
        return Ok(());
    }
    if let Some(e) = rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key)) {
        return Err(format!(
            "{label} ({key}) is not visible: rect {:?}, opacity {:.2}, layer opacity {:.2}, inert {}, disabled {}",
            e.rect, e.opacity, e.layer_opacity, e.inert, e.disabled
        ));
    }
    Err(format!("{label} ({key}) is missing"))
}

fn require_clickable(rt: &Rt, key: &str, label: &str) -> Result<(), String> {
    let Some(e) = live_element(rt, key) else {
        return Err(format!("{label} ({key}) is missing, hidden or zero-size"));
    };
    if e.inert || e.disabled {
        return Err(format!("{label} ({key}) is greyed out (inert {}, disabled {})", e.inert, e.disabled));
    }
    Ok(())
}

fn texts_in(rt: &Rt, scope: &str) -> Vec<String> {
    rt.elements()
        .into_iter()
        .filter(|e| {
            !e.exiting
                && e.opacity > 0.01
                && e.layer_opacity > 0.01
                && e.role == "text"
                && e.path.contains(scope)
        })
        .filter_map(|e| e.text)
        .collect()
}

fn has_text(rt: &Rt, scope: &str, needle: &str) -> bool {
    rt.elements().into_iter().any(|e| {
        !e.exiting
            && e.opacity > 0.01
            && e.layer_opacity > 0.01
            && e.role == "text"
            && e.path.contains(scope)
            && e.text.as_deref().is_some_and(|text| text.contains(needle))
    })
}

fn has_exact_text(rt: &Rt, scope: &str, needle: &str) -> bool {
    rt.elements().into_iter().any(|e| {
        !e.exiting
            && e.opacity > 0.01
            && e.layer_opacity > 0.01
            && e.role == "text"
            && e.path.contains(scope)
            && e.text.as_deref() == Some(needle)
    })
}

fn visible_text(rt: &Rt, needle: &str) -> bool {
    rt.elements().into_iter().any(|e| {
        !e.exiting
            && e.opacity > 0.01
            && e.layer_opacity > 0.01
            && e.role == "text"
            && e.rect[2] > 0.0
            && e.rect[3] > 0.0
            && e.text.as_deref().is_some_and(|text| text.contains(needle))
    })
}

fn list_label_contains(rt: &Rt, needle: &str) -> bool {
    rt.elements().into_iter().any(|e| {
        !e.exiting
            && !e.inert
            && e.path.contains("signature-list")
            && e.label.as_deref().is_some_and(|label| label.contains(needle))
    })
}

fn capture_shot(rt: &mut Rt, dir: &Path, key: &str, name: &str) {
    let Some(setting) = std::env::var_os("READER_CAPTURE_SIG_SHOTS") else {
        return;
    };
    let base = {
        let value = setting.to_string_lossy();
        if value.is_empty() || value == "1" {
            dir.join("signature-shots")
        } else {
            PathBuf::from(value.as_ref())
        }
    };
    if std::fs::create_dir_all(&base).is_err() {
        return;
    }
    let Ok(px) = rt.capture_subtree_pixels(key) else {
        return;
    };
    let Some((w, h, rgba)) = px.to_rgba() else {
        return;
    };
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    if encoder.write_header().and_then(|mut writer| writer.write_image_data(&rgba)).is_err() {
        return;
    }
    let _ = std::fs::write(base.join(format!("{name}.png")), png);
}

fn check_cloud_error(rt: &Rt, needle: &str, label: &str) -> Result<(), String> {
    require_visible(rt, "cert-cloud-url-error", &format!("{label}: inline error"))?;
    let words = texts_in(rt, "cert-cloud-url-error").join(" ");
    if !words.contains(needle) {
        return Err(format!("{label}: inline error {words:?} does not mention {needle:?}"));
    }
    if rt.find("cert-error").is_some() {
        return Err(format!("{label}: URL validation also showed as a failed save (cert-error)"));
    }
    if rt.find("cert-cancel").is_none() || rt.find("cert-ok").is_none() {
        return Err(format!("{label}: certificate dialog closed on an inline URL error"));
    }
    if rt.file_dialog().is_some() {
        return Err(format!("{label}: a file dialog opened for a URL validation error"));
    }
    Ok(())
}

fn check_cloud_step_one(rt: &Rt, label: &str) -> Result<(), String> {
    for key in ["cert-cloud-provider-row", "cert-cloud-provider-trigger", "cert-cloud-url", "cert-cloud-ca"] {
        require_visible(rt, key, &format!("{label}: {key}"))?;
    }
    for key in ["cert-cloud-sign-in", "cert-cloud-details", "cert-cloud-wait"] {
        if rt.find(key).is_some() {
            return Err(format!("{label}: left the Connect step (found {key})"));
        }
    }
    require_clickable(rt, "cert-ok", &format!("{label}: Connect button"))?;
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("{label}: unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    Ok(())
}

fn settings_provider(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    let (_server, url, ca) = crate::signatures::csc_eutl::desktop_provider(dir)?;
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-nav-signatures")?;
    require_clickable(rt, "settings-eutl-toggle", "verification switch")?;
    click(rt, "settings-cloud-add")?;
    click(rt, "settings-cloud-preset")?;
    click(rt, "own-menu-local-bridge")?;
    require_clickable(rt, "settings-cloud-ca", "the bridge offers a CA immediately")?;
    click(rt, "settings-cloud-preset")?;
    click(rt, "own-menu-custom")?;
    set_ui_text(rt, "settings-cloud-url", "http://example.com")?;
    click(rt, "settings-cloud-save")?;
    require_visible(rt, "settings-cloud-error", "reject cleartext before saving")?;
    if rt.find("settings-cloud-remove-0").is_some() {
        return Err("a rejected provider was saved".into());
    }
    set_ui_text(rt, "settings-cloud-url", &url)?;
    // Until the service CA is supplied the TLS connection must fail, keeping the draft.
    click(rt, "settings-cloud-save")?;
    until(rt, |rt| rt.find("settings-cloud-error").is_some() || rt.find("settings-cloud-remove-0").is_some())?;
    require_visible(rt, "settings-cloud-error", "reject an untrusted provider")?;
    set_ui_text(rt, "settings-cloud-client", "desktop-review")?;
    click(rt, "settings-cloud-ca-open")?;
    click(rt, "settings-cloud-ca")?;
    choose(rt, FileDialogKind::Open, "der", Some(ca))?;
    click(rt, "settings-cloud-save")?;
    until(rt, |rt| rt.find("settings-cloud-remove-0").is_some() || rt.find("settings-cloud-error").is_some())?;
    require_visible(rt, "settings-cloud-remove-0", "saved provider")?;
    capture_shot(rt, dir, "settings-screen", "settings-cloud-saved");
    click(rt, "settings-back")?;
    command(rt, "sign-with-a-certificate")?;
    click(rt, "cert-cloud")?;
    // This succeeds only if both the URL and private CA were restored from Settings.
    click(rt, "cert-ok")?;
    until(rt, |rt| rt.find("cert-cloud-client-id").is_some() || rt.find("cert-cloud-error").is_some())?;
    require_visible(rt, "cert-cloud-client-id", "sign-in for the saved provider")?;
    click(rt, "cert-cancel")?;
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-cloud-remove-0")?;
    require_clickable(rt, "settings-cloud-add", "add provider after removal")?;
    click(rt, "settings-back")
}

fn cloud_otp_only_approval(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    let (_server, url, ca) = crate::signatures::csc_eutl::desktop_otp_only_provider(dir)?;
    let out = dir.join("cloud-otp-signed.pdf");
    let _ = std::fs::remove_file(&out);

    command(rt, "sign-with-a-certificate")?;
    click(rt, "cert-cloud")?;
    set_ui_text(rt, "cert-cloud-url", &url)?;
    click(rt, "cert-cloud-ca-open")?;
    click(rt, "cert-cloud-ca")?;
    choose(rt, FileDialogKind::Open, "pem", Some(ca))?;
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        rt.find("cert-cloud-sign-in").is_some()
            || rt.find("cert-cloud-url-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    require_visible(rt, "cert-cloud-sign-in", "Cloud sign-in step for OTP-only provider")?;

    // Switch to bearer token sign-in (option 2: external) and authenticate.
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "Cloud bearer token input")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        rt.find("cert-cloud-details").is_some()
            || rt.find("cert-cloud-token-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    require_visible(rt, "cert-cloud-details", "Cloud details step for OTP-only credential")?;

    // Advance to Step 4 (Approve) by picking the output file path.
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Save, "pdf", Some(out.clone()))?;
    until(rt, |rt| rt.find("cert-cloud-approve").is_some())?;
    require_visible(rt, "cert-cloud-approve", "Cloud approval step for OTP-only credential")?;
    require_visible(rt, "cert-cloud-otp-row", "OTP row for OTP-only credential")?;
    require_clickable(rt, "cert-cloud-otp", "OTP input for OTP-only credential")?;
    if rt.find("cert-cloud-pin").is_some() || rt.find("cert-cloud-pin-row").is_some() {
        return Err("OTP-only credential with type Password mounted a duplicate PIN field".into());
    }
    let otp_focused = {
        let elems = rt.elements();
        let mut cur = elems.iter().position(|e| e.focused && !e.exiting);
        let mut ok = false;
        while let Some(i) = cur {
            if elems[i].key.as_deref() == Some("cert-cloud-otp") {
                ok = true;
                break;
            }
            cur = elems[i].parent;
        }
        ok
    };
    if !otp_focused {
        return Err(format!(
            "Step 4 for OTP-only credential did not focus cert-cloud-otp (focused={:?})",
            rt.presented_focus_key()
        ));
    }

    // Request OTP, fill only the single OTP field, and sign cleanly.
    require_clickable(rt, "cert-cloud-send-otp", "Send code button for OTP-only credential")?;
    click(rt, "cert-cloud-send-otp")?;
    until(rt, |rt| {
        visible_text(rt, "Resend code")
            || rt.find("cert-cloud-otp-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    if !visible_text(rt, "Resend code") {
        return Err("Send code did not transition to Resend code for OTP-only credential".into());
    }
    set_ui_text(rt, "cert-cloud-otp", "654321")?;
    let before_tabs = rt.state.tabs.len();
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        rt.state.tabs.len() == before_tabs + 1
            || rt.find("cert-cloud-otp-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    if rt.state.tabs.len() != before_tabs + 1 || !out.exists() {
        return Err(format!(
            "OTP-only cloud signing did not produce a signed copy (tabs={}, err={:?})",
            rt.state.tabs.len(),
            rt.state.edit.error
        ));
    }

    // Clean up the signed copy tab and remembered provider so subsequent checks see clean state.
    rt.state.close_tab(1);
    settle(rt);
    let _ = std::fs::remove_file(&out);
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-nav-signatures")?;
    if rt.find("settings-cloud-remove-0").is_some() {
        click(rt, "settings-cloud-remove-0")?;
    }
    click(rt, "settings-back")
}

fn cloud_certificate(rt: &mut Rt, dir: &Path) -> Result<(), String> {
    settings_provider(rt, dir)?;
    cloud_otp_only_approval(rt, dir)?;
    command(rt, "sign-with-a-certificate")?;
    require_visible(rt, "cert-source", "certificate source screen")?;
    require_clickable(rt, "cert-local", "Local segment")?;
    require_clickable(rt, "cert-cloud", "Cloud segment")?;
    click(rt, "cert-cloud")?;

    for (key, label) in [
        ("cert-cloud-provider-row", "Cloud provider field"),
        ("cert-cloud-provider-trigger", "Cloud provider selector"),
        ("cert-cloud-url", "Cloud server address input"),
        ("cert-cloud-ca-open", "Custom CA disclosure"),
        ("cert-ok", "Connect button"),
        ("cert-cancel", "Cancel button"),
    ] {
        require_visible(rt, key, label)?;
        require_clickable(rt, key, label)?;
    }
    if !visible_text(rt, PRIVACY_NOTE_TEXT) {
        return Err("the Cloud step does not show the privacy note".into());
    }
    require_preview_geometry(rt, "certificate-cloud")?;
    capture_shot(rt, dir, "certificate", "cert-cloud");

    if rt.find("cert-cloud-ca").is_some() {
        return Err("custom CA picker shown before expansion".into());
    }
    click(rt, "cert-cloud-ca-open")?;
    click(rt, "cert-cloud-ca")?;
    choose(rt, FileDialogKind::Open, "pem", None)?;
    if rt.find("cert-cloud-ca").is_none() {
        return Err("the Cloud CA certificate picker disappeared after cancelling".into());
    }
    require_clickable(rt, "cert-cloud-ca", "Cloud CA certificate picker")?;

    set_ui_text(rt, "cert-cloud-url", "http://example.com")?;
    click(rt, "cert-ok")?;
    check_cloud_error(rt, HTTPS_ONLY_TEXT, "cleartext http URL")?;
    check_cloud_step_one(rt, "cleartext http URL")?;
    capture_shot(rt, dir, "certificate", "cert-cloud-https-only");

    set_ui_text(rt, "cert-cloud-url", "")?;
    if rt.find("cert-cloud-url-error").is_some() {
        return Err("editing the server address did not clear the inline error".into());
    }
    click(rt, "cert-ok")?;
    check_cloud_error(rt, URL_NEEDED_TEXT, "empty URL")?;
    check_cloud_step_one(rt, "empty URL")?;

    click(rt, "cert-local")?;
    require_visible(rt, "cert-local-name", "Local signer name input")?;
    if rt.find("cert-cloud-provider-trigger").is_some()
        || rt.find("cert-cloud-url").is_some()
        || rt.find("cert-cloud-ca").is_some()
    {
        return Err("switching to Local kept the Cloud fields".into());
    }
    require_clickable(rt, "cert-local", "Local segment")?;

    click(rt, "cert-cancel")?;
    if rt.find("cert-source").is_some() || rt.find("cert-cancel").is_some() || rt.find("cert-ok").is_some() {
        return Err("closing the certificate dialog left it open".into());
    }
    Ok(())
}

fn check_cloud_certificate(rt: &Rt, dir: &Path) -> Result<(), String> {
    if rt.find("cert-cancel").is_some()
        || rt.find("cert-ok").is_some()
        || rt.find("cert-source").is_some()
        || rt.find("cert-cloud-provider-trigger").is_some()
    {
        return Err("the Cloud signing dialog stayed open".into());
    }
    if std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())? != approval() {
        return Err("the original changed during the Cloud signing check".into());
    }
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err("Cloud signing left placement armed".into());
    }
    check_tabs(rt, dir, &[ORIGINAL], 0)?;
    Ok(())
}

#[derive(Clone, Copy, Default)]
struct KeychainBugs {
    unchecked: bool,
    disconnect: bool,
    rotate: bool,
}

fn is_under(elems: &[reader_desktop::rune::ElementInfo], mut parent: Option<usize>, root: usize) -> bool {
    while let Some(i) = parent {
        if i == root {
            return true;
        }
        parent = elems.get(i).and_then(|e| e.parent);
    }
    false
}

fn checkbox_checked(rt: &mut Rt, key: &str) -> Result<bool, String> {
    let mut stable: Option<bool> = None;
    for _ in 0..120 {
        let elems = rt.elements();
        let root = elems
            .iter()
            .position(|e| !e.exiting && e.key.as_deref() == Some(key))
            .ok_or_else(|| format!("checkbox {key} is missing"))?;
        if elems[root].role != "checkbox" {
            return Err(format!("{key} has role {:?}, not checkbox", elems[root].role));
        }
        let mark = elems
            .iter()
            .position(|e| !e.exiting && e.key.as_deref() == Some("mark") && is_under(&elems, e.parent, root))
            .ok_or_else(|| format!("checkbox {key} has no check mark"))?;
        let opacity = elems[mark].opacity * elems[mark].layer_opacity;
        let on = opacity > 0.5;
        let settled = if on { opacity > 0.95 } else { opacity < 0.05 };
        if settled && stable == Some(on) {
            return Ok(on);
        }
        stable = settled.then_some(on);
        rt.frame(FRAME);
    }
    let elems = rt.elements();
    let root = elems
        .iter()
        .position(|e| !e.exiting && e.key.as_deref() == Some(key))
        .ok_or_else(|| format!("checkbox {key} is missing"))?;
    let mark = elems
        .iter()
        .position(|e| !e.exiting && e.key.as_deref() == Some("mark") && is_under(&elems, e.parent, root))
        .ok_or_else(|| format!("checkbox {key} has no check mark"))?;
    Ok(elems[mark].opacity * elems[mark].layer_opacity > 0.5)
}

fn walk_regular_files(dir: &Path, visit: &mut impl FnMut(&Path)) -> std::io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk_regular_files(&entry.path(), visit)?;
        } else if kind.is_file() {
            visit(&entry.path());
        }
    }
    Ok(())
}

fn assert_no_plaintext_token(root: &Path, needles: &[&str]) -> Result<(), String> {
    let dir = root.join("dirs");
    if !dir.is_dir() {
        return Ok(());
    }
    let mut hit: Option<(PathBuf, &str)> = None;
    let mut visit = |path: &Path| {
        if hit.is_some() {
            return;
        }
        let Ok(bytes) = std::fs::read(path) else {
            return;
        };
        for needle in needles {
            if !needle.is_empty() && bytes.windows(needle.len()).any(|window| window == needle.as_bytes()) {
                hit = Some((path.to_path_buf(), *needle));
                return;
            }
        }
    };
    walk_regular_files(&dir, &mut visit).map_err(|e| format!("walk {}: {e}", dir.display()))?;
    if let Some((path, needle)) = hit {
        return Err(format!("plaintext token {needle:?} found in {}", path.display()));
    }
    Ok(())
}

fn wait_cloud_step(rt: &mut Rt) -> Result<(), String> {
    until(rt, |rt| {
        rt.find("cert-cloud-sign-in").is_some()
            || rt.find("cert-cloud-details").is_some()
            || rt.find("cert-cloud-approve").is_some()
            || rt.find("cert-cloud-copy").is_some()
            || rt.find("cert-cloud-url-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })
}

fn wait_cloud_signed_in(rt: &mut Rt) -> Result<(), String> {
    until(rt, |rt| {
        rt.find("cert-cloud-details").is_some()
            || rt.find("cert-cloud-approve").is_some()
            || rt.find("cert-cloud-error").is_some()
    })
}

fn open_cloud_connect(rt: &mut Rt, url: Option<&str>, ca: Option<&Path>) -> Result<(), String> {
    command(rt, "sign-with-a-certificate")?;
    require_visible(rt, "cert-source", "certificate source screen")?;
    click(rt, "cert-cloud")?;
    if let Some(url) = url {
        require_visible(rt, "cert-cloud-url", "Cloud server address input")?;
        set_ui_text(rt, "cert-cloud-url", url)?;
        if let Some(ca) = ca {
            if rt.find("cert-cloud-ca").is_none() {
                click(rt, "cert-cloud-ca-open")?;
            }
            click(rt, "cert-cloud-ca")?;
            choose(rt, FileDialogKind::Open, "der", Some(ca.to_path_buf()))?;
        }
    }
    click(rt, "cert-ok")?;
    wait_cloud_step(rt)
}

fn close_cloud(rt: &mut Rt) -> Result<(), String> {
    click(rt, "cert-cancel")?;
    if rt.find("cert-cancel").is_some() || rt.find("cert-source").is_some() {
        return Err("the Cloud dialog stayed open after Cancel".into());
    }
    Ok(())
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_digit(bytes[i + 1]), hex_digit(bytes[i + 2])) {
                    out.push(hi * 16 + lo);
                    i += 3;
                    continue;
                }
                out.push(bytes[i]);
                i += 1;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn percent_encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn query_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next().unwrap_or("");
    for pair in query.split('&') {
        let Some((key, value)) = pair.split_once('=') else {
            continue;
        };
        if percent_decode(key) == name {
            return Some(percent_decode(value));
        }
    }
    None
}

fn send_loopback_callback(redirect_uri: &str, code: &str, state: &str) -> Result<(), String> {
    let rest = redirect_uri
        .strip_prefix("http://")
        .ok_or_else(|| format!("callback redirect is not http: {redirect_uri}"))?;
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_string()),
    };
    let target = format!(
        "{path}?code={}&state={}",
        percent_encode_component(code),
        percent_encode_component(state),
    );
    let mut stream = std::net::TcpStream::connect(authority)
        .map_err(|e| format!("connect to callback {authority}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let request = format!(
        "GET {target} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).map_err(|e| format!("write callback: {e}"))?;
    let mut buf = [0u8; 1024];
    let _ = stream.read(&mut buf);
    Ok(())
}

fn cloud_keychain(rt: &mut Rt, dir: &Path, bugs: KeychainBugs) -> Result<(), String> {
    let (_server, url, ca, ctrl) = crate::signatures::csc_eutl::desktop_keychain_provider(dir)?;
    let kc = reader_desktop::test_keychain::reset_memory();
    let needles = [
        "access-123",
        "refresh-123",
        "refresh-rot-1",
        "refresh-rot-2",
        "access-rot-1",
        "access-rot-2",
        "654321",
        "client-secret",
    ];

    // Case 1: default OFF keeps the token in memory only, in no keychain entry or plaintext file.
    open_cloud_connect(rt, Some(&url), Some(&ca))?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in step")?;
    require_visible(rt, "cert-cloud-keep-signed-in-row", "keychain: keep signed in row")?;
    require_visible(rt, "cert-cloud-keep-signed-in", "keychain: keep signed in checkbox")?;
    require_clickable(rt, "cert-cloud-keep-signed-in", "keychain: keep signed in checkbox")?;
    if checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in starts checked".into());
    }
    require_preview_geometry(rt, "certificate-cloud-signin")?;

    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: bearer token input")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: default-off token sign-in")?;
    if bugs.unchecked {
        kc.seed_token(&url, "access-123");
    }
    if !kc.is_empty() {
        return Err(format!("keychain: default-off sign-in stored {} keychain entries", kc.len()));
    }
    assert_no_plaintext_token(dir, &needles)?;

    close_cloud(rt)?;
    open_cloud_connect(rt, None, None)?;
    if rt.find("cert-cloud-details").is_some() {
        return Err("keychain: default-off session was restored after reopening".into());
    }
    require_visible(rt, "cert-cloud-sign-in", "keychain: reopened default-off sign-in")?;
    if checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not reset to unchecked after reopening".into());
    }

    // Case 2: opt-in stores the access token, restores it, and Disconnect removes it.
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: bearer token input")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not toggle on".into());
    }
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: opt-in token sign-in")?;
    if !kc.contains_url(&url) {
        return Err("keychain: opt-in sign-in stored no session".into());
    }
    let stored = kc.get_json(&url).ok_or("keychain: stored session is unreadable")?;
    if !stored.contains("access-123") {
        return Err(format!("keychain: stored token session lacks access-123: {stored}"));
    }
    for forbidden in ["client_secret", "pin", "otp", "sad"] {
        if stored.contains(forbidden) {
            return Err(format!("keychain: stored session contains {forbidden:?}: {stored}"));
        }
    }
    assert_no_plaintext_token(dir, &needles)?;

    close_cloud(rt)?;
    open_cloud_connect(rt, None, None)?;
    if rt.find("cert-cloud-sign-in").is_some() {
        return Err("keychain: opt-in session did not restore straight to details".into());
    }
    require_visible(rt, "cert-cloud-details", "keychain: restored token session")?;
    require_visible(rt, "cert-holder", "keychain: restored credential card")?;
    require_visible(rt, "cert-cloud-cred-trigger", "keychain: restored credential picker")?;

    if bugs.disconnect {
        kc.set_ignore_delete(true);
    }
    click(rt, "cert-cloud-disconnect")?;
    require_visible(rt, "cert-cloud-url", "keychain: connect step after disconnect")?;
    if kc.contains_url(&url) || !kc.is_empty() {
        kc.set_ignore_delete(false);
        return Err("keychain: disconnect left the stored session in the keychain".into());
    }
    kc.set_ignore_delete(false);

    click(rt, "cert-ok")?;
    wait_cloud_step(rt)?;
    if rt.find("cert-cloud-details").is_some() {
        return Err("keychain: session remained after disconnect".into());
    }
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in after disconnect")?;

    // Case 3: browser PKCE stores only the refresh token, restores, rotates it twice, then signs.
    ctrl.reset_tokens();
    ctrl.set_rotate_refresh(true);
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-0")?;
    require_visible(rt, "cert-cloud-client-id", "keychain: browser client id")?;
    set_ui_text(rt, "cert-cloud-client-id", "client-id")?;
    click(rt, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not toggle on for browser sign-in".into());
    }
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        rt.find("cert-cloud-copy").is_some()
            || rt.find("cert-cloud-error").is_some()
            || rt.find("cert-cloud-client-id-error").is_some()
    })?;
    if rt.find("cert-cloud-copy").is_none() {
        let err = texts_in(rt, "cert-cloud-error").join(" ");
        return Err(format!("keychain: browser sign-in did not offer the authorize link: {err}"));
    }
    click(rt, "cert-cloud-copy")?;
    let write = rt.take_copy_request().ok_or("keychain: Copy link wrote nothing to the clipboard")?;
    let authorize = write.content().text().to_owned();
    let redirect_uri = query_param(&authorize, "redirect_uri").ok_or("keychain: authorize URL lacks redirect_uri")?;
    let state = query_param(&authorize, "state").ok_or("keychain: authorize URL lacks state")?;
    let challenge = query_param(&authorize, "code_challenge").ok_or("keychain: authorize URL lacks code_challenge")?;
    if query_param(&authorize, "client_id").as_deref() != Some("client-id") {
        return Err(format!("keychain: authorize URL does not name client-id: {authorize}"));
    }
    ctrl.register_code("auth-code-1", &challenge, &redirect_uri);
    send_loopback_callback(&redirect_uri, "auth-code-1", &state)?;
    until(rt, |rt| {
        rt.find("cert-cloud-details").is_some()
            || rt.find("cert-cloud-error").is_some()
            || rt.find("cert-cloud-token-error").is_some()
    })?;
    require_visible(rt, "cert-cloud-details", "keychain: browser sign-in details")?;

    let stored = kc.get_json(&url).ok_or("keychain: browser sign-in stored no session")?;
    if !stored.contains("refresh-123") {
        return Err(format!("keychain: browser session lacks refresh-123: {stored}"));
    }
    if stored.contains("access-123") {
        return Err(format!("keychain: browser session also stored access-123: {stored}"));
    }
    close_cloud(rt)?;

    if bugs.rotate {
        kc.set_ignore_update(true);
    }
    open_cloud_connect(rt, None, None)?;
    require_visible(rt, "cert-cloud-details", "keychain: first browser restore")?;
    if ctrl.refresh_count() != 1 {
        kc.set_ignore_update(false);
        return Err(format!("keychain: first restore refreshed {} times, expected 1", ctrl.refresh_count()));
    }
    if ctrl.active_refresh_token().as_deref() != Some("refresh-rot-1") {
        kc.set_ignore_update(false);
        return Err(format!("keychain: first restore active refresh token {:?}", ctrl.active_refresh_token()));
    }
    let stored = kc.get_json(&url).ok_or("keychain: first restore lost the keychain entry")?;
    if !stored.contains("refresh-rot-1") || stored.contains("refresh-123") {
        kc.set_ignore_update(false);
        return Err(format!("keychain: first restore did not save rotated refresh token: {stored}"));
    }
    kc.set_ignore_update(false);

    close_cloud(rt)?;
    open_cloud_connect(rt, None, None)?;
    require_visible(rt, "cert-cloud-details", "keychain: second browser restore")?;
    if ctrl.refresh_count() != 2 {
        return Err(format!("keychain: second restore refreshed {} times, expected 2", ctrl.refresh_count()));
    }
    let stored = kc.get_json(&url).ok_or("keychain: second restore lost the keychain entry")?;
    if !stored.contains("refresh-rot-2") {
        return Err(format!("keychain: second restore did not save refresh-rot-2: {stored}"));
    }

    let out = dir.join("cloud-keychain-signed.pdf");
    let _ = std::fs::remove_file(&out);
    click(rt, "cert-ok")?;
    choose(rt, FileDialogKind::Save, "pdf", Some(out.clone()))?;
    until(rt, |rt| rt.find("cert-cloud-approve").is_some() || rt.find("cert-cloud-error").is_some())?;
    require_visible(rt, "cert-cloud-approve", "keychain: approve step from restored session")?;
    require_visible(rt, "cert-cloud-otp-row", "keychain: OTP row")?;
    set_ui_text(rt, "cert-cloud-otp", "654321")?;
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        (rt.state.tabs.len() == 2 && out.exists())
            || rt.find("cert-cloud-otp-error").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    if rt.state.tabs.len() != 2 || !out.exists() {
        return Err(format!(
            "keychain: restored session did not sign the PDF (tabs={}, err={:?})",
            rt.state.tabs.len(),
            rt.state.edit.error
        ));
    }
    let pdf = std::fs::read(&out).map_err(|e| e.to_string())?;
    if pdf.is_empty() || !pdf.starts_with(b"%PDF-") {
        return Err("keychain: signed copy is not a valid PDF".into());
    }
    rt.state.close_tab(1);
    settle(rt);
    let _ = std::fs::remove_file(&out);

    let stored = kc.get_json(&url).ok_or("keychain: signing dropped the stored session")?;
    if stored.contains("654321") || stored.contains("sad") {
        return Err(format!("keychain: stored session contains OTP or SAD: {stored}"));
    }
    assert_no_plaintext_token(dir, &needles)?;

    // Case 4: a transient failure keeps the saved session and Step 2 Back keeps it too.
    ctrl.set_transient_failure(1);
    open_cloud_connect(rt, None, None)?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in after transient failure")?;
    if live_element(rt, "cert-cloud-session-expired").is_some() {
        return Err("keychain: transient failure showed the session-expired notice".into());
    }
    require_visible(rt, "cert-cloud-error", "keychain: transient failure inline error")?;
    let stored = kc.get_json(&url).ok_or("keychain: transient failure deleted the saved session")?;
    if !stored.contains("refresh-rot-2") {
        return Err(format!("keychain: transient failure changed the saved session: {stored}"));
    }
    click(rt, "cert-back")?;
    require_visible(rt, "cert-cloud-url", "keychain: connect step after Step 2 Back")?;
    if !kc.contains_url(&url) {
        return Err("keychain: Step 2 Back deleted the saved session".into());
    }

    // Case 5: revoked tokens purge the stale keychain session with a calm inline notice.
    ctrl.revoke_tokens();
    click(rt, "cert-ok")?;
    wait_cloud_step(rt)?;
    if rt.find("cert-cloud-details").is_some() {
        return Err("keychain: revoked session restored to details".into());
    }
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in after revocation")?;
    if kc.contains_url(&url) {
        return Err("keychain: revoked session was not purged".into());
    }
    require_visible(rt, "cert-cloud-session-expired", "keychain: expired session notice")?;
    if checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in is checked after expired restore".into());
    }
    require_preview_geometry(rt, "certificate-cloud-expired")?;

    // Case 5b: a saved refresh token is never sent to a different token endpoint.
    ctrl.reset_tokens();
    let before = ctrl.refresh_count();
    kc.seed_browser_refresh(
        &url,
        "client-id",
        "https://other.example/csc/v2/oauth2/token",
        "refresh-123",
    );
    click(rt, "cert-back")?;
    require_visible(rt, "cert-cloud-url", "keychain: connect step before token endpoint pinning check")?;
    click(rt, "cert-ok")?;
    until(rt, |rt| {
        rt.find("cert-cloud-sign-in").is_some()
            || rt.find("cert-cloud-details").is_some()
            || rt.find("cert-cloud-error").is_some()
    })?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: mismatched token endpoint stays at sign-in")?;
    if ctrl.refresh_count() != before {
        return Err(format!(
            "keychain: mismatched token endpoint refreshed {} times, expected {before}",
            ctrl.refresh_count()
        ));
    }
    if rt.find("cert-cloud-details").is_some() {
        return Err("keychain: mismatched token endpoint restored the session".into());
    }
    kc.clear();

    // Case 6: removing the provider in Settings deletes its keychain session.
    ctrl.reset_tokens();
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: token input for provider removal")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not toggle on before removal".into());
    }
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: details before provider removal")?;
    if !kc.contains_url(&url) {
        return Err("keychain: sign-in did not store a session before removal".into());
    }

    // Signing in again with "Keep me signed in" off clears the prior saved session.
    click(rt, "cert-back")?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in before clearing saved session")?;
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: token input for clearing saved session")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    if checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not reset to unchecked after sign-in".into());
    }
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: details after re-sign-in without keep")?;
    if kc.contains_url(&url) {
        return Err("keychain: re-sign-in without keep signed in left the saved session".into());
    }

    // Restore a saved session so Settings removal has something to delete.
    click(rt, "cert-back")?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in before final token sign-in")?;
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: token input for final sign-in")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not toggle on for final sign-in".into());
    }
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: details before provider removal")?;
    if !kc.contains_url(&url) {
        return Err("keychain: sign-in did not store a session before removal".into());
    }
    close_cloud(rt)?;
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-nav-signatures")?;
    require_clickable(rt, "settings-cloud-remove-0", "keychain: saved provider remove button")?;
    click(rt, "settings-cloud-remove-0")?;
    if kc.contains_url(&url) || !kc.is_empty() {
        return Err("keychain: removing the provider left its stored session".into());
    }
    click(rt, "settings-back")?;

    // Case 7: an unavailable keychain still signs in for this run with an honest notice.
    kc.set_unavailable(true);
    open_cloud_connect(rt, Some(&url), Some(&ca))?;
    require_visible(rt, "cert-cloud-sign-in", "keychain: sign-in with unavailable keychain")?;
    click(rt, "cert-cloud-auth-trigger")?;
    click(rt, "cert-cloud-auth-option-2")?;
    require_visible(rt, "cert-cloud-token", "keychain: token input with unavailable keychain")?;
    set_ui_text(rt, "cert-cloud-token", "access-123")?;
    click(rt, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(rt, "cert-cloud-keep-signed-in")? {
        return Err("keychain: keep signed in did not toggle on with unavailable keychain".into());
    }
    click(rt, "cert-ok")?;
    wait_cloud_signed_in(rt)?;
    require_visible(rt, "cert-cloud-details", "keychain: details with unavailable keychain")?;
    require_visible(rt, "cert-cloud-keychain-unavailable", "keychain: unavailable notice")?;
    require_preview_geometry(rt, "certificate-cloud-unavailable")?;
    kc.set_unavailable(false);
    if !kc.is_empty() {
        return Err("keychain: unavailable keychain unexpectedly stored an entry".into());
    }
    assert_no_plaintext_token(dir, &needles)?;

    close_cloud(rt)?;
    rt.update(reader_desktop::settings::open);
    settle(rt);
    click(rt, "settings-nav-signatures")?;
    require_clickable(rt, "settings-cloud-remove-0", "keychain: remove provider after unavailable sign-in")?;
    click(rt, "settings-cloud-remove-0")?;
    click(rt, "settings-back")?;

    // Case 8: optional 2x captures across languages and themes.
    if std::env::var_os("READER_CAPTURE_SIG_SHOTS").is_some()
        && !CAPTURED_KEYCHAIN_SHOTS.swap(true, Ordering::SeqCst)
    {
        capture_keychain_shots_2x(dir, &url, &ca, &ctrl, &kc)?;
    }
    Ok(())
}

fn capture_keychain_state(rt: &mut Rt, dir: &Path, state: &str) -> Result<(), String> {
    let setting = std::env::var_os("READER_CAPTURE_SIG_SHOTS")
        .ok_or("keychain capture requested without READER_CAPTURE_SIG_SHOTS")?;
    let base = {
        let value = setting.to_string_lossy();
        if value.is_empty() || value == "1" {
            dir.join("signature-shots")
        } else {
            PathBuf::from(value.as_ref())
        }
    };
    std::fs::create_dir_all(&base)
        .map_err(|e| format!("create screenshot folder {}: {e}", base.display()))?;
    for (lang, dark) in [("en", false), ("en", true), ("de", false), ("ar", false), ("ar", true)] {
        reader_desktop::config::set("language", if lang == "en" { None::<&str> } else { Some(lang) });
        reader_desktop::i18n::reread();
        reader_desktop::config::set("appearance", Some(if dark { "dark" } else { "light" }));
        reader_desktop::appearance::reread();
        rt.set_system_dark(dark);
        rt.invalidate();
        settle(rt);
        for _ in 0..6 {
            rt.frame(FRAME);
        }
        let theme = if dark { "dark" } else { "light" };
        let name = format!("keychain-{state}-{lang}-{theme}");
        let px = rt
            .capture_subtree_pixels("certificate-dialog")
            .map_err(|e| format!("capture certificate-dialog for {name}: {e}"))?;
        let (w, h, rgba) = px
            .to_rgba()
            .ok_or_else(|| format!("certificate-dialog pixels unavailable for {name}"))?;
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, w, h);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .and_then(|mut writer| writer.write_image_data(&rgba))
            .map_err(|e| format!("encode screenshot {name}: {e}"))?;
        let path = base.join(format!("{name}.png"));
        std::fs::write(&path, png)
            .map_err(|e| format!("write screenshot {}: {e}", path.display()))?;
        if !path.is_file() {
            return Err(format!("screenshot {} was not written", path.display()));
        }
    }
    reader_desktop::config::set("language", None::<&str>);
    reader_desktop::i18n::reread();
    reader_desktop::config::set("appearance", None::<&str>);
    reader_desktop::appearance::reread();
    rt.set_system_dark(false);
    rt.invalidate();
    settle(rt);
    Ok(())
}

fn capture_keychain_shots_2x(
    dir: &Path,
    url: &str,
    ca: &Path,
    ctrl: &crate::signatures::csc_eutl::DesktopCscControl,
    kc: &Arc<reader_desktop::test_keychain::MemoryKeychain>,
) -> Result<(), String> {
    struct KeychainCleanup(Arc<reader_desktop::test_keychain::MemoryKeychain>);
    impl Drop for KeychainCleanup {
        fn drop(&mut self) {
            self.0.set_unavailable(false);
            self.0.set_ignore_delete(false);
            self.0.set_ignore_update(false);
            self.0.clear();
        }
    }
    struct AppearanceCleanup;
    impl Drop for AppearanceCleanup {
        fn drop(&mut self) {
            reader_desktop::config::set("language", None::<&str>);
            reader_desktop::i18n::reread();
            reader_desktop::config::set("appearance", None::<&str>);
            reader_desktop::appearance::reread();
        }
    }
    let _appearance = AppearanceCleanup;
    let _cleanup = KeychainCleanup(kc.clone());

    kc.set_unavailable(false);
    kc.set_ignore_delete(false);
    kc.set_ignore_update(false);
    kc.clear();
    ctrl.reset_tokens();
    ctrl.set_rotate_refresh(false);

    let app = reader_desktop::build_headless_app(WINDOW);
    let mut rt2 = app.headless_runtime(WINDOW, Env::new(false, 2.0));
    rt2.frame(FRAME);
    open_tab(&mut rt2, &dir.join(ORIGINAL))?;

    open_cloud_connect(&mut rt2, Some(url), Some(ca))?;
    require_visible(&rt2, "cert-cloud-sign-in", "keychain shots: sign-in step")?;
    capture_keychain_state(&mut rt2, dir, "step2-unchecked")?;

    click(&mut rt2, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(&mut rt2, "cert-cloud-keep-signed-in")? {
        return Err("keychain shots: checkbox did not check".into());
    }
    capture_keychain_state(&mut rt2, dir, "step2-checked")?;

    click(&mut rt2, "cert-back")?;
    require_visible(&rt2, "cert-cloud-url", "keychain shots: connect step")?;
    kc.seed_browser_refresh(url, "client-id", &format!("{url}/csc/v2/oauth2/token"), "refresh-123");
    ctrl.revoke_tokens();
    click(&mut rt2, "cert-ok")?;
    wait_cloud_step(&mut rt2)?;
    require_visible(&rt2, "cert-cloud-sign-in", "keychain shots: expired sign-in")?;
    require_visible(&rt2, "cert-cloud-session-expired", "keychain shots: expired notice")?;
    capture_keychain_state(&mut rt2, dir, "step2-expired")?;

    click(&mut rt2, "cert-back")?;
    require_visible(&rt2, "cert-cloud-url", "keychain shots: connect step before restore")?;
    ctrl.reset_tokens();
    ctrl.set_rotate_refresh(false);
    kc.seed_browser_refresh(url, "client-id", &format!("{url}/csc/v2/oauth2/token"), "refresh-123");
    click(&mut rt2, "cert-ok")?;
    wait_cloud_step(&mut rt2)?;
    require_visible(&rt2, "cert-cloud-details", "keychain shots: restored details")?;
    capture_keychain_state(&mut rt2, dir, "step3-restored")?;

    close_cloud(&mut rt2)?;
    kc.clear();
    kc.set_unavailable(true);
    open_cloud_connect(&mut rt2, Some(url), Some(ca))?;
    require_visible(&rt2, "cert-cloud-sign-in", "keychain shots: unavailable sign-in")?;
    click(&mut rt2, "cert-cloud-auth-trigger")?;
    click(&mut rt2, "cert-cloud-auth-option-2")?;
    require_visible(&rt2, "cert-cloud-token", "keychain shots: token input")?;
    set_ui_text(&mut rt2, "cert-cloud-token", "access-123")?;
    click(&mut rt2, "cert-cloud-keep-signed-in")?;
    if !checkbox_checked(&mut rt2, "cert-cloud-keep-signed-in")? {
        return Err("keychain shots: checkbox did not check for unavailable sign-in".into());
    }
    click(&mut rt2, "cert-ok")?;
    wait_cloud_signed_in(&mut rt2)?;
    require_visible(&rt2, "cert-cloud-details", "keychain shots: unavailable details")?;
    require_visible(&rt2, "cert-cloud-keychain-unavailable", "keychain shots: unavailable notice")?;
    capture_keychain_state(&mut rt2, dir, "step3-unavailable")?;

    kc.set_unavailable(false);
    kc.clear();
    close_cloud(&mut rt2)?;
    rt2.update(reader_desktop::settings::open);
    settle(&mut rt2);
    click(&mut rt2, "settings-nav-signatures")?;
    if rt2.find("settings-cloud-remove-0").is_some() {
        click(&mut rt2, "settings-cloud-remove-0")?;
    }
    click(&mut rt2, "settings-back")?;
    Ok(())
}

fn prepare_eutl_fixtures(rt: &mut Rt, dir: &Path) -> Result<(PathBuf, PathBuf), String> {
    let samples = dir.join("eutl-samples");
    let _ = std::fs::remove_dir_all(&samples);
    crate::signatures::csc_eutl::write_sample_eutl_and_pdfs(&samples)?;
    let cache_dir = rt
        .state
        .dirs
        .as_ref()
        .ok_or("the app has no configuration folders")?
        .cache()
        .join("eutl");
    let cache_path = cache_dir.join(certificate::eutl::CACHE_FILE);
    std::fs::create_dir_all(&cache_dir).map_err(|e| format!("create EUTL cache folder: {e}"))?;
    let built = samples.join(certificate::eutl::CACHE_FILE);
    if !built.is_file() {
        return Err(format!("the sample writer did not produce {}", built.display()));
    }
    std::fs::copy(&built, &cache_path).map_err(|e| format!("copy EUTL cache into the app folders: {e}"))?;
    let store = certificate::eutl::EutlStore::open_file(&cache_path)
        .map_err(|e| format!("open prepared EUTL cache: {e}"))?;
    if store.meta().service_count == 0 || store.is_territory_missing("RO") {
        return Err("the prepared EUTL cache has no RO services".into());
    }
    Ok((samples, cache_path))
}

fn open_tab(rt: &mut Rt, path: &Path) -> Result<(), String> {
    rt.state.open_path(path.to_path_buf());
    settle(rt);
    let start = Instant::now();
    while rt.state.tab().is_none_or(|tab| tab.path.as_path() != path || tab.doc.is_none()) {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("{} did not open", path.display()));
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    Ok(())
}

fn wait_signature(rt: &mut Rt, what: &str, done: impl Fn(&Rt) -> bool) -> Result<(), String> {
    let start = Instant::now();
    while !done(rt) {
        if let Some(e) = &rt.state.edit.error {
            return Err(e.clone());
        }
        if rt.find("signature-error").is_some() {
            let words = texts_in(rt, "signature-error").join(" ");
            return Err(format!("{what}: signature panel reported a failure: {words}"));
        }
        if rt.find("sig-eutl-error").is_some() {
            let words = texts_in(rt, "sig-eutl-error").join(" ");
            return Err(format!("{what}: EUTL failed: {words}"));
        }
        if rt.find("sig-eutl-cancel").is_some() || has_text(rt, "signature-eutl", EUTL_DOWNLOADING_TEXT) {
            return Err(format!("{what}: EUTL started a download instead of using the cached list"));
        }
        if start.elapsed() > Duration::from_secs(10) {
            return Err(format!("{what}: timed out"));
        }
        std::thread::yield_now();
        rt.frame(FRAME);
    }
    settle(rt);
    Ok(())
}

fn open_inspector(rt: &mut Rt) -> Result<(), String> {
    if rt.find("signature-panel").is_some() {
        click(rt, "signature-close")?;
    }
    command(rt, "signatures")?;
    wait_signature(rt, "opening the Signature Inspector", |rt| rt.find("signature-row-0").is_some())
}

fn close_inspector(rt: &mut Rt) -> Result<(), String> {
    if rt.find("signature-panel").is_some() {
        click(rt, "signature-close")?;
        if rt.find("signature-panel").is_some() {
            return Err("the Signature Inspector did not close".into());
        }
    }
    Ok(())
}

fn require_inspector_toggle(rt: &Rt, off: bool) -> Result<(), String> {
    require_clickable(rt, "sig-eutl-toggle", "EU Trusted List switch")?;
    if rt.find("signature-eutl").is_none() {
        return Err("the Signature Inspector has no EU Trusted List section".into());
    }
    if off {
        if !has_text(rt, "signature-eutl", EUTL_ABOUT_TEXT) {
            return Err("the EU Trusted List switch does not look off".into());
        }
        if rt.find("sig-eutl-update").is_some() {
            return Err("the EU Trusted List switch is off but shows Update".into());
        }
    } else {
        if rt.find("sig-eutl-update").is_none() {
            return Err("the EU Trusted List switch is on but shows no Update control".into());
        }
        if !has_text(rt, "signature-eutl", EUTL_UPDATED_TEXT) {
            return Err("the cached EU Trusted List is not shown as loaded".into());
        }
    }
    Ok(())
}

fn check_eutl_used_cache(rt: &Rt, cache_path: &Path, cache_before: &[u8], label: &str) -> Result<(), String> {
    if rt.find("sig-eutl-cancel").is_some() || has_text(rt, "signature-eutl", EUTL_DOWNLOADING_TEXT) {
        return Err(format!("{label}: started a network download despite the cached list"));
    }
    if rt.find("sig-eutl-error").is_some() || rt.find("sig-eutl-try-again").is_some() {
        return Err(format!("{label}: EUTL refresh failed instead of using the cached list"));
    }
    if rt.find("sig-eutl-update").is_none() || !has_text(rt, "signature-eutl", EUTL_UPDATED_TEXT) {
        return Err(format!("{label}: cached list metadata was not loaded"));
    }
    let after = std::fs::read(cache_path).map_err(|e| format!("{label}: read EUTL cache: {e}"))?;
    if after.as_slice() != cache_before {
        return Err(format!("{label}: the cached list changed during an offline check"));
    }
    Ok(())
}

fn eutl_inspector(rt: &mut Rt, dir: &Path, bug_badge_when_off: bool) -> Result<(), String> {
    let (samples, cache_path) = prepare_eutl_fixtures(rt, dir)?;
    let cache_before = std::fs::read(&cache_path).map_err(|e| format!("read EUTL cache: {e}"))?;
    reader_desktop::config::set("signatures.eutl", None::<bool>);
    settle(rt);

    let qes = samples.join("qes.pdf");
    open_tab(rt, &qes)?;
    open_inspector(rt)?;
    require_inspector_toggle(rt, true)?;
    let mut qes_off_badge = has_exact_text(rt, "signature-list", "QES");
    if bug_badge_when_off {
        // The planted fault keeps the QES badge from the old cached-list view on screen.
        qes_off_badge = true;
    }
    if qes_off_badge {
        return Err("QES badge shown while the EU Trusted List is off".into());
    }
    if has_exact_text(rt, "signature-list", "QESeal") {
        return Err("QESeal badge shown while the EU Trusted List is off".into());
    }
    if !list_label_contains(rt, NOT_CHECKED_TEXT) {
        return Err(format!("off list row does not say {NOT_CHECKED_TEXT:?}"));
    }
    capture_shot(rt, dir, "signature-panel", "sig-eutl-off");
    click(rt, "signature-row-0")?;
    require_visible(rt, "signature-details", "signature details")?;
    if !has_exact_text(rt, "signature-details", NOT_CHECKED_TEXT) {
        return Err(format!("off details do not show {NOT_CHECKED_TEXT:?}"));
    }
    if has_exact_text(rt, "signature-details", "QES") || has_exact_text(rt, "signature-details", "QESeal") {
        return Err("off details show a qualified badge".into());
    }
    click(rt, "signature-back")?;
    wait_signature(rt, "returning to the signature list", |rt| rt.find("signature-row-0").is_some())?;

    click(rt, "sig-eutl-toggle")?;
    wait_signature(rt, "re-verifying with the EU Trusted List on", |rt| {
        has_exact_text(rt, "signature-list", "QES") && list_label_contains(rt, QES_TEXT)
    })?;
    require_inspector_toggle(rt, false)?;
    check_eutl_used_cache(rt, &cache_path, &cache_before, "after re-verifying with EUTL on")?;
    capture_shot(rt, dir, "signature-panel", "sig-eutl-qes");
    click(rt, "signature-row-0")?;
    require_visible(rt, "signature-details", "QES signature details")?;
    if !has_exact_text(rt, "signature-details", QES_TEXT) {
        return Err(format!("on details do not show {QES_TEXT:?}"));
    }
    if !has_exact_text(rt, "signature-details", "QES") {
        return Err("on details do not show the QES badge".into());
    }
    click(rt, "signature-back")?;
    wait_signature(rt, "returning to the signature list", |rt| rt.find("signature-row-0").is_some())?;

    click(rt, "sig-eutl-toggle")?;
    wait_signature(rt, "re-verifying with the EU Trusted List off", |rt| {
        !has_exact_text(rt, "signature-list", "QES") && list_label_contains(rt, NOT_CHECKED_TEXT)
    })?;
    require_inspector_toggle(rt, true)?;
    if std::fs::read(&cache_path).map_err(|e| e.to_string())?.as_slice() != cache_before {
        return Err("toggling EUTL changed the cached list without a download".into());
    }

    click(rt, "sig-eutl-toggle")?;
    wait_signature(rt, "re-verifying QES with the EU Trusted List on", |rt| {
        has_exact_text(rt, "signature-list", "QES") && list_label_contains(rt, QES_TEXT)
    })?;
    check_eutl_used_cache(rt, &cache_path, &cache_before, "re-enabling EUTL")?;
    close_inspector(rt)?;

    let qeseal = samples.join("qeseal.pdf");
    open_tab(rt, &qeseal)?;
    open_inspector(rt)?;
    require_inspector_toggle(rt, false)?;
    if !has_exact_text(rt, "signature-list", "QESeal") {
        return Err("QESeal PDF does not show the QESeal badge with the EU Trusted List on".into());
    }
    if has_exact_text(rt, "signature-list", "QES") {
        return Err("QESeal PDF shows the QES badge".into());
    }
    if !list_label_contains(rt, QESEAL_TEXT) {
        return Err(format!("QESeal PDF list row does not say {QESEAL_TEXT:?}"));
    }
    capture_shot(rt, dir, "signature-panel", "sig-eutl-qeseal");
    click(rt, "signature-row-0")?;
    require_visible(rt, "signature-details", "QESeal signature details")?;
    if !has_exact_text(rt, "signature-details", QESEAL_TEXT) {
        return Err(format!("QESeal details do not show {QESEAL_TEXT:?}"));
    }
    click(rt, "signature-back")?;
    wait_signature(rt, "returning to the QESeal signature list", |rt| rt.find("signature-row-0").is_some())?;
    close_inspector(rt)?;

    let ades = samples.join("ades-qc.pdf");
    open_tab(rt, &ades)?;
    open_inspector(rt)?;
    require_inspector_toggle(rt, false)?;
    if has_exact_text(rt, "signature-list", "QES") || has_exact_text(rt, "signature-list", "QESeal") {
        return Err("AdES-QC PDF shows a qualified badge".into());
    }
    if !list_label_contains(rt, ADES_QC_TEXT) {
        return Err(format!("AdES-QC list row does not say {ADES_QC_TEXT:?}"));
    }
    capture_shot(rt, dir, "signature-panel", "sig-eutl-ades-qc");
    click(rt, "signature-row-0")?;
    require_visible(rt, "signature-details", "AdES-QC signature details")?;
    if !has_exact_text(rt, "signature-details", ADES_QC_TEXT) {
        return Err(format!("AdES-QC details do not say {ADES_QC_TEXT:?}"));
    }
    if has_exact_text(rt, "signature-details", "QES") || has_exact_text(rt, "signature-details", "QESeal") {
        return Err("AdES-QC details show a qualified badge".into());
    }

    click(rt, "sig-eutl-toggle")?;
    wait_signature(rt, "turning the EU Trusted List off on AdES-QC", |rt| {
        has_exact_text(rt, "signature-details", NOT_CHECKED_TEXT)
            && !has_exact_text(rt, "signature-details", ADES_QC_TEXT)
    })?;
    require_inspector_toggle(rt, true)?;
    close_inspector(rt)?;
    Ok(())
}

fn check_eutl_inspector(rt: &Rt, dir: &Path) -> Result<(), String> {
    if rt.find("signature-panel").is_some() || rt.find("signature-root").is_some() {
        return Err("the Signature Inspector stayed open".into());
    }
    if reader_desktop::config::switch("signatures.eutl").unwrap_or(false) {
        return Err("the EU Trusted List switch stayed on after the check".into());
    }
    if std::fs::read(dir.join(ORIGINAL)).map_err(|e| e.to_string())? != approval() {
        return Err("the original changed during the EU Trusted List check".into());
    }
    if rt.file_dialog().is_some() || rt.state.edit.error.is_some() {
        return Err(format!("unexpected picker or action failure: {:?}", rt.state.edit.error));
    }
    if rt.state.edit.sg.placing.is_some() {
        return Err("the EU Trusted List check left placement armed".into());
    }
    for tab in &rt.state.tabs {
        if tab.edit.dirty() {
            return Err(format!("{} is dirty after the EU Trusted List check", tab.path.display()));
        }
        if let Some(why) = unsigned_edit(tab) {
            return Err(format!("EU Trusted List check left an edit on {}: {why}", tab.path.display()));
        }
    }
    Ok(())
}
