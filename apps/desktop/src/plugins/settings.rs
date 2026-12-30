//! Settings ▸ Plugins: the bundled and imported plugins, what each one asks for before it may run,
//! its health, contributions and scoped controls, and the ink preview for a signature style.

use super::Entry;
use crate::app::App;
use crate::settings::Page;
use reader_i18n::t;
use reader_plugins::Capability;
use rune::shape::Shape as Drawn;
use rune::{Cursor, Drag, El, LineCap, Phase, Tx, canvas_with, col, el, icon, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Switch};
use rune_theme_opencode::icons as ic;

pub const PAGE: Page = Page {
    id: "plugins",
    title: t::plugins_title,
    icon: &ic::EXTENSIONS,
    shown: |_| true,
    view: plugins,
};

/// The signature pad's measure, as the signing dialog draws it: the renderer's 896 × 320 texture at 2x.
const PAD_W: f32 = 448.0;
const PAD_H: f32 = 160.0;
const STROKE: f32 = 2.5;

fn plugins(s: &App, k: &Kit) -> El {
    let header = row()
        .w_full()
        .gap(16.0)
        .center_y()
        .child(
            text(t::plugins_about())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        );
    // App Store builds ship only the bundled plugins: no import button or hint.
    #[cfg(not(feature = "mas"))]
    let header = header.child(
        Button::new(t::plugins_import())
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Regular)
            .on_press(super::import)
            .build(k)
            .key("plugins-import"),
    );
    let mut top = col().key("plugins-top").w_full().gap(12.0).child(header);
    #[cfg(not(feature = "mas"))]
    {
        top = top.child(
            text(t::plugins_import_hint())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap()
                .w_full(),
        );
    }
    if let Some(error) = &s.plugins.error {
        top = top.child(crate::chrome::inline_error("plugins-import-error", error.clone(), k));
    }
    let mut list = col().key("plugins-list").w_full().gap(16.0);
    for i in 0..s.plugins.entries.len() {
        list = list.child(plugin_card(s, i, k));
    }
    col().key("plugins-page").w_full().gap(24.0).child(top).children(builtin_formats(k)).child(list)
}

/// Built-in document formats (on unless turned off), each a non-removable switch row.
fn builtin_formats(k: &Kit) -> Option<El> {
    let formats = reader_core::FormatRegistry::global().all_meta();
    if formats.is_empty() {
        return None;
    }
    let mut rows = vec![row()
        .key("plugins-builtin-formats-about")
        .w_full()
        .py(12.0)
        .child(text(t::plugins_builtin_formats_about()).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().w_full().min_w(0.0))];
    for meta in formats {
        let on = reader_core::FormatRegistry::global().is_enabled(meta.id);
        let (id, settings_id) = (meta.id, meta.settings_id);
        let switch = Switch::new(on)
            .label(meta.display_name)
            .hide_label()
            .on_toggle(move |_: &mut App| crate::config::set_format_enabled(id, settings_id, !on))
            .build(crate::chrome::switch_kit(k.dark))
            .key(format!("format-toggle-{settings_id}"));
        let about = t::format_read_only_desc(meta.display_name);
        rows.push(crate::settings::setting(k, &format!("format-{settings_id}"), meta.display_name, Some(about.as_str()), Some(switch)));
    }
    Some(crate::settings::section(k, "plugins-builtin-formats", Some(t::plugins_builtin_formats()), rows))
}

fn permission(capability: Capability) -> &'static str {
    match capability {
        Capability::DocumentRead => t::plugins_read(),
        Capability::DocumentEdit => t::plugins_edit(),
        Capability::UiSurface => t::plugins_ui(),
        Capability::CanvasShader => t::plugins_shader(),
        Capability::GpuOffscreen => t::plugins_gpu(),
        Capability::StorageLocal => t::plugins_storage(),
        Capability::TextOutput => t::plugins_output(),
        Capability::AnnotationsRead => t::plugins_annotations_read(),
        Capability::OutlineRead => t::plugins_outline_read(),
        Capability::PageText => t::plugins_page_text(),
        Capability::LinksResolve => t::plugins_links_resolve(),
        Capability::PagePreview => t::plugins_page_preview(),
        Capability::ExportText => t::plugins_export_text(),
        Capability::ExportImage => t::plugins_export_image(),
        Capability::MetadataPropose => t::plugins_metadata_propose(),
        Capability::OcrRequest => t::plugins_ocr_request(),
        Capability::PageShader => t::plugins_page_shader(),
        Capability::PdfQuery => t::plugins_pdf_query(),
        Capability::PageOverlay => t::plugins_page_overlay(),
        Capability::VectorRecipe => t::plugins_vector_recipe(),
        Capability::TableCompute => t::plugins_table_compute(),
    }
}

