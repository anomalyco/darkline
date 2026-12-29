//! The Settings draft only holds connection parameters. Authentication belongs to signing.
use crate::{
    app::App,
    chrome,
    edit::sign::certificate,
    own_menu::{self, At, Item, Rows},
    signatures::{self, SavedProvider},
};
use reader_i18n::t;
use reader_ops::edit::certificate::csc::{self, CscErrorKind};
use rune::{Direction, El, FileDialogOptions, TextEdit, Tx, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, Field, Kit, TextInput};
use rune_theme_opencode::icons as ic;
use std::{path::PathBuf, sync::mpsc};

#[derive(Default)]
pub(super) struct Draft {
    preset: Option<&'static csc::ProviderPreset>,
    url: TextEdit,
    client: TextEdit,
    ca: Option<PathBuf>,
    ca_open: bool,
    error: Option<String>,
    job: Option<mpsc::Receiver<Result<SavedProvider, CscErrorKind>>>,
}

impl Draft {
    /// The provider URL or client-id field holds an input method's composition.
    pub(super) fn composing(&self) -> bool {
        self.url.is_composing() || self.client.is_composing()
    }
}

fn draft(s: &mut App) -> &mut Draft {
    s.settings
        .provider
        .as_mut()
        .expect("provider editor is open")
}

fn connect(s: &mut App, tx: &mut Tx) {
    let Some(d) = &mut s.settings.provider else {
        return;
    };
    if d.job.is_some() {
        return;
    }
    let url = d.url.text.trim().to_owned();
    d.error = if url.is_empty() {
        Some(t::cert_cloud_url_needed().into())
    } else if csc::validate_https_url(&url, false).is_err() {
        Some(t::cert_cloud_https_only().into())
    } else {
        None
    };
    if d.error.is_some() {
        tx.focus_when_shown("settings-cloud-url", false);
        return;
    }
    let id = d.client.text.trim();
    let client_id = (!id.is_empty()).then(|| id.to_owned());
    let ca = d.ca.clone();
    let (send, rx) = mpsc::channel();
    d.job = Some(rx);
    if crate::background::spawn("provider-info", move || {
        let result = signatures::discover_provider(url.clone(), ca.clone())
            .map(|(_, _, info)| {
                let name = signatures::provider_name(&info.name);
                SavedProvider {
                    name: if name.is_empty() { url.clone() } else { name },
                    url,
                    client_id,
                    ca_path: ca.map(|p| p.to_string_lossy().into_owned()),
                }
            })
            .map_err(|e| e.kind);
        let _ = send.send(result);
        crate::boot::wake();
    })
    .is_err()
    {
        d.job = None;
        d.error = Some(t::cert_cloud_err_reach().into());
    }
}

// Dropping the editor drops the receiver. A late reply can never save a cancelled draft.
pub(crate) fn poll_provider(s: &mut App) -> bool {
    let Some(d) = &mut s.settings.provider else {
        return false;
    };
    let Some(job) = &d.job else { return false };
    let result = match job.try_recv() {
        Ok(result) => result,
        Err(mpsc::TryRecvError::Empty) => return false,
        Err(mpsc::TryRecvError::Disconnected) => Err(CscErrorKind::Network),
    };
    d.job = None;
    match result {
        Ok(provider) => {
            if signatures::remember_provider(s.dirs.as_ref(), provider) {
                s.settings.provider = None;
            } else {
                d.error = Some(t::settings_cloud_save_failed().into());
            }
        }
        Err(kind) => d.error = Some(certificate::provider_error(kind).into()),
    }
    true
}

fn pick_ca(_: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::cert_cloud_ca().into(),
        ..Default::default()
    }
    .filter("PEM, DER", &["pem", "crt", "cer", "der"]);
    crate::files::ask_open(tx, options, |s, paths, _| {
        if let Some(path) = paths.into_iter().next()
            && let Some(d) = &mut s.settings.provider
            && d.job.is_none()
        {
            d.ca = Some(path);
            d.error = None;
        }
    });
}

fn presets(s: &mut App) {
    let current = draft(s).preset;
    let mut rows =
        Rows::new().item(Item::new("custom", t::cert_cloud_custom()).checked(current.is_none()));
    for preset in csc::PRESETS {
        rows = rows.item(
            Item::new(preset.id, signatures::preset_name(preset)).checked(Some(preset) == current),
        );
    }
    own_menu::open(
        s,
        t::cert_cloud_provider(),
        rows.done(),
        At::Under("settings-cloud-preset".into()),
        |s, id, _| {
            let preset = csc::PRESETS.iter().find(|p| p.id == id);
            let d = draft(s);
            if d.preset != preset {
                *d = Draft {
                    preset,
                    url: TextEdit::new(preset.map_or("", |p| p.url)),
                    ca_open: preset.is_some_and(|p| p.needs_ca_hint),
                    ..Default::default()
                };
            }
        },
    );
}

