//! The generic controls a plugin's frame asks for: labels, sliders, toggles, colour swatches and
//! buttons, drawn with Rune Kit. They are capped at the signature pad's 448 pt measure so the same
//! column fits Settings and the signature editor.

use crate::app::App;
use reader_plugins::Control;
use rune::{Color, Direction, El, Key, KeyEvent, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Slider, Switch};
use std::collections::BTreeMap;

/// The widest a control column grows: the signature pad's width.
const MAX_W: f32 = 448.0;

/// One plugin's controls, or an empty column while it has no frame.
pub fn controls(s: &App, i: usize, k: &Kit) -> El {
    let Some(entry) = s.plugins.entries.get(i) else {
        return col();
    };
    let Some(frame) = &entry.frame else { return col() };
    if frame.controls.is_empty() {
        return col();
    }
    // Scope keys by plugin index: the same controls can be mounted in Settings and in the
    // signature editor, and a plugin's own ids are only unique within one frame.
    let prefix = format!("plugin-{i}");
    let mut children = Vec::new();
    let mut buttons: Vec<El> = Vec::new();
    let mut action_group = 0usize;
    for (n, control) in frame.controls.iter().enumerate() {
        match control {
            Control::Button { id, label } => {
                let key = format!("{prefix}-control-{id}");
                let action = id.clone();
                let shown = label.clone();
                let button = Button::new(label.clone())
                    .variant(ButtonVariant::Neutral)
                    .control_size(ControlSize::Regular)
                    .label_with(move |font, ink| text(shown).font(font).color(ink).truncate().shrink().min_w(0.0))
                    .on_press(move |s: &mut App| super::run(s, i, &action))
                    .build(k)
                    .key(key)
                    .max_w(MAX_W)
                    .shrink()
                    .min_w(0.0);
                buttons.push(button);
            }
            other => {
                if !buttons.is_empty() {
                    children.push(actions_row(&prefix, &mut action_group, std::mem::take(&mut buttons)));
                }
                children.push(control_el(i, k, &prefix, &entry.values, n, other));
            }
        }
    }
    if !buttons.is_empty() {
        children.push(actions_row(&prefix, &mut action_group, buttons));
    }
    col()
        .key(format!("{prefix}-controls"))
        .w_full()
        .max_w(MAX_W)
        .gap(10.0)
        .children(children)
}

/// Consecutive buttons share one wrapping row, so a pair of commands sits side by side.
fn actions_row(prefix: &str, group: &mut usize, buttons: Vec<El>) -> El {
    let key = format!("{prefix}-actions-{group}");
    *group += 1;
    row()
        .key(key)
        .w_full()
        .max_w(MAX_W)
        .gap(8.0)
        .flex_wrap()
        .children(buttons)
}

fn control_el(plugin: usize, k: &Kit, prefix: &str, values: &BTreeMap<String, f64>, n: usize, control: &Control) -> El {
    match control {
        Control::Label { text: words } => text(words.clone())
            .key(format!("{prefix}-label-{n}"))
            .font(k.ty.ui)
            .color(k.c.text_base)
            .wrap_anywhere()
            .w_full(),
        Control::Slider {
            id,
            label,
            min,
            max,
            value,
        } => slider(plugin, k, prefix, values, id, label, [*min, *max, *value]),
        Control::Toggle { id, label, value } => toggle(plugin, k, prefix, values, id, label, *value),
        Control::Swatches {
            id,
            label,
            colors,
            value,
        } => swatches(plugin, k, prefix, values, id, label, (colors, *value)),
        Control::Button { .. } => unreachable!("buttons are collected in actions rows"),
    }
}

fn stored(values: &BTreeMap<String, f64>, id: &str) -> Option<f64> {
    values.get(id).copied().filter(|v| v.is_finite())
}

fn tabular(style: TextStyle) -> TextStyle {
    if style.features.is_empty() {
        style.features("'tnum' 1")
    } else {
        style
    }
}

/// A number that keeps its width while dragging: fixed decimals chosen from the range.
fn shown_number(value: f64, min: f64, max: f64) -> String {
    let value = if value.is_finite() { value.clamp(min, max) } else { min };
    let range = (max - min).abs();
    let decimals = if range >= 20.0 {
        0
    } else if range >= 2.0 {
        1
    } else if range >= 0.2 {
        2
    } else {
        3
    };
    let mut shown = format!("{value:.decimals$}");
    if shown.starts_with('-') && shown[1..].chars().all(|c| matches!(c, '0' | '.')) {
        shown.remove(0);
    }
    shown
}