fn plugin_card(s: &App, i: usize, k: &Kit) -> El {
    let entry = &s.plugins.entries[i];
    let manifest = &entry.package.manifest;
    let plugin_id = manifest.id.as_str();
    let target = super::Target::new(entry);
    let name = manifest.name.clone();
    let enabled = entry.enabled;
    let switch = Switch::new(enabled)
        .label(name.clone())
        .hide_label()
        .on_toggle(move |s: &mut App| {
            let Some(i) = target.index(s) else { return };
            if enabled {
                super::disable(s, i);
            } else {
                super::enable(s, i);
            }
        })
        .build(crate::chrome::switch_kit(k.dark))
        .key(format!("plugins-toggle-{plugin_id}"));

    let (status, status_color) = if entry.enabled {
        if entry.busy() {
            (t::plugins_running(), k.c.text_accent)
        } else {
            (t::plugins_enabled(), k.c.text_muted)
        }
    } else {
        (t::plugins_disabled(), k.c.text_muted)
    };

    let header = row()
        .key(format!("plugins-header-{plugin_id}"))
        .w_full()
        .gap(12.0)
        .center_y()
        .child(
            col()
                .gap(2.0)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .child(text(name).font(k.ty.ui_medium).color(k.c.text_strong).truncate())
                .child(
                    text(format!("{} · {}", manifest.id, manifest.version))
                        .font(k.ty.small)
                        .color(k.c.text_muted)
                        .wrap_anywhere(),
                ),
        )
        .child(text(status.to_owned()).font(k.ty.small).color(status_color))
        .child(switch);

    let mut card = col()
        .key(format!("plugins-card-{plugin_id}"))
        .w_full()
        .gap(12.0)
        .padding(16.0)
        .radius(8.0)
        .fill(k.c.layer_01)
        .border(1.0, k.c.border_muted)
        .child(header);

    let mut body = col().key(format!("plugins-body-{plugin_id}")).w_full().gap(12.0);
    let mut has_body = false;

    if entry.fault.is_some() {
        body = body.child(crate::chrome::inline_error(
            &format!("plugins-fault-{plugin_id}"),
            t::plugins_fault().to_owned(),
            k,
        ));
        has_body = true;
    }

    if !manifest.capabilities.is_empty() {
        let mut permissions = col().key(format!("plugins-permissions-{plugin_id}")).w_full().gap(6.0);
        for capability in &manifest.capabilities {
            permissions = permissions.child(
                row()
                    .w_full()
                    .gap(8.0)
                    .items_start()
                    .child(icon(&ic::CHECK, 14.0).color(k.c.icon_muted).mt(1.0))
                    .child(
                        text(permission(*capability).to_owned())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .shrink()
                            .min_w(0.0),
                    ),
            );
        }
        body = body.child(permissions);
        has_body = true;
    }

    if let Some(actions) = actions(target, plugin_id, entry, k) {
        body = body.child(actions);
        has_body = true;
    }

    if entry.enabled && entry.fault.is_none() && (entry.frame.as_ref().is_some_and(|frame| !frame.controls.is_empty()) || super::delivery::present(s, i)) {
        body = body.child(super::controls::scoped(s, i, k, "settings"));
        has_body = true;
    }

    if let Some(output) = super::actions::output(s, entry, k, "settings") {
        body = body.child(output);
        has_body = true;
    }
    if let Some(preview) = preview(target, plugin_id, entry, k) {
        body = body.child(preview);
        has_body = true;
    }

    if has_body {
        card = card.child(el().w_full().h(1.0).fill(k.c.border_muted)).child(body);
    }

    let mut footer = Vec::new();
    if entry.enabled || entry.fault.is_some() {
        footer.push(
            Button::new(t::plugins_reload())
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .icon(&ic::REFRESH)
                .on_press(move |s: &mut App| {
                    if let Some(i) = target.index(s) {
                        super::reload(s, i);
                    }
                })
                .build(k)
                .key(format!("plugins-reload-{plugin_id}")),
        );
    }
    if !reader_plugins::is_bundled(plugin_id) {
        footer.push(
            Button::new(t::plugins_remove())
                .variant(ButtonVariant::Danger)
                .control_size(ControlSize::Regular)
                .on_press(move |s: &mut App| {
                    if let Some(i) = target.index(s) {
                        super::remove(s, i);
                    }
                })
                .build(k)
                .key(format!("plugins-remove-{plugin_id}")),
        );
    }
    if !footer.is_empty() {
        card = card.child(
            row()
                .key(format!("plugins-footer-{plugin_id}"))
                .w_full()
                .gap(8.0)
                .justify_end()
                .center_y()
                .flex_wrap()
                .children(footer),
        );
    }
    card
}

