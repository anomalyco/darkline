//! The generic controls a plugin's frame asks for: labels, sliders, toggles, colour swatches and
//! buttons, drawn with Rune Kit. They are capped at the signature pad's 448 pt measure so the same
//! column fits Settings and the signature editor.

use super::Target;
use crate::app::App;
use reader_plugins::Control;
use rune::{Color, Direction, El, Key, KeyEvent, TextStyle, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Slider, Switch};
use std::collections::BTreeMap;

/// The widest a control column grows: the signature pad's width.
const MAX_W: f32 = 448.0;

/// The signature editor's controls, or an empty column while the plugin has no frame.
pub fn controls(s: &App, i: usize, k: &Kit) -> El {
    scoped(s, i, k, "sign")
}

/// One plugin's controls in a surface. Settings and the signature editor can both exist in the
/// tree, so their keys carry the surface scope too.
pub(super) fn scoped(s: &App, i: usize, k: &Kit, scope: &str) -> El {
    let Some(entry) = s.plugins.entries.get(i) else {
        return col();
    };
    let Some(frame) = &entry.frame else { return col() };
    let delivery = scope != "sign" && super::delivery::present(s, i);
    if frame.controls.is_empty() && !delivery {
        return col();
    }
    let target = Target::new(entry);
    // Keys use the plugin's manifest id and the surface scope, never the row index: removing or
    // reloading an earlier plugin must not retarget a late callback.
    let prefix = format!("{scope}-plugin-{}", entry.package.manifest.id);
    let mut children = Vec::new();
    let mut buttons: Vec<El> = Vec::new();
    let mut action_group = 0usize;
    let mut label_n = 0usize;
    for control in &frame.controls {
        if let Control::Button { id, label } = control {
            let key = format!("{prefix}-control:{id}");
            let action = id.clone();
            let shown = label.clone();
            let button = Button::new(label.clone())
                .variant(ButtonVariant::Neutral)
                .control_size(ControlSize::Regular)
                .label_with(move |font, ink| text(shown).font(font).color(ink).truncate().shrink().min_w(0.0))
                .on_press(move |s: &mut App| run_for(target, s, &action))
                .build(k)
                .key(key)
                .max_w(MAX_W)
                .shrink()
                .min_w(0.0);
            buttons.push(button);
            continue;
        }
        if !buttons.is_empty() {
            children.push(actions_row(&prefix, &mut action_group, std::mem::take(&mut buttons)));
        }
        let is_label = matches!(control, Control::Label { .. });
        children.push(control_el(target, k, &prefix, &entry.values, label_n, control));
        if is_label {
            label_n += 1;
        }
    }
    if !buttons.is_empty() {
        children.push(actions_row(&prefix, &mut action_group, buttons));
    }
    if delivery {
        children.push(super::delivery::controls(s, i, k));
    }
    col()
        .key(format!("{prefix}-controls"))
        .w_full()
        .max_w(MAX_W)
        .gap(10.0)
        .children(children)
}

fn run_for(target: Target, s: &mut App, action: &str) {
    if let Some(i) = target.index(s) {
        super::run(s, i, action);
    }
}

fn change_for(target: Target, s: &mut App, id: &str, value: f64) {
    if let Some(i) = target.index(s) {
        super::change(s, i, id.to_owned(), value);
    }
}

/// Consecutive buttons share one wrapping row, so a pair of commands sits side by side.
fn actions_row(prefix: &str, group: &mut usize, buttons: Vec<El>) -> El {
    let key = format!("{prefix}-actions:{group}");
    *group += 1;
    row()
        .key(key)
        .w_full()
        .max_w(MAX_W)
        .gap(8.0)
        .flex_wrap()
        .children(buttons)
}

fn control_el(
    target: Target,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    label_n: usize,
    control: &Control,
) -> El {
    match control {
        Control::Label { text: words } => text(words.clone())
            .key(format!("{prefix}-label:{label_n}"))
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
        } => slider(target, k, prefix, values, id, label, [*min, *max, *value]),
        Control::Toggle { id, label, value } => toggle(target, k, prefix, values, id, label, *value),
        Control::Swatches {
            id,
            label,
            colors,
            value,
        } => swatches(target, k, prefix, values, id, label, (colors, *value)),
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
    target: Target,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    [min, max, initial]: [f64; 3],
) -> El {
    let key = format!("{prefix}-control:{id}");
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
        .on_change(move |s: &mut App, v: f32, _done: bool| change_for(target, s, &action, v as f64))
        .build(k);
    col()
        .key(format!("{key}:field"))
        .w_full()
        .gap(4.0)
        .child(head)
        .child(track)
}

fn toggle(
    target: Target,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    initial: bool,
) -> El {
    let key = format!("{prefix}-control:{id}");
    let on = stored(values, id).map_or(initial, |v| v != 0.0);
    let action = id.to_owned();
    let switch = Switch::new(on)
        .key(key.clone())
        .label(label.to_owned())
        .hide_label()
        .on_toggle(move |s: &mut App| change_for(target, s, &action, if on { 0.0 } else { 1.0 }))
        .build(crate::chrome::switch_kit(k.dark));
    row()
        .key(format!("{key}:row"))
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
    target: Target,
    k: &Kit,
    prefix: &str,
    values: &BTreeMap<String, f64>,
    id: &str,
    label: &str,
    (colors, initial): (&[u32], u32),
) -> El {
    let key = format!("{prefix}-control:{id}");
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
            let item_key = format!("{key}:swatch:{j}");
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
                    let Some(index) = target.index(s) else { return };
                    if color != active {
                        super::change(s, index, press_id.clone(), color as f64);
                    }
                })
                .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| {
                    let Some(index) = target.index(s) else { return false };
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
                        super::change(s, index, nav_id.clone(), nav_colors[next] as f64);
                    }
                    // The change can fail and retire this plugin; never focus a key of a stale tree.
                    if target.index(s).is_none() {
                        return true;
                    }
                    tx.focus(format!("{nav_key}:swatch:{next}"), true);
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
        .key(format!("{key}:field"))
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
                .key(format!("{key}:group"))
                .role("radiogroup")
                .label(label.to_owned())
                .gap(6.0)
                .flex_wrap()
                .w_full()
                .children(items),
        )
}
