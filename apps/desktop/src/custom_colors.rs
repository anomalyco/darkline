//! Which markup colours the pickers show (Settings ▸ Appearance): the six less those hidden
//! (`hidden-colors` in settings.toml, their English names), then the person's own (`custom-colors`,
//! a list of "#rrggbb"). An annotation keeps the colour it was given when its entry here changes
//! or goes.

use crate::app::App;
use crate::edit::markup;
use reader_i18n::t;
use rune::{Color, El, Tx, row};
use rune_kit::{Button, ButtonVariant, ColorInputState, ColorPicker, ColorPickerLabel, ControlSize, Hsv, Kit};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{LazyLock, RwLock};

const KEY: &str = "custom-colors";
const HIDDEN_KEY: &str = "hidden-colors";
/// As many again as the six: two rows of swatches at most in the note's bubble.
const MOST: usize = 6;

/// Kept read: the pickers and the shape being drawn ask on every frame.
static OWN: LazyLock<RwLock<Vec<[u8; 3]>>> = LazyLock::new(|| RwLock::new(read()));

/// The six's hidden ones, a bit each; never all of them without a colour of the person's own.
static HIDDEN: LazyLock<AtomicU8> = LazyLock::new(|| AtomicU8::new(read_hidden()));
const ALL: u8 = (1 << markup::COLORS.len()) - 1;

/// The colour open in Settings (none: the picker is closed), with the hue a grey would lose.
#[derive(Default)]
pub struct Editing {
    at: Option<usize>,
    hsv: Hsv,
    inputs: ColorInputState,
}

fn read() -> Vec<[u8; 3]> {
    crate::config::list(KEY).unwrap_or_default().iter().filter_map(|c| Hsv::from_hex(c)).map(Hsv::to_srgb8).take(MOST).collect()
}

fn read_hidden() -> u8 {
    let names = crate::config::list(HIDDEN_KEY).unwrap_or_default();
    let mask = (0..markup::COLORS.len()).filter(|i| names.iter().any(|n| n == markup::COLOR_NAMES[*i])).fold(0, |m, i| m | 1 << i);
    if mask == ALL && len() == 0 { 0 } else { mask }
}

/// Whether default colour `i` is hidden.
pub fn hidden(i: usize) -> bool {
    HIDDEN.load(Ordering::Relaxed) & (1 << i) != 0
}

fn hide(mask: u8) {
    HIDDEN.store(mask, Ordering::Relaxed);
    let names = (0..markup::COLORS.len()).filter(|i| hidden(*i)).map(|i| markup::COLOR_NAMES[i]);
    crate::config::set(HIDDEN_KEY, (mask != 0).then(|| crate::config::array(names)));
}

fn toggle(s: &mut App, i: usize) {
    let mask = HIDDEN.load(Ordering::Relaxed) ^ (1 << i);
    // The last colour stays: a picker needs one.
    if mask != ALL || len() > 0 {
        hide(mask);
        markup::colors_changed(s);
    }
}

/// The file's colours again (settings.toml changed, or was imported).
pub fn reread(s: &mut App) {
    s.settings.color.at = None;
    *OWN.write().unwrap_or_else(|e| e.into_inner()) = read();
    HIDDEN.store(read_hidden(), Ordering::Relaxed);
    markup::colors_changed(s);
}

pub fn len() -> usize {
    OWN.read().unwrap_or_else(|e| e.into_inner()).len()
}

/// Colour `i`, sRGB.
pub fn get(i: usize) -> Option<[u8; 3]> {
    OWN.read().unwrap_or_else(|e| e.into_inner()).get(i).copied()
}