fn editor(d: &Draft, k: &Kit) -> El {
    let busy = d.job.is_some();
    let label = d
        .preset
        .map(signatures::preset_name)
        .unwrap_or_else(|| t::cert_cloud_custom().into());
    let font = k.ty.ui;
    let preset = Button::new(label.clone())
        .variant(ButtonVariant::Outline)
        .control_size(rune_kit::ControlSize::Large)
        .label_with(move |_, ink| {
            text(label)
                .font(font)
                .color(ink)
                .truncate_middle()
                .grow(1.0)
                .min_w(0.0)
        })
        .trailing(icon(&ic::CHEVRON_DOWN, 12.0).color(k.c.icon_muted))
        .on_press(presets)
        .build(k)
        .w_full()
        .key("settings-cloud-preset");
    let url = TextInput::new(&d.url)
        .dir(Direction::Ltr)
        .autocorrect(false)
        .spellcheck(false)
        .label(t::cert_cloud_url())
        .placeholder(t::cert_cloud_url_placeholder())
        .invalid(d.error.is_some())
        .width(None)
        .on_edit(|s: &mut App| &mut draft(s).url)
        .on_change(|s: &mut App, _: &mut Tx| {
            let d = draft(s);
            d.error = None;
            d.preset = None;
        })
        .on_submit(connect)
        .build(k)
        .key("settings-cloud-url");
    let client = TextInput::new(&d.client)
        .dir(Direction::Ltr)
        .autocorrect(false)
        .spellcheck(false)
        .label(t::settings_cloud_client())
        .width(None)
        .on_edit(|s: &mut App| &mut draft(s).client)
        .on_submit(connect)
        .build(k)
        .key("settings-cloud-client");
    let mut fields = col()
        .w_full()
        .gap(12.0)
        .child(
            Field::new()
                .label(t::cert_cloud_provider())
                .control(preset)
                .build(k),
        )
        .child(
            Field::new()
                .label(t::cert_cloud_url())
                .control(url)
                .build(k),
        )
        .children(
            d.error
                .as_ref()
                .map(|e| chrome::inline_error("settings-cloud-error", e.clone(), k).w_full()),
        )
        .child(
            Field::new()
                .label(t::settings_cloud_client())
                .control(client)
                .build(k),
        );
    if d.ca_open || d.ca.is_some() {
        let ca = certificate::optional_file(
            k,
            "settings-cloud-ca",
            t::cert_cloud_ca_choose(),
            d.ca.as_deref(),
            pick_ca,
            |s| {
                let d = draft(s);
                d.ca = None;
                d.error = None;
            },
        );
        fields = fields.child(Field::new().label(t::cert_cloud_ca()).control(ca).build(k));
    } else {
        fields = fields.child(certificate::ca_disclosure(
            k,
            "settings-cloud-ca-open",
            |s| draft(s).ca_open = true,
        ));
    }
    let actions = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .justify_end()
        .child(
            Button::new(t::cancel())
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| s.settings.provider = None)
                .build(k)
                .key("settings-cloud-cancel"),
        )
        .child(
            chrome::busy_button(t::settings_cloud_connect(), busy, ButtonVariant::Submit, k)
                .on_press(connect)
                .build(k)
                .key("settings-cloud-save"),
        );
    col()
        .key("settings-cloud-editor")
        .w_full()
        .py(16.0)
        .gap(16.0)
        .child(if busy { fields.inert() } else { fields })
        .child(el().w_full().h(1.0).fill(k.c.border_muted))
        .child(actions)
}

pub(super) fn section(s: &App, k: &Kit) -> El {
    let providers = signatures::saved_providers(s.dirs.as_ref());
    let mut rows = Vec::new();
    if let Some(d) = &s.settings.provider {
        rows.push(editor(d, k));
    } else {
        let add = Button::new(t::settings_cloud_add())
            .variant(ButtonVariant::Outline)
            .on_press(|s: &mut App, tx: &mut Tx| {
                s.settings.provider = Some(Draft::default());
                tx.focus_when_shown("settings-cloud-url", false);
            })
            .build(k)
            .key("settings-cloud-add");
        if providers.is_empty() {
            rows.push(super::setting_marked(
                "cloud-empty",
                Some(icon(&ic::SHIELD, 20.0).color(k.c.icon_muted)),
                text(t::settings_cloud_empty())
                    .font(k.ty.ui_medium)
                    .color(k.c.text_strong)
                    .w_full()
                    .wrap(),
                Some(
                    text(t::settings_cloud_about())
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .w_full()
                        .wrap(),
                ),
                Some(add),
            ));
        } else {
            rows.push(
                row()
                    .w_full()
                    .py(12.0)
                    .center_y()
                    .gap(12.0)
                    .child(
                        text(t::settings_cloud_about())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0)
                            .wrap(),
                    )
                    .child(add),
            );
        }
    }
    for (i, p) in providers.into_iter().enumerate() {
        let name = signatures::provider_name(&p.name);
        let mut title = row().w_full().center_y().gap(8.0).child(
            text(name.clone())
                .font(k.ty.ui_medium)
                .color(k.c.text_strong)
                .truncate_middle()
                .min_w(0.0)
                .shrink(),
        );
        if p.client_id.is_some() {
            title = title.child(
                text(t::cert_cloud_client_id())
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .px(6.0)
                    .py(2.0)
                    .radius(5.0)
                    .fill(k.c.layer_02),
            );
        }
        let about = text(p.url.clone())
            .font(k.ty.small)
            .color(k.c.text_muted)
            .truncate_middle()
            .help(p.url.clone())
            .min_w(0.0)
            .shrink()
            .dir(Direction::Ltr);
        let about = row().w_full().child(about);
        let remove = Button::new(t::settings_cloud_remove())
            .variant(ButtonVariant::Ghost)
            .on_press(move |s: &mut App| signatures::remove_provider(s.dirs.as_ref(), &p.url))
            .build(k)
            .key(format!("settings-cloud-remove-{i}"))
            .label(t::settings_cloud_remove_named(&name));
        rows.push(super::setting_marked(
            &format!("cloud-provider-{i}"),
            Some(icon(&ic::SHIELD, 18.0).color(k.c.icon_muted)),
            title,
            Some(about),
            Some(remove),
        ));
    }
    super::section(
        k,
        "cloud-providers",
        Some(t::settings_cloud_providers()),
        rows,
    )
}