fn slider(
    plugin: usize,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    [min, max, initial]: [f64; 3],
) -> El {
    let key = format!("{prefix}-control-{id}");
    let raw = stored(values, id).map_or(initial, |v| v.clamp(min, max));
    let shown = shown_number(raw, min, max);
    let lo = min as f32;
    let hi = max as f32;
    let head = row()
        .w_full()
        .gap(8.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(k.ty.ui)
                .color(k.c.text_base)
                .wrap_anywhere()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .a11y_hidden(),
        )
        .child(
            text(shown.clone())
                .font(tabular(k.ty.small))
                .color(k.c.text_muted)
                .dir(Direction::Auto)
                .a11y_hidden(),
        );
    let value = (raw as f32).clamp(lo, hi);
    let action = id.to_owned();
    let track = Slider::new(key.clone(), value)
        .range(lo..=hi)
        .label(label.to_owned())
        .hide_label()
        .value_text(shown)
        .fill()
        .on_change(move |s: &mut App, v: f32, _done: bool| super::change(s, plugin, action.clone(), v as f64))
        .build(k);
    col()
        .key(format!("{key}-field"))
        .w_full()
        .gap(4.0)
        .child(head)
        .child(track)
}

fn toggle(
    plugin: usize,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    initial: bool,
) -> El {
    let key = format!("{prefix}-control-{id}");
    let on = stored(values, id).map_or(initial, |v| v != 0.0);
    let action = id.to_owned();
    let switch = Switch::new(on)
        .key(key.clone())
        .label(label.to_owned())
        .hide_label()
        .on_toggle(move |s: &mut App| super::change(s, plugin, action.clone(), if on { 0.0 } else { 1.0 }))
        .build(crate::chrome::switch_kit(k.dark));
    row()
        .key(format!("{key}-row"))
        .w_full()
        .min_h(24.0)
        .gap(12.0)
        .center_y()
        .child(
            text(label.to_owned())
                .font(k.ty.ui)
                .color(k.c.text_base)
                .wrap_anywhere()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .a11y_hidden(),
        )
        .child(switch)
}

fn swatch_color(rgb: u32) -> Color {
    let channel = |shift: u32| rune::color::srgb_decode(((rgb >> shift) & 0xff) as f32 / 255.0);
    Color {
        r: channel(16),
        g: channel(8),
        b: channel(0),
        a: 1.0,
    }
}

fn swatches(
    plugin: usize,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    (colors, initial): (&[u32], u32),
) -> El {
    let key = format!("{prefix}-control-{id}");
    let active = stored(values, id)
        .map(|v| v.round() as u32)
        .filter(|c| colors.contains(c))
        .unwrap_or(initial);
    let chosen = colors.iter().position(|c| *c == active);
    let rtl = crate::i18n::direction() == Direction::Rtl;
    let items: Vec<El> = colors
        .iter()
        .enumerate()
        .map(|(j, &color)| {
            let item_key = format!("{key}-{j}");
            let name = format!("#{color:06X}");
            let on = chosen == Some(j);
            let ring = if on {
                k.c.border_focus
            } else {
                Color {
                    a: 0.0,
                    ..k.c.border_focus
                }
            };
            let press_id = id.to_owned();
            let nav_id = id.to_owned();
            let nav_colors = colors.to_vec();
            let nav_key = key.clone();
            el().key(item_key)
                .role("radio")
                .label(name.clone())
                .help(name)
                .checked(on)
                .focusable(true)
                .press_on_return()
                .cursor(rune::Cursor::Pointer)
                .padding(2.0)
                .radius(12.0)
                .border(2.0, ring)
                .hover_fill(k.c.hover)
                .focus_ring(2.0, 1.0, k.c.border_focus)
                .focus_ring_radius(12.0)
                .on_press(move |s: &mut App| {
                    if color != active {
                        super::change(s, plugin, press_id.clone(), color as f64);
                    }
                })
                .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| {
                    let len = nav_colors.len();
                    if len == 0 {
                        return false;
                    }
                    let next = match &ev.key {
                        Key::Left => Some(if rtl { (j + 1) % len } else { (j + len - 1) % len }),
                        Key::Right => Some(if rtl { (j + len - 1) % len } else { (j + 1) % len }),
                        Key::Up => Some((j + len - 1) % len),
                        Key::Down => Some((j + 1) % len),
                        Key::Home => Some(0),
                        Key::End => Some(len - 1),
                        _ => None,
                    };
                    let Some(next) = next else { return false };
                    if nav_colors[next] != active {
                        super::change(s, plugin, nav_id.clone(), nav_colors[next] as f64);
                    }
                    tx.focus(format!("{nav_key}-{next}"), true);
                    true
                })
                .child(
                    el().size(16.0, 16.0)
                        .radius(8.0)
                        .fill(swatch_color(color))
                        .border(1.0, k.c.border_base)
                        .a11y_hidden(),
                )
        })
        .collect();
    col()
        .key(format!("{key}-field"))
        .w_full()
        .gap(6.0)
        .child(
            text(label.to_owned())
                .font(k.ty.ui)
                .color(k.c.text_base)
                .wrap_anywhere()
                .w_full()
                .a11y_hidden(),
        )
        .child(
            row()
                .key(format!("{key}-group"))
                .role("radiogroup")
                .label(label.to_owned())
                .gap(6.0)
                .flex_wrap()
                .w_full()
                .children(items),
        )
}