/// The contributions an enabled plugin offers, as buttons that run each one through the host.
fn actions(target: super::Target, plugin_id: &str, entry: &Entry, k: &Kit) -> Option<El> {
    if !entry.enabled || entry.fault.is_some() {
        return None;
    }
    let contributes = &entry.package.manifest.contributes;
    let groups: [(&str, &[String]); 3] = [
        ("command", contributes.commands.as_slice()),
        ("tool", contributes.tools.as_slice()),
        ("export", contributes.export_actions.as_slice()),
    ];
    let mut buttons = Vec::new();
    for (kind, ids) in groups {
        for action_id in ids {
            let action = action_id.clone();
            let title = if kind == "command" && ids.len() == 1 {
                t::plugins_run().into()
            } else {
                action_id.clone()
            };
            buttons.push(
                Button::new(title)
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .help(t::plugins_run())
                    .on_press(move |s: &mut App| {
                        if let Some(i) = target.index(s) {
                            super::run(s, i, &action);
                        }
                    })
                    .build(k)
                    .key(format!("plugins-{kind}-{plugin_id}-{action_id}")),
            );
        }
    }
    if buttons.is_empty() {
        None
    } else {
        Some(
            row()
                .key(format!("plugins-actions-{plugin_id}"))
                .w_full()
                .gap(8.0)
                .flex_wrap()
                .children(buttons),
        )
    }
}

/// A canvas shader with a signature style contribution gets the ink preview pad.
fn is_signature_entry(entry: &Entry) -> bool {
    let manifest = &entry.package.manifest;
    manifest.has(Capability::CanvasShader)
        && manifest.has(Capability::DocumentEdit)
        && !manifest.contributes.signature_styles.is_empty()
}

fn preview(target: super::Target, plugin_id: &str, entry: &Entry, k: &Kit) -> Option<El> {
    if !entry.enabled || !is_signature_entry(entry) {
        return None;
    }
    let manifest = &entry.package.manifest;
    let style = manifest.name.clone();
    let header = row()
        .key(format!("plugins-style-{plugin_id}"))
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(t::plugins_style())
                .font(k.ty.ui_medium)
                .color(k.c.text_strong)
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
        .child(text(style).font(k.ty.small).color(k.c.text_muted).truncate());
    let clear = Button::new(t::clear())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Regular)
        .help(t::clear())
        .on_press(move |s: &mut App| {
            if let Some(i) = target.index(s) {
                super::clear(s, i);
            }
        })
        .build(k)
        .key(format!("plugins-clear-{plugin_id}"));
    let mut block = col()
        .key(format!("plugins-preview-{plugin_id}-field"))
        .w_full()
        .gap(10.0)
        .child(header);
    block = block.child(
        row()
            .w_full()
            .gap(12.0)
            .items_start()
            .flex_wrap()
            .child(pad(target, plugin_id, entry, k))
            .child(clear),
    );
    Some(block)
}

fn pad(target: super::Target, plugin_id: &str, entry: &Entry, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    let interactive = entry.enabled && entry.fault.is_none();
    let mut pad = el()
        .key(format!("plugins-preview-{plugin_id}"))
        .label(t::plugins_preview())
        .help(t::plugins_preview())
        .h(PAD_H)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .max_w(PAD_W)
        .radius(k.radius.md)
        .fill(paper.c.bg_base)
        .border(1.0, k.c.border_base)
        .center()
        .cursor(if interactive {
            Cursor::Crosshair
        } else {
            Cursor::Default
        })
        .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| {
            if d.phase == Phase::Up {
                return;
            }
            let Some(i) = target.index(s) else { return };
            let point = [
                if d.w > 0.0 { (d.x / d.w).clamp(0.0, 1.0) } else { 0.0 },
                if d.h > 0.0 { (d.y / d.h).clamp(0.0, 1.0) } else { 0.0 },
            ];
            super::draw(s, i, point, d.phase == Phase::Down);
        });
    if let Some(pixels) = &entry.pixels {
        pad = pad.pixels(pixels);
    } else if !entry.strokes.is_empty() {
        let ink = paper.c.text_base;
        let strokes = entry.strokes.clone();
        pad = pad.child(
            canvas_with(move |size, _| {
                let mut shape = Drawn::new();
                for stroke in &strokes {
                    let points: Vec<[f32; 2]> = stroke.iter().map(|p| [p[0] * size[0], p[1] * size[1]]).collect();
                    shape = match points.as_slice() {
                        [] => shape,
                        [only] => shape.line(*only, *only, STROKE, LineCap::Round, ink),
                        _ => shape.stroke(points, STROKE, ink),
                    };
                }
                shape
            })
            .w_full()
            .h_full(),
        );
    } else {
        pad = pad.child(text(t::plugins_preview()).font(k.ty.small).color(paper.c.text_faint));
    }
    pad
}