pub fn name([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

fn change(f: impl FnOnce(&mut Vec<[u8; 3]>)) {
    f(&mut OWN.write().unwrap_or_else(|e| e.into_inner()));
}

fn save() {
    let names: Vec<String> = OWN.read().unwrap_or_else(|e| e.into_inner()).iter().map(|c| name(*c)).collect();
    crate::config::set(KEY, (!names.is_empty()).then(|| crate::config::array(names.iter().map(String::as_str))));
}

fn edit(s: &mut App, at: usize) {
    done(s);
    let Some(c) = get(at) else { return };
    let hsv = Hsv::from_srgb8(c);
    s.settings.color = Editing { at: Some(at), hsv, inputs: ColorInputState::new(hsv) };
}

/// Closes the picker, keeping a code typed without Return.
pub fn done(s: &mut App) {
    if s.settings.color.at.take().is_some() {
        save();
    }
}

fn add(s: &mut App) {
    done(s);
    // Orange: a hue the six don't have.
    change(|own| own.push([0xF9, 0x73, 0x16]));
    save();
    edit(s, len() - 1);
}

fn remove(s: &mut App, at: usize) {
    s.settings.color.at = None;
    change(|own| {
        own.remove(at);
    });
    save();
    if len() == 0 && HIDDEN.load(Ordering::Relaxed) == ALL {
        hide(0);
    }
    markup::color_removed(s, markup::COLORS.len() + at);
}

/// The six, each shown or hidden by a press: a hidden one is faint and struck through.
fn defaults(k: &Kit) -> El {
    let swatches = (0..markup::COLORS.len()).map(|i| {
        let off = hidden(i);
        let c = markup::color(i, true);
        let slash = rune::shape::Shape::new().line([4.0, 14.0], [14.0, 4.0], 1.5, rune::LineCap::Round, k.c.text_base);
        let swatch = markup::swatch(if off { c.alpha(0.25) } else { c }, 18.0, k).children(off.then(|| rune::canvas(slash).absolute(0.0, 0.0).size(18.0, 18.0)));
        rune::el()
            .key(format!("default-colour-{i}"))
            .role("checkbox")
            .checked(!off)
            .label(markup::color_name(i))
            .help(markup::color_name(i))
            .focusable(true)
            .press_on_return()
            .cursor(rune::Cursor::Pointer)
            .padding(4.0)
            .radius(13.0)
            .child(swatch)
            .on_press(move |s: &mut App| toggle(s, i))
    });
    crate::settings::setting(k, "default-colours", t::default_colours(), Some(t::default_colours_about()), Some(row().children(swatches)))
}

/// The defaults' row, the person's own, and under it the picker for the colour being changed.
pub fn settings(s: &App, k: &Kit) -> Vec<El> {
    let e = &s.settings.color;
    let swatches = (0..len()).filter_map(|i| Some((i, get(i)?))).map(|(i, c)| {
        let on = e.at == Some(i);
        rune::el()
            .key(format!("custom-colour-{i}"))
            .role("button")
            .label(name(c))
            .help(name(c))
            .focusable(true)
            .press_on_return()
            .cursor(rune::Cursor::Pointer)
            .padding(2.0)
            .radius(12.0)
            .border(2.0, if on { k.c.text_base } else { Color::TRANSPARENT })
            .child(markup::swatch(Hsv::from_srgb8(c).to_color(), 18.0, k))
            .on_press(move |s: &mut App| if on { done(s) } else { edit(s, i) })
    });
    let button = |label: &str| Button::new(label.to_string()).variant(ButtonVariant::Neutral).control_size(ControlSize::Regular);
    let more = (len() < MOST).then(|| button(t::custom_colours_add()).on_press(add).build(k).key("custom-colour-add"));
    let control = row().gap(4.0).center_y().children(swatches).children(more);
    let mut rows = vec![defaults(k), crate::settings::setting(k, "custom-colours", t::custom_colours(), Some(t::custom_colours_about()), Some(control))];
    if let Some(at) = e.at {
        let picker = ColorPicker::new(e.hsv)
            .size(240.0, 120.0)
            .labels(|l| match l {
                ColorPickerLabel::Square => Some(t::custom_colours_square().into()),
                ColorPickerLabel::SquareValue { saturation, brightness } => Some(format!("{saturation}%, {brightness}%")),
                ColorPickerLabel::Hue => Some(t::custom_colours_hue().into()),
                _ => None,
            })
            .hex_field(e.inputs.hex(), |s: &mut App| s.settings.color.inputs.hex_mut())
            .on_change(move |s: &mut App, hsv, _: &mut Tx| {
                s.settings.color.hsv = hsv;
                change(|own| own[at] = hsv.to_srgb8());
            })
            // The file is written once a drag ends, not on each of its frames.
            .on_commit(|_: &mut App, _, _: &mut Tx| save())
            .build(k);
        let buttons = row()
            .gap(8.0)
            .child(button(t::custom_colours_remove()).on_press(move |s: &mut App| remove(s, at)).build(k).key("custom-colour-remove"))
            .child(button(t::done()).on_press(done).build(k).key("custom-colour-done"));
        rows.push(row().key("custom-colour-edit").w_full().py(12.0).justify_between().child(picker).child(buttons));
    }
    rows
}
