use super::*;
use crate::{export::Format, organize::Action};
use reader_core::{PageAppearance, ReflowAlign, ReflowFont, ReflowOptions};
use Sheet::*;

// The shared set has chevrons down, left and right; this is its down chevron turned back up.
static CHEVRON_UP: Icon = Icon {
    name: "chevron-up",
    view: 16.0,
    body: r#"<path d="M4.5 9.5L8 6.5L11.5 9.5" stroke-linecap="round" stroke-linejoin="round" stroke="currentColor"/>"#,
};

static BOOKMARK: Icon = Icon {
    name: "page-bookmark",
    view: 16.,
    body: r#"<path d="M4 2h8v12L8 11l-4 3V2Z" stroke="currentColor" stroke-linejoin="round" fill="none"/>"#,
};
static STAMP: Icon = Icon {
    name: "stamp",
    view: 16.0,
    body: r#"<path d="M6.5 8.5V6.8C6.5 6 5.5 5.5 5.5 4C5.5 2.9 6.6 2 8 2C9.4 2 10.5 2.9 10.5 4C10.5 5.5 9.5 6 9.5 6.8V8.5M2.5 11.5V10C2.5 9.2 3.2 8.5 4 8.5H12C12.8 8.5 13.5 9.2 13.5 10V11.5H2.5ZM3.5 13.5H12.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"#,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum HexField {
    Paper,
    Ink,
}

fn page_appearance_name(choice: PageAppearance) -> &'static str {
    match choice {
        PageAppearance::FollowApp => t::page_appearance_follow_app(),
        PageAppearance::Original => t::page_appearance_original(),
        PageAppearance::Sepia => t::page_appearance_sepia(),
        PageAppearance::Sage => t::page_appearance_sage(),
        PageAppearance::Dark => t::page_appearance_dark(),
        PageAppearance::Custom => t::page_appearance_custom(),
    }
}

fn preset_name(preset: PagePreset) -> &'static str {
    match preset {
        PagePreset::Original => t::page_appearance_original(),
        PagePreset::Sepia => t::page_appearance_sepia(),
        PagePreset::Sage => t::page_appearance_sage(),
        PagePreset::Dark => t::page_appearance_dark(),
        PagePreset::Custom => t::page_appearance_custom(),
    }
}

fn swatch_name(i: usize) -> &'static str {
    match i {
        0 => t::page_colours_cream(),
        1 => t::page_colours_soft_green(),
        2 => t::page_colours_pale_blue(),
        3 => t::page_colours_warm_dark(),
        4 => t::page_colours_dark_slate(),
        _ => t::page_colours_black(),
    }
}

fn page_colour_changed(s: &mut MobileView, field: HexField) {
    let text = match field {
        HexField::Paper => s.paper_hex.text.clone(),
        HexField::Ink => s.ink_hex.text.clone(),
    };
    if !is_hex_draft_valid(&text) {
        match field {
            HexField::Paper => s.paper_error = true,
            HexField::Ink => s.ink_error = true,
        }
        return;
    }
    match field {
        HexField::Paper => s.paper_error = false,
        HexField::Ink => s.ink_error = false,
    }
    if let Some(rgb) = parse_hex_rgb_exact(&text) {
        let (paper, ink) = match field {
            HexField::Paper => (rgb, s.custom_ink()),
            HexField::Ink => (s.custom_paper(), rgb),
        };
        s.set_custom_page_colours(paper, ink, false);
    }
}

fn commit_page_colour(s: &mut MobileView, field: HexField) {
    let text = match field {
        HexField::Paper => s.paper_hex.text.clone(),
        HexField::Ink => s.ink_hex.text.clone(),
    };
    match parse_hex_rgb(&text) {
        Some(rgb) => {
            let (paper, ink) = match field {
                HexField::Paper => (rgb, s.custom_ink()),
                HexField::Ink => (s.custom_paper(), rgb),
            };
            s.set_custom_page_colours(paper, ink, true);
        }
        None => match field {
            HexField::Paper => s.paper_error = true,
            HexField::Ink => s.ink_error = true,
        },
    }
}

impl<H: Host> Ui<'_, H> {
    fn page_choice_colours(&self, choice: PageAppearance) -> ([u8; 3], [u8; 3]) {
        let s = self.s;
        match choice {
            PageAppearance::FollowApp | PageAppearance::Original => ([255, 255, 255], [0, 0, 0]),
            PageAppearance::Sepia => (PageTheme::SEPIA_PAPER, PageTheme::SEPIA_INK),
            PageAppearance::Sage => (PageTheme::SAGE_PAPER, PageTheme::SAGE_INK),
            PageAppearance::Dark => (PageTheme::DARK_PAPER, PageTheme::DARK_INK),
            PageAppearance::Custom => (s.custom_paper(), s.custom_ink()),
        }
    }

    fn solid_page_preview(&self, paper: [u8; 3], ink: [u8; 3]) -> El {
        let k = self.k;
        el()
            .w_full()
            .h(48.)
            .radius(8.)
            .border(1., k.c.border_base)
            .clip_rounded(8.)
            .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
            .center()
            .child(
                text(t::page_theme_sample())
                    .font(TextStyle::new(16., 560.))
                    .color(Color::srgb_u8(ink[0], ink[1], ink[2]))
                    .a11y_hidden(),
            )
    }

    fn follow_app_preview(&self) -> El {
        let k = self.k;
        let sample = t::page_theme_sample();
        let mut chars = sample.chars();
        let first = chars.next();
        let second = chars.next();
        let (left, right) = match (first, second) {
            (Some(a), Some(b)) if chars.next().is_none() => (a.to_string(), b.to_string()),
            _ => (sample.to_string(), sample.to_string()),
        };
        let half = |paper: [u8; 3], ink: [u8; 3], glyph: String| {
            el()
                .grow(1.)
                .h_full()
                .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
                .center()
                .child(
                    text(glyph)
                        .font(TextStyle::new(16., 560.))
                        .color(Color::srgb_u8(ink[0], ink[1], ink[2]))
                        .a11y_hidden(),
                )
        };
        row()
            .w_full()
            .h(48.)
            .radius(8.)
            .border(1., k.c.border_base)
            .clip_rounded(8.)
            .child(half([255, 255, 255], [0, 0, 0], left))
            .child(half(PageTheme::DARK_PAPER, PageTheme::DARK_INK, right))
    }

    fn page_appearance_tile(
        &self,
        choice: PageAppearance,
        on: bool,
        action: impl Fn(&mut MobileView) + 'static,
    ) -> El {
        let k = self.k;
        let name = page_appearance_name(choice);
        let preview = match choice {
            PageAppearance::FollowApp => self.follow_app_preview(),
            _ => {
                let (paper, ink) = self.page_choice_colours(choice);
                self.solid_page_preview(paper, ink)
            }
        };
        el()
            .key(format!("page-appearance-{}", choice.id()))
            .role("radio")
            .checked(on)
            .label(name)
            .focusable(true)
            .press_on_return()
            .focus_selected(on)
            .cursor(rune::Cursor::Pointer)
            .grow(1.)
            .min_w(0.)
            .min_h(96.)
            .child(
                col()
                    .w_full()
                    .gap(4.)
                    .child(
                        el()
                            .w_full()
                            .padding(4.)
                            .radius(12.)
                            .border(2., if on { k.c.text_base } else { Color::TRANSPARENT })
                            .child(preview),
                    )
                    .child(
                        text(name)
                            .font(if on { k.ty.small_medium } else { k.ty.small })
                            .color(k.c.text_base)
                            .wrap()
                            .align(rune::Align::Center)
                            .w_full()
                            .min_w(0.),
                    ),
            )
            .on_press(move |host: &mut H| action(host.mobile()))
    }

    fn settings_page_appearance_grid(&self) -> El {
        let s = self.s;
        let width = sheet_width(s.window[0], s.window[1], s.view_insets());
        let cols = if width < 320. { 2 } else { 3 };
        let mut grid = col()
            .key("page-appearance-grid")
            .role("radiogroup")
            .label(t::page_appearance())
            .gap(8.)
            .focus_group()
            .w_full();
        for chunk in PageAppearance::ALL.chunks(cols) {
            let mut line = row().w_full().gap(8.).items_stretch();
            for &choice in chunk {
                let on = s.page_appearance() == choice;
                line = line.child(self.page_appearance_tile(choice, on, move |s| {
                    s.set_page_appearance(choice);
                }));
            }
            grid = grid.child(line);
        }
        grid
    }

    fn page_colour_field(&self, field: HexField) -> El {
        let s = self.s;
        let k = self.k;
        let (label, input_key, swatch_key, error_key) = match field {
            HexField::Paper => (t::page_colours_paper(), "page-paper-input", "page-paper-swatch", "page-paper-error"),
            HexField::Ink => (t::page_colours_text(), "page-ink-input", "page-ink-swatch", "page-ink-error"),
        };
        let rgb = match field {
            HexField::Paper => s.custom_paper(),
            HexField::Ink => s.custom_ink(),
        };
        let error = match field {
            HexField::Paper => s.paper_error,
            HexField::Ink => s.ink_error,
        };
        let swatch = el()
            .key(swatch_key)
            .size(20., 20.)
            .radius(10.)
            .fill(Color::srgb_u8(rgb[0], rgb[1], rgb[2]))
            .border(1., if k.dark { k.c.border_strong } else { k.c.border_base });
        let edit = match field {
            HexField::Paper => &s.paper_hex,
            HexField::Ink => &s.ink_hex,
        };
        let input = rune::text_input(edit, TextStyle { size: 15., ..k.ty.mono })
            .key(input_key)
            .label(label)
            .single_line()
            .w_full()
            .min_w(0.)
            .h(48.)
            .py(13.)
            .px(12.)
            .radius(16.)
            .fill(k.c.layer_02)
            .border(1., if error { k.c.danger.fg } else { k.c.border_base })
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            .dir(rune::Direction::Ltr)
            .autocorrect(false)
            .spellcheck(false)
            .on_edit(move |h: &mut H| match field {
                HexField::Paper => &mut h.mobile().paper_hex,
                HexField::Ink => &mut h.mobile().ink_hex,
            })
            .on_input_change(move |h: &mut H, tx: &mut Tx| {
                page_colour_changed(h.mobile(), field);
                tx.instant();
            })
            .on_submit(move |h: &mut H, tx: &mut Tx| {
                commit_page_colour(h.mobile(), field);
                tx.instant();
            })
            .on_focus_change(move |h: &mut H, focused: bool, tx: &mut Tx| {
                if !focused {
                    commit_page_colour(h.mobile(), field);
                    tx.instant();
                }
            });
        let mut column = col()
            .key(format!("page-colour-{}-field", if field == HexField::Paper { "paper" } else { "ink" }))
            .grow(1.)
            .min_w(0.)
            .gap(6.)
            .child(
                row()
                    .w_full()
                    .gap(6.)
                    .center_y()
                    .child(text(label).font(k.ty.small_medium).color(k.c.text_muted).grow(1.).min_w(0.))
                    .child(swatch),
            )
            .child(input);
        if error {
            column = column.child(
                row()
                    .key(error_key)
                    .w_full()
                    .gap(6.)
                    .items_start()
                    .child(icon(&ic::CIRCLE_EXCLAMATION, 14.).color(k.c.danger.fg))
                    .child(
                        text(t::page_colours_invalid())
                            .font(k.ty.small)
                            .color(k.c.danger.fg)
                            .wrap()
                            .grow(1.)
                            .min_w(0.),
                    ),
            );
        }
        column
    }

    fn custom_page_colours(&self) -> El {
        let s = self.s;
        let k = self.k;
        let current = (s.custom_paper(), s.custom_ink());
        let mut swatches = row()
            .key("page-colour-swatches")
            .role("radiogroup")
            .label(t::page_colours())
            .w_full()
            .gap(8.)
            .flex_wrap()
            .focus_group();
        for (i, &(paper, ink)) in PageTheme::CUSTOM_SWATCHES.iter().enumerate() {
            let on = current == (paper, ink);
            let name = swatch_name(i);
            let button = self
                .button(name, move |s| s.set_custom_page_colours(paper, ink, true))
                .key(format!("page-colour-swatch-{i}"))
                .size(48., 48.)
                .padding(4.)
                .radius(24.)
                .border(2., if on { k.c.text_base } else { Color::TRANSPARENT })
                .role("radio")
                .checked(on)
                .label(name)
                .child(
                    el()
                        .size(32., 32.)
                        .radius(16.)
                        .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
                        .border(1., if k.dark { k.c.border_strong } else { k.c.border_base })
                        .center()
                        .child(
                            el()
                                .size(12., 12.)
                                .radius(6.)
                                .fill(Color::srgb_u8(ink[0], ink[1], ink[2])),
                        ),
                );
            swatches = swatches.child(button);
        }
        let fields = row()
            .key("page-colour-fields")
            .w_full()
            .gap(12.)
            .items_start()
            .child(self.page_colour_field(HexField::Paper))
            .child(self.page_colour_field(HexField::Ink));
        let mut editor = col()
            .key("set-page-colours")
            .w_full()
            .gap(12.)
            .pt(4.)
            .child(text(t::page_colours()).font(k.ty.ui_medium).color(k.c.text_base).w_full().px(8.))
            .child(swatches)
            .child(fields);
        if let Some(warning) = self.contrast_warning() {
            editor = editor.child(warning);
        }
        editor
    }

    fn contrast_warning(&self) -> Option<El> {
        let s = self.s;
        let k = self.k;
        if s.paper_error || s.ink_error {
            return None;
        }
        let (paper, ink) = (s.custom_paper(), s.custom_ink());
        let ratio = contrast_ratio(paper, ink);
        if ratio >= PageTheme::MIN_CONTRAST {
            return None;
        }
        let improve = self
            .word(t::page_colours_improve(), |s| {
                let paper = s.custom_paper();
                let ink = improve_ink_contrast(paper, s.custom_ink());
                s.set_custom_page_colours(paper, ink, true);
            })
            .key("page-colours-improve")
            .radius(12.)
            .border(1., k.c.border_base);
        Some(
            col()
                .key("page-colours-low-contrast")
                .w_full()
                .gap(4.)
                .px(8.)
                .child(
                    row()
                        .w_full()
                        .gap(6.)
                        .items_start()
                        .child(icon(&ic::CIRCLE_EXCLAMATION, 14.).color(k.c.text_muted))
                        .child(
                            text(t::page_colours_low_contrast(format_contrast_floor(ratio)))
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .wrap()
                                .grow(1.)
                                .min_w(0.),
                        ),
                )
                .child(row().w_full().justify_end().child(improve)),
        )
    }

    pub(super) fn item(&self, label: &str, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action).w_full().child(
            row()
                .w_full()
                .center_y()
                .px(8.)
                .child(text(label.to_owned()).font(self.k.ty.ui).color(self.k.c.text_base).truncate().min_w(0.).grow(1.))
                .child(icon(&ic::CHEVRON_RIGHT, 16.).color(self.k.c.icon_muted)),
        )
    }
    fn menu_row(&self, label: &str, glyph: &'static Icon, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.menu_ink_row(label, glyph, self.k.c.text_base, self.k.c.icon_base, action)
    }
    fn danger_row(&self, label: &str, glyph: &'static Icon, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.menu_ink_row(label, glyph, self.k.c.danger.fg, self.k.c.danger.fg, action)
    }
    fn menu_ink_row(&self, label: &str, glyph: &'static Icon, text_ink: Color, icon_ink: Color, action: impl Fn(&mut MobileView) + 'static) -> El {
        self.button(label, action).w_full().child(
            row()
                .w_full()
                .h(48.)
                .center_y()
                .px(8.)
                .gap(12.)
                .child(icon(glyph, 22.).color(icon_ink))
                .child(text(label.to_owned()).font(self.k.ty.ui).color(text_ink).truncate().min_w(0.).grow(1.)),
        )
    }
    fn switch(&self, label: &str, on: bool, action: fn(&mut MobileView, bool)) -> El {
        self.switch_with(label, on, action)
    }
    fn switch_with(&self, label: &str, on: bool, action: impl Fn(&mut MobileView, bool) + 'static) -> El {
        let mut k = self.k.clone();
        k.c.knob_on = k.c.submit_fg;
        k.c.text_faint = k.c.text_base;
        k.ty.small = k.ty.ui;
        rune_kit::Switch::new(on)
            .label(label)
            .flat()
            .control_size(rune_kit::ControlSize::Regular)
            .track_on_color(k.c.bg_icon_button_contrast)
            .on_toggle(move |host: &mut H| action(host.mobile(), !on))
            .build(&k)
            .w_full()
            .h(48.)
            .px(8.)
            .justify_between()
    }
    fn option_choice(&self, label: &str, selected: bool, action: impl Fn(&mut MobileView) + 'static) -> El {
        let k = self.k;
        let mut button = self.button(label, action).grow(1.).h(48.).px(6.).role("radio").checked(selected);
        if selected {
            button = button.radius(24.).fill(k.c.bg_icon_button_contrast);
        }
        button.child(
            text(label.to_owned())
                .font(k.ty.ui_medium)
                .color(if selected { k.c.submit_fg } else { k.c.text_base })
                .truncate(),
        )
    }
    fn menu_rule(&self) -> El {
        el().w_full().py(8.).child(el().h(1.).w_full().fill(self.k.c.border_base))
    }
    fn find_field(&self, label: &str) -> El {
        rune::text_input(&self.s.input, self.k.ty.ui)
            .key("mobile-input")
            .label(label.to_string())
            .single_line()
            .placeholder(label.to_string(), self.k.c.text_faint)
            .h(48.)
            .py(13.)
            .px(4.)
            .grow(1.)
            .min_w(0.)
            .fill(Color::TRANSPARENT)
            .radius(24.)
            .color(self.k.c.text_base)
            .caret(self.k.c.text_base, self.k.selection())
            .on_edit(|h: &mut H| &mut h.mobile().input)
            .on_input_change(|h: &mut H, _tx: &mut Tx| {
                let s = h.mobile();
                if s.sheet == Some(Find) {
                    s.find_input();
                }
            })
    }
    fn group_name_field(&self) -> El {
        let s = self.s;
        let k = self.k;
        rune::text_input(&s.group_input, k.ty.ui)
            .key("tab-group-name-input")
            .label(t::tab_group_name().to_string())
            .placeholder(t::tab_group_name().to_string(), k.c.text_faint)
            .single_line()
            .h(48.)
            .py(13.)
            .px(14.)
            .grow(1.)
            .min_w(0.)
            .fill(k.c.layer_02)
            .radius(16.)
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            .on_edit(|h: &mut H| &mut h.mobile().group_input)
            .on_submit(|h: &mut H, _: &mut Tx| h.mobile().commit_group_rename())
    }
    fn book_text_options(&self, opts: &ReflowOptions) -> Vec<El> {
        let s = self.s;
        let k = self.k;
        let mut items = Vec::new();
        let label = |words: &str| {
            text(words.to_owned())
                .font(k.ty.small_medium)
                .color(k.c.text_base)
                .w_full()
                .px(8.)
                .pt(4.)
        };
        let size = opts.font_size_pt;
        items.push(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .role("group")
                .label(t::mobile_text_size())
                .child(
                    self.glyph(t::reading_smaller(), &ic::MINUS, |s| {
                        if let Some(opts) = s.book_options() {
                            s.set_book_font_size(opts.font_size_pt - 1.0);
                        }
                    })
                    .key("mobile-book-smaller"),
                )
                .child(
                    text(t::reading_points(format!("{size:.0}")))
                        .font(k.ty.ui_medium.features("'tnum' 1"))
                        .color(k.c.text_base)
                        .align(rune::Align::Center)
                        .grow(1.),
                )
                .child(
                    self.glyph(t::reading_bigger(), &ic::PLUS, |s| {
                        if let Some(opts) = s.book_options() {
                            s.set_book_font_size(opts.font_size_pt + 1.0);
                        }
                    })
                    .key("mobile-book-bigger"),
                ),
        );
        items.push(label(t::reading_face()));
        items.push(
            row()
                .w_full()
                .role("radiogroup")
                .label(t::reading_face())
                .gap(8.)
                .child(
                    self.option_choice(t::book_original(), opts.font == ReflowFont::Publisher, |s| {
                        s.set_book_font(ReflowFont::Publisher)
                    })
                    .key("mobile-book-font-original"),
                )
                .child(
                    self.option_choice(t::reading_serif(), opts.font == ReflowFont::Serif, |s| {
                        s.set_book_font(ReflowFont::Serif)
                    })
                    .key("mobile-book-font-serif"),
                )
                .child(
                    self.option_choice(t::reading_sans(), opts.font == ReflowFont::Sans, |s| {
                        s.set_book_font(ReflowFont::Sans)
                    })
                    .key("mobile-book-font-sans"),
                )
                .child(
                    self.option_choice(t::hf_font_mono(), opts.font == ReflowFont::Mono, |s| {
                        s.set_book_font(ReflowFont::Mono)
                    })
                    .key("mobile-book-font-mono"),
                ),
        );
        let spacing = |value: f32| (opts.line_height - value).abs() < 0.01;
        items.push(label(t::book_line_spacing()));
        items.push(
            row()
                .w_full()
                .role("radiogroup")
                .label(t::book_line_spacing())
                .gap(8.)
                .child(
                    self.option_choice(t::book_spacing_compact(), spacing(1.25), |s| s.set_book_line_height(1.25))
                        .key("mobile-book-spacing-compact"),
                )
                .child(
                    self.option_choice(t::book_spacing_normal(), spacing(1.45), |s| s.set_book_line_height(1.45))
                        .key("mobile-book-spacing-normal"),
                )
                .child(
                    self.option_choice(t::book_spacing_relaxed(), spacing(1.7), |s| s.set_book_line_height(1.7))
                        .key("mobile-book-spacing-relaxed"),
                ),
        );
        let margins = |horizontal: f32, vertical: f32| {
            (opts.margin_horizontal_pt - horizontal).abs() < 0.01
                && (opts.margin_vertical_pt - vertical).abs() < 0.01
        };
        items.push(label(t::size_mode_margins()));
        items.push(
            row()
                .w_full()
                .role("radiogroup")
                .label(t::size_mode_margins())
                .gap(8.)
                .child(
                    self.option_choice(t::book_margins_narrow(), margins(24.0, 24.0), |s| s.set_book_margins(24.0, 24.0))
                        .key("mobile-book-margins-narrow"),
                )
                .child(
                    self.option_choice(t::book_margins_normal(), margins(48.0, 42.0), |s| s.set_book_margins(48.0, 42.0))
                        .key("mobile-book-margins-normal"),
                )
                .child(
                    self.option_choice(t::book_margins_wide(), margins(72.0, 54.0), |s| s.set_book_margins(72.0, 54.0))
                        .key("mobile-book-margins-wide"),
                ),
        );
        let start = if s.rtl() { t::book_align_right() } else { t::book_align_left() };
        items.push(label(t::book_alignment()));
        items.push(
            row()
                .w_full()
                .role("radiogroup")
                .label(t::book_alignment())
                .gap(8.)
                .child(
                    self.option_choice(t::book_original(), opts.align == ReflowAlign::Publisher, |s| {
                        s.set_book_align(ReflowAlign::Publisher)
                    })
                    .key("mobile-book-align-original"),
                )
                .child(
                    self.option_choice(start, opts.align == ReflowAlign::Start, |s| s.set_book_align(ReflowAlign::Start))
                        .key("mobile-book-align-start"),
                )
                .child(
                    self.option_choice(t::book_align_justified(), opts.align == ReflowAlign::Justify, |s| {
                        s.set_book_align(ReflowAlign::Justify)
                    })
                    .key("mobile-book-align-justified"),
                ),
        );
        items.push(
            self.switch_with(t::book_hyphenate(), opts.hyphenate, |s, on| s.set_book_hyphenate(on))
                .key("mobile-book-hyphenate"),
        );
        items.push(
            self.switch_with(t::book_keep_styles(), opts.publisher_styles, |s, on| s.set_book_publisher_styles(on))
                .key("mobile-book-keep-styles"),
        );
        if !book_options_are_default(opts) {
            items.push(
                self.button(t::reset_to_default(), |s| s.reset_book_options())
                    .key("mobile-book-reset")
                    .w_full()
                    .h(48.)
                    .center()
                    .child(text(t::reset_to_default()).font(k.ty.ui_medium).color(k.c.text_base)),
            );
        }
        items
    }
    pub(super) fn field(&self, label: &str) -> El {
        let s = self.s;
        let k = self.k;
        rune::text_input(&s.input, k.ty.ui)
            .key("mobile-input")
            .label(label.to_string())
            .placeholder(label.to_string(), k.c.text_faint)
            .single_line().h(48.).py(13.).px(14.)
            .grow(1.).min_w(0.)
            .fill(k.c.layer_02).radius(16.)
            .color(k.c.text_base).caret(k.c.text_base, k.selection())
            .on_edit(|h: &mut H| &mut h.mobile().input)
    }
    pub(super) fn sheet(&self, root: El, sheet: Sheet) -> El {
        let s = self.s;
        let k = self.k;
        let [w, h] = s.viewport;
        let [top, right, bottom, left] = s.view_insets();
        let centered = sheet_centered(w, h);
        let width = sheet_width(w, h, s.view_insets());
        let x = left + (w - left - right - width) / 2.;
        let available = h - top - bottom;
        if sheet == Input && let Some(at) = s.field_at {
            return self.inline_form(root, s.field_rect(at));
        }
        // A landscape IME can leave a single line of usable screen. Keep the same
        // focused field, with its actions beside it rather than under the keyboard.
        if available < 186. && (sheet == Input || (sheet == Sign && s.sign.mode == 1 && s.sign.creating)) {
            let label = if sheet == Sign {
                t::mobile_sign_new()
            } else {
                s.field.as_deref().unwrap_or_else(|| s.tool.map_or(t::menu_edit(), tool_name))
            };
            let input = if sheet == Sign {
                self.sign_text_field().w(48.).grow(1.)
            } else {
                self.field(label).min_h(0.).h(48.)
            };
            let done = if sheet == Sign {
                el().h(48.)
                    .min_w(64.)
                    .center()
                    .role("button")
                    .label(t::done())
                    .child(text(t::done()).font(k.ty.ui_medium).color(k.c.text_base))
                    .on_press(|_: &mut H, tx: &mut Tx| tx.blur())
            } else {
                self.primary(t::done(), MobileView::finish_form_input)
            };
            return root.child(
                row()
                    .key("mobile-sheet")
                    .absolute(0., top)
                    .size(w, available.clamp(1., 56.))
                    .center_y()
                    .fill(k.c.bg_base)
                    .gap(4.)
                    .pl(left + 4.)
                    .pr(right + 4.)
                    .role("dialog")
                    .label(label.to_string())
                    .child(self.glyph(t::close(), &ic::CLOSE, MobileView::back))
                    .child(input)
                    .child(done),
            );
        }
        if sheet == Sign {
            if !s.is_editable() {
                return root;
            }
            return self.sign_sheet(root);
        }
        if sheet == Find {
            let find_w = (width - 16.).clamp(1., 560.);
            let find_x = left + (w - left - right - find_w) / 2.;
            let compact = available < 140.;
            let field_y = if available < 240. { top } else { top + if h < 440. { 48. } else { 56. } };
            let field = row()
                .absolute(find_x, field_y + if compact { 0. } else { 4. })
                .size(find_w, if compact { available.clamp(1., 56.) } else { 56. })
                .padding(4.)
                .radius(28.)
                .fill(k.c.bg_base)
                .border(1., k.c.border_base)
                .center_y()
                .child(el().size(44., 48.).center().a11y_hidden().child(icon(&ic::MAGNIFYING_GLASS, 20.).color(k.c.icon_muted)))
                .child(self.find_field(t::find()));
            let close = self.glyph(t::close(), &ic::CLOSE, MobileView::back);
            let steps = row()
                .center_y()
                .child(
                    text(if s.input.text.trim().is_empty() { String::new() } else { s.search.count() })
                        .font(k.ty.ui.features("'tnum' 1"))
                        .color(k.c.text_base)
                        .px(12.)
                        .role("status"),
                )
                .child(self.glyph(t::previous_match(), &CHEVRON_UP, |s| s.step_hit(false)))
                .child(self.glyph(t::next_match(), &ic::CHEVRON_DOWN, |s| s.step_hit(true)));
            if compact {
                return root.child(field.child(steps).child(close));
            }
            let steps = steps.h(56.).padding(4.).radius(28.).fill(k.c.bg_base).border(1., k.c.border_base);
            return root.child(field.child(close)).child(row().absolute(find_x, h - bottom - 64.).size(find_w, 56.).justify_center().child(steps));
        }
        let close_title = t::save_changes(&s.name);
        let redaction = t::redact_confirm(1);
        let group_title = s.menu_group.and_then(|g| s.group_at(g)).map(MobileView::group_label).unwrap_or_default();
        let title = match sheet {
            Pages => t::pages(),
            Colour => t::mobile_colour(),
            Sign => t::mobile_signatures(),
            Outline => t::mobile_contents(),
            Bookmarks => t::menu_bookmarks(),
            Read => if s.is_reflowable() { t::mobile_text_options() } else { t::reading_mode() },
            Tools => t::web_markup_and_edit(),
            More => t::more_document(),
            Save => t::web_save_copy(),
            Settings => t::settings(),
            Arrange => t::web_arrange_pages(),
            Layers => t::layers(),
            Export => t::export(),
            Ocr => t::ocr_web_find(),
            Note => t::mobile_note(),
            ConfirmRedaction => redaction.as_str(),
            Input => s.field.as_deref().unwrap_or_else(|| s.tool.map_or(t::menu_edit(), tool_name)),
            Close => close_title.as_str(),
            Privacy => t::web_privacy(),
            TabMenu | TabGroups => t::tabs(),
            GroupMenu => group_title.as_str(),
            GroupColor => t::change_group_color(),
            GroupName => t::rename_tab_group(),
            PageAppearance => t::page_appearance(),
            Find => unreachable!(),
        };
        let two_columns = width >= 560. && available < 460. && matches!(sheet, More | Tools | Arrange);
        let mut items = Vec::new();
        let rules = std::cell::Cell::new(0usize);
        let rule = |items: &mut Vec<El>| {
            if !two_columns {
                items.push(self.menu_rule());
                rules.set(rules.get() + 1);
            }
        };
        let info = |label: &str| text(label.to_owned()).font(k.ty.ui).color(k.c.text_muted).wrap().w_full().px(8.).py(12.);
        let link = |label: &str, sheet| self.item(label, move |s| s.show(Some(sheet)));
        match sheet {
            Pages => items.push(self.grid(width - 32.)),
            Outline => {
                items.push(link(t::menu_bookmarks(), Bookmarks));
                let outline = s.outline();
                if outline.is_empty() {
                    items.push(info(t::web_no_outline()));
                }
                for (title, page) in outline {
                    items.push(self.item(&title, move |s| {
                        s.goto(page);
                        s.show(None);
                    }));
                }
            }
            Bookmarks => {
                let page = s.page();
                let editable = s.is_editable();
                let outline = s.outline();
                let present = editable && outline.iter().any(|(name, index)| *index == page && *name == t::mobile_page(page + 1));
                let toggle = move |s: &mut MobileView| {
                    if let Err(e) = s.bookmark(page) {
                        s.report(e);
                    }
                };
                if editable && !present {
                    items.push(self.menu_row(t::add_bookmark(), &BOOKMARK, toggle));
                }
                if outline.is_empty() && !editable {
                    items.push(info(t::web_no_outline()));
                }
                for (name, page) in outline {
                    items.push(self.item(&name, move |s| {
                        s.goto(page);
                        s.show(None);
                    }));
                }
                if editable && present {
                    rule(&mut items);
                    items.push(self.danger_row(t::delete_bookmark(), &ic::TRASH, toggle));
                }
            }
            Read => {
                if s.is_reflowable() {
                    let opts = s.book_options().unwrap_or_default();
                    items.extend(self.book_text_options(&opts));
                } else {
                    let pick = |label: &str, selected: bool, serif: bool, action: fn(&mut MobileView)| {
                        let mut f = k.ty.ui_medium;
                        f.family = if serif { reader_view_core::SERIF } else { rune::Family::Sans };
                        let mut b = self.button(label, action).grow(1.).px(12.);
                        if selected {
                            b = b.radius(24.).fill(k.c.bg_icon_button_contrast);
                        }
                        b.child(text(label.to_owned()).font(f).color(if selected { k.c.submit_fg } else { k.c.text_base }).truncate())
                    };
                    items.push(row().w_full().gap(8.).child(pick(t::mobile_serif(), s.serif, true, |s| s.serif = true)).child(pick(
                        t::mobile_sans(),
                        !s.serif,
                        false,
                        |s| s.serif = false,
                    )));
                    items.push(
                        row()
                            .w_full()
                            .center_y()
                            .child(self.glyph(t::reading_smaller(), &ic::MINUS, |s| s.font_size = (s.font_size - 2.).max(13.)))
                            .child(
                                text(format!("{} pt", s.font_size))
                                    .font(k.ty.ui.features("'tnum' 1"))
                                    .color(k.c.text_base)
                                    .align(rune::Align::Center)
                                    .grow(1.),
                            )
                            .child(self.glyph(t::reading_bigger(), &ic::PLUS, |s| s.font_size = (s.font_size + 2.).min(39.))),
                    );
                    let auto = pick(t::mobile_theme_auto(), s.paper == 3, false, |s| s.paper = 3);
                    let light = pick(t::mobile_appearance_light(), s.paper == 0, false, |s| s.paper = 0);
                    let sepia = pick(t::mobile_sepia(), s.paper == 1, false, |s| s.paper = 1);
                    let dark = pick(t::mobile_appearance_dark(), s.paper == 2, false, |s| s.paper = 2);
                    if width - 32. < 420. {
                        items.push(row().w_full().gap(8.).child(auto).child(light));
                        items.push(row().w_full().gap(8.).child(sepia).child(dark));
                    } else {
                        items.push(row().w_full().gap(8.).child(auto).child(light).child(sepia).child(dark));
                    }
                    items.push(self.item(t::web_return_to_pdf(), |s| {
                        s.show(None);
                        s.back();
                    }));
                }
            }
            Colour => {
                let names = [t::colour_yellow(), t::colour_green(), t::colour_blue(), t::colour_purple(), t::colour_red(), t::colour_black()];
                if let Some(tool) = s.tool.or_else(|| s.selection.map(|_| Tool::Highlight)) {
                    let mut palette = row().w_full().center();
                    for (name, swatch) in names.into_iter().zip(markup::SWATCHES) {
                        let ring = if s.swatch(tool) == swatch { k.c.border_focus } else { Color::TRANSPARENT };
                        palette = palette.child(
                            self.button(name, move |s| {
                                if s.tool.is_none() {
                                    for t in [Tool::Highlight, Tool::Underline, Tool::Strikeout, Tool::Note] {
                                        s.colours.insert(t, swatch);
                                    }
                                } else {
                                    s.colours.insert(tool, swatch);
                                }
                                s.show(None);
                            })
                            .grow(1.)
                            .child(el().size(36., 36.).radius(18.).border(2., ring).center().child(self.swatch(swatch.paint(), 26.))),
                        );
                    }
                    items.push(palette);
                }
            }
            Tools => {
                if s.is_editable() {
                    for (tool, glyph) in [
                        (Tool::Highlight, &icons::HIGHLIGHT),
                        (Tool::Underline, &icons::UNDERLINE),
                        (Tool::Strikeout, &icons::STRIKE),
                        (Tool::Ink, &icons::INK),
                        (Tool::Note, &ic::COMMENT),
                        (Tool::AddText, &ic::OUTLINE_TEXT),
                        (Tool::EditText, &ic::PENCIL_LINE),
                        (Tool::Stamp, &STAMP),
                    ] {
                        items.push(self.menu_row(tool_name(tool), glyph, move |s| s.select_tool(tool)));
                    }
                    items.push(self.menu_row(t::mobile_sign(), &icons::SIGN, MobileView::sign));
                    rule(&mut items);
                    items.push(self.danger_row(t::markup_redact(), &icons::REDACT, |s| s.select_tool(Tool::Redact)));
                }
            }
            More => {
                if s.is_editable() && s.edit.as_ref().is_some_and(EditDoc::can_redo) {
                    items.push(self.menu_row(t::redo(), &icons::REDO, |s| {
                        s.redo();
                        s.show(None);
                    }));
                }
                if s.is_editable() {
                    items.push(self.menu_row(t::save(), &ic::DOWNLOAD, |s| s.show(Some(Save))));
                }
                if s.is_reflowable() {
                    items.push(self.menu_row(t::mobile_text_options(), &ic::OUTLINE_TEXT, |s| s.show(Some(Read))));
                } else {
                    items.push(self.menu_row(t::reading_mode(), &ic::OUTLINE_TEXT, |s| s.show(Some(Read))));
                }
                if !s.reading {
                    let current = match s.page_theme_override() {
                        None => t::page_appearance_use_default(),
                        Some(preset) => preset_name(preset),
                    };
                    let appearance_row = self
                        .button(t::page_appearance(), |s| s.show(Some(PageAppearance)))
                        .key("mobile-page-appearance-row")
                        .w_full()
                        .child(
                            row()
                                .w_full()
                                .h(48.)
                                .center_y()
                                .px(8.)
                                .gap(12.)
                                .child(icon(&ic::APPEARANCE, 22.).color(k.c.icon_base))
                                .child(
                                    text(t::page_appearance())
                                        .font(k.ty.ui)
                                        .color(k.c.text_base)
                                        .truncate()
                                        .min_w(0.)
                                        .grow(1.),
                                )
                                .child(
                                    text(current.to_owned())
                                        .font(k.ty.small)
                                        .color(k.c.text_muted)
                                        .truncate()
                                        .shrink()
                                        .min_w(0.),
                                )
                                .child(icon(&ic::CHEVRON_RIGHT, 16.).color(k.c.icon_muted)),
                        );
                    items.push(appearance_row);
                }
                rule(&mut items);
                items.push(self.menu_row(t::pages(), &bars::PAGES, |s| s.show(Some(Pages))));
                items.push(self.menu_row(t::mobile_contents(), &ic::BULLET_LIST, |s| s.show(Some(Outline))));
                items.push(self.menu_row(t::menu_bookmarks(), &BOOKMARK, |s| s.show(Some(Bookmarks))));
                items.push(self.menu_row(t::layers(), &ic::CUBE, |s| s.show(Some(Layers))));
                if s.is_editable() {
                    rule(&mut items);
                    items.push(self.menu_row(t::scope_tool(), &ic::PENCIL_LINE, |s| s.show(Some(Tools))));
                    items.push(self.menu_row(t::web_arrange_pages(), &ic::OUTLINE_SLIDERS, |s| s.show(Some(Arrange))));
                }
                rule(&mut items);
                if s.can_convert_to_pdf() {
                    items.push(
                        self.menu_row(t::convert_to_pdf().trim_end_matches('…'), &ic::OUTLINE_SHARE, |s| {
                            if s.convert_to_pdf().is_ok() {
                                s.show(None);
                            }
                        })
                        .key("mobile-convert-to-pdf"),
                    );
                }
                let export_label = if s.is_editable() { t::web_export_reduce() } else { t::mobile_export() };
                items.push(self.menu_row(export_label, &ic::OUTLINE_SHARE, |s| s.show(Some(Export))));
                if s.doc.as_ref().is_some_and(|d| d.capabilities().supports_ocr()) {
                    items.push(self.menu_row(t::ocr_web_find(), &ic::MAGNIFYING_GLASS, |s| s.show(Some(Ocr))));
                }
                rule(&mut items);
                items.push(self.menu_row(t::settings(), &ic::SETTINGS_GEAR, |s| s.show(Some(Settings))));
            }
            Settings => {
                items.push(text(t::mobile_appearance()).font(k.ty.ui_medium).color(k.c.text_muted).w_full().px(8.).py(8.));
                let choice = |label: &str, selected: bool, pick: Appearance| {
                    let mut b = self.button(label, move |s| s.set_appearance(pick)).grow(1.).px(12.);
                    if selected {
                        b = b.radius(24.).fill(k.c.bg_icon_button_contrast);
                    }
                    b.child(text(label.to_owned()).font(k.ty.ui_medium).color(if selected { k.c.submit_fg } else { k.c.text_base }).truncate())
                };
                items.push(
                    row()
                        .w_full()
                        .gap(8.)
                        .child(choice(t::mobile_appearance_system(), s.appearance == Appearance::System, Appearance::System))
                        .child(choice(t::mobile_appearance_light(), s.appearance == Appearance::Light, Appearance::Light))
                        .child(choice(t::mobile_appearance_dark(), s.appearance == Appearance::Dark, Appearance::Dark)),
                );
                items.push(text(t::pages()).font(k.ty.ui_medium).color(k.c.text_muted).w_full().px(8.).py(8.));
                let mut pages_section = col()
                    .key("settings-pages")
                    .w_full()
                    .gap(8.)
                    .child(text(t::page_appearance()).font(k.ty.small_medium).color(k.c.text_base).w_full().px(8.).pt(4.))
                    .child(self.settings_page_appearance_grid())
                    .child(
                        text(t::page_appearance_about())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .wrap()
                            .w_full()
                            .px(8.),
                    );
                if s.page_appearance() == PageAppearance::Custom || s.any_tab_uses_custom() || s.custom_colours_open {
                    pages_section = pages_section.child(self.custom_page_colours());
                }
                pages_section = pages_section
                    .child(self.switch(t::keep_image_colours(), s.keep_images(), MobileView::set_keep_images).key("mobile-keep-image-colours"))
                    .child(
                        text(t::keep_image_colours_about())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .wrap()
                            .w_full()
                            .px(8.)
                            .pb(8.),
                    );
                items.push(pages_section);
                items.push(self.switch(t::settings_recent_files(), s.keep_recents(), MobileView::set_keep_recents).key("mobile-recent-files"));
                items.push(link(t::web_privacy(), Privacy));
                items.push(
                    self.item(&t::whats_new_in(reader_view_core::releases::current().version), |s| {
                        s.show(None);
                        s.open_whats_new();
                    })
                    .key("whats-new"),
                );
                if !s.recent_files().is_empty() {
                    items.push(self.item(t::web_clear_recents(), MobileView::clear_recents));
                }
                let formats = reader_core::FormatRegistry::global().all_meta();
                if !formats.is_empty() {
                    items.push(text(t::plugins_builtin_formats()).font(k.ty.ui_medium).color(k.c.text_muted).w_full().px(8.).py(8.));
                    items.push(
                        text(t::plugins_builtin_formats_about())
                            .font(k.ty.small)
                            .color(k.c.text_muted)
                            .wrap()
                            .w_full()
                            .px(8.)
                            .pb(4.),
                    );
                    for meta in formats {
                        let id = meta.id;
                        let (display, settings_id) = (meta.display_name, meta.settings_id);
                        let on = reader_core::FormatRegistry::global().is_enabled(id);
                        items.push(
                            self.switch_with(display, on, move |_, enabled| {
                                reader_core::FormatRegistry::global().set_enabled(id, enabled);
                            })
                            .key(format!("format-toggle-{settings_id}")),
                        );
                        items.push(
                            text(t::format_read_only_desc(display))
                                .font(k.ty.small)
                                .color(k.c.text_muted)
                                .wrap()
                                .w_full()
                                .px(8.)
                                .pb(8.),
                        );
                    }
                }
            }
            PageAppearance => {
                let override_preset = s.page_theme_override();
                let mut choices = col()
                    .key("page-appearance-choices")
                    .role("radiogroup")
                    .label(t::page_appearance())
                    .w_full()
                    .gap(4.);
                for (preset, label, id) in [
                    (None, t::page_appearance_use_default(), "use-default"),
                    (Some(PagePreset::Original), t::page_appearance_original(), "original"),
                    (Some(PagePreset::Sepia), t::page_appearance_sepia(), "sepia"),
                    (Some(PagePreset::Sage), t::page_appearance_sage(), "sage"),
                    (Some(PagePreset::Dark), t::page_appearance_dark(), "dark"),
                    (Some(PagePreset::Custom), t::page_appearance_custom(), "custom"),
                ] {
                    let on = override_preset == preset;
                    let paper = match preset {
                        None => s.default_page_theme().paper(),
                        Some(p) => p.resolve(s.custom_paper(), s.custom_ink(), s.keep_images()).paper(),
                    };
                    let paper_swatch = el()
                        .size(16., 16.)
                        .radius(8.)
                        .fill(Color::srgb_u8(paper[0], paper[1], paper[2]))
                        .border(1., if k.dark { k.c.border_strong } else { k.c.border_base });
                    let mark = el()
                        .size(20., 20.)
                        .radius(10.)
                        .border(1.5, if on { k.c.bg_accent } else { k.c.border_base })
                        .fill(if on { k.c.bg_accent } else { Color::TRANSPARENT })
                        .center()
                        .child(if on {
                            icon(&ic::CHECK_SMALL, 14.).color(k.c.submit_fg)
                        } else {
                            el().size(1., 1.)
                        });
                    choices = choices.child(
                        self.button(label, move |s| s.set_page_preset(preset))
                            .key(format!("page-appearance-{id}"))
                            .w_full()
                            .h(48.)
                            .px(8.)
                            .role("radio")
                            .checked(on)
                            .label(label)
                            .child(
                                row()
                                    .w_full()
                                    .center_y()
                                    .gap(8.)
                                    .child(text(label.to_owned()).font(k.ty.ui).color(k.c.text_base).grow(1.).min_w(0.).truncate())
                                    .child(paper_swatch)
                                    .child(mark),
                            ),
                    );
                }
                items.push(choices);
                rule(&mut items);
                items.push(
                    self.button(t::page_appearance_change_colours(), |s| s.open_page_colours_settings())
                        .key("page-appearance-change-colours")
                        .w_full()
                        .px(8.)
                        .child(
                            row()
                                .w_full()
                                .h(48.)
                                .center_y()
                                .child(
                                    text(t::page_appearance_change_colours())
                                        .font(k.ty.ui_medium)
                                        .color(k.c.text_base)
                                        .grow(1.)
                                        .min_w(0.)
                                        .truncate(),
                                )
                                .child(icon(&ic::CHEVRON_RIGHT, 16.).color(k.c.icon_muted)),
                        ),
                );
            }
            Privacy => items.push(info(t::web_privacy_about())),
            Arrange => {
                if s.is_editable() {
                    let run = |action: Action| {
                        move |s: &mut MobileView| match s.organize(action) {
                            Ok(()) => s.show(None),
                            Err(e) => s.report(e),
                        }
                    };
                    items.push(self.menu_row(t::rotate_right(), &ic::OUTLINE_ROTATE_CLOCKWISE, run(Action::Rotate)));
                    rule(&mut items);
                    if s.page() > 0 {
                        items.push(self.menu_row(t::web_move_earlier(), &ic::ARROW_LEFT, run(Action::Earlier)));
                    }
                    if s.page() + 1 < s.layout.len() {
                        items.push(self.menu_row(t::web_move_later(), &ic::ARROW_RIGHT, run(Action::Later)));
                    }
                    if s.layout.len() > 1 {
                        rule(&mut items);
                    }
                    items.push(self.menu_row(t::pages_duplicate(), &ic::COPY, run(Action::Duplicate)));
                    items.push(self.menu_row(t::mobile_insert_blank_page(), &ic::PLUS, run(Action::Insert)));
                    if s.layout.len() > 1 {
                        rule(&mut items);
                        items.push(self.danger_row(t::mobile_delete_page(), &ic::TRASH, run(Action::Delete)));
                    }
                }
            }
            Layers => {
                let layers = s.layer_rows();
                if layers.is_empty() {
                    items.push(info(t::layers_empty()));
                }
                for (i, (name, on, _)) in layers.into_iter().enumerate() {
                    let label = if on { t::layer_hide(&name) } else { t::layer_show(&name) };
                    items.push(self.item(&label, move |s| s.toggle_layer(i)));
                }
            }
            Export => {
                let mut formats: Vec<(&str, Format)> = Vec::new();
                if s.can_convert_to_pdf() {
                    formats.push((t::convert_to_pdf().trim_end_matches('…'), Format::Pdf));
                }
                formats.push((t::web_export_plain_text(), Format::Text));
                formats.push((t::web_export_markdown(), Format::Markdown));
                formats.push((t::mobile_export_word(), Format::Word));
                formats.push((t::mobile_export_excel(), Format::Excel));
                if s.is_editable() {
                    formats.push((t::reduce_title(), Format::Reduce));
                }
                for (label, format) in formats {
                    let item = self.item(label, move |s| {
                        if s.export(format).is_ok() {
                            s.show(None);
                        }
                    });
                    items.push(if format == Format::Pdf { item.key("mobile-convert-to-pdf") } else { item });
                }
            }
            Ocr => {
                items.push(info(t::web_ocr_about()));
                items.push(self.primary(t::ocr_web_find(), |s| {
                    if let Some(d) = s.doc.clone() {
                        s.request(Request::Ocr(d));
                    }
                    s.show(None);
                }));
            }
            Note => items.push(info(&s.input.text)),
            ConfirmRedaction => {
                items.push(info(t::redact_about()));
                items.push(info(t::web_redact_about_properties()));
                items.push(
                    self.button(t::redact_apply(), |s| match s.mark(Tool::Redact) {
                        Ok(()) => {
                            s.tool = None;
                            s.show(None);
                            s.error = None;
                        }
                        Err(e) => s.report(e),
                    })
                    .child(text(t::redact_apply()).font(k.ty.ui_medium).color(k.c.danger.fg)),
                );
            }
            Input => {
                items.push(row().w_full().child(self.field(title)));
                items.push(self.primary(t::done(), MobileView::finish_form_input));
            }
            Close => {
                items.push(info(t::save_changes_about()));
                items.push(self.menu_row(t::save(), &ic::DOWNLOAD, |s| s.show(Some(Save))));
                rule(&mut items);
                items.push(self.danger_row(t::dont_save(), &ic::CLOSE, MobileView::discard_and_close));
            }
            Save => {
                if s.is_editable() {
                    for (label, request) in [
                        (t::save_as(), Request::Save as fn(String, Vec<u8>) -> Request),
                        (t::ocr_models_download(), Request::Download),
                        (t::mobile_share(), Request::Share),
                        (t::web_save_to_drive(), Request::DriveSave),
                    ] {
                        items.push(self.item(label, move |s| s.send_pdf(request)));
                    }
                }
            }
            TabMenu => {
                let id = s.menu_target;
                let grouped = id
                    .and_then(|id| s.pages.iter().find(|p| p.id == id))
                    .and_then(|p| p.group)
                    .is_some();
                if grouped {
                    items.push(self.menu_row(
                        t::remove_from_group(),
                        &ic::OUTLINE_XMARK,
                        move |s| {
                            if let Some(id) = id {
                                s.set_tab_group(id, None);
                            }
                            s.show(None);
                        },
                    ));
                }
                if !s.tab_groups.is_empty() {
                    items.push(
                        self.menu_row(t::add_to_group(), &ic::FOLDER, |s| s.show(Some(TabGroups))),
                    );
                }
                items.push(self.menu_row(t::add_new_tab_group(), &ic::PLUS, move |s| {
                    if let Some(id) = id {
                        s.new_tab_group(id);
                    }
                    s.show(None);
                }));
                rule(&mut items);
                items.push(self.danger_row(t::close_tab(), &ic::CLOSE, move |s| {
                    s.show(None);
                    if let Some(id) = id {
                        s.close_tab_id(id);
                    }
                }));
            }
            TabGroups => {
                let target = s.menu_target;
                for group in &s.tab_groups {
                    let gid = group.id;
                    let label = MobileView::group_label(group);
                    let ink = tabs::group_color(group.color, s.dark);
                    let row_button = self
                        .button(&label, move |s| {
                            if let Some(id) = target {
                                s.set_tab_group(id, Some(gid));
                            }
                            s.show(None);
                        })
                        .w_full()
                        .h(48.)
                        .child(
                            row()
                                .w_full()
                                .center_y()
                                .px(8.)
                                .gap(12.)
                                .child(self.swatch(ink, 16.))
                                .child(
                                    text(label.clone())
                                        .font(k.ty.ui)
                                        .color(k.c.text_base)
                                        .truncate()
                                        .min_w(0.)
                                        .grow(1.),
                                ),
                        );
                    items.push(row_button);
                }
                items.push(self.menu_row(t::new_tab_group(), &ic::PLUS, move |s| {
                    if let Some(id) = target {
                        s.new_tab_group(id);
                    }
                    s.show(None);
                }));
            }
            GroupMenu => {
                let group = s.menu_group;
                let collapsed = group
                    .and_then(|g| s.group_at(g))
                    .is_some_and(|g| g.collapsed);
                items.push(self.menu_row(t::open_in_group(), &ic::OPEN_FILE, move |s| {
                    if let Some(g) = group {
                        s.request_open_in_group(g);
                    } else {
                        s.show(None);
                    }
                }));
                items.push(
                    self.menu_row(t::rename_tab_group(), &ic::PENCIL_LINE, move |s| {
                        if let Some(g) = group {
                            s.start_group_rename(g);
                        } else {
                            s.show(None);
                        }
                    }),
                );
                items.push(
                    self.menu_row(t::change_group_color(), &ic::OUTLINE_DOTS, |s| {
                        s.show(Some(GroupColor))
                    }),
                );
                items.push(self.menu_row(
                    if collapsed {
                        t::expand_tab_group()
                    } else {
                        t::collapse_tab_group()
                    },
                    if collapsed {
                        &ic::CHEVRON_RIGHT
                    } else {
                        &ic::CHEVRON_DOWN
                    },
                    move |s| {
                        if let Some(g) = group {
                            s.toggle_tab_group(g);
                        }
                        s.show(None);
                    },
                ));
                rule(&mut items);
                items.push(
                    self.menu_row(t::ungroup_tabs(), &ic::OUTLINE_PAIR, move |s| {
                        if let Some(g) = group {
                            s.ungroup_tabs(g);
                        }
                        s.show(None);
                    }),
                );
                rule(&mut items);
                items.push(self.danger_row(t::close_tab_group(), &ic::CLOSE, move |s| {
                    if let Some(g) = group {
                        s.close_tab_group(g);
                    }
                    if s.sheet() == Some(GroupMenu) {
                        s.show(None);
                    }
                }));
            }
            GroupColor => {
                let group = s.menu_group;
                let current = group.and_then(|g| s.group_at(g)).map_or(0, |g| g.color % 8);
                for row_index in 0..2u8 {
                    let mut palette_row = row().w_full().gap(8.);
                    for col_index in 0..4u8 {
                        let i = row_index * 4 + col_index;
                        let name = tabs::group_color_name(i);
                        let ink = tabs::group_color(i, s.dark);
                        let mut swatch_button = self
                            .button(name, move |s| {
                                if let Some(g) = group {
                                    s.set_tab_group_color(g, i);
                                }
                                s.show(Some(GroupMenu));
                            })
                            .grow(1.)
                            .h(64.)
                            .child(col().center().gap(4.).child(self.swatch(ink, 24.)).child(
                                text(name.to_owned()).font(k.ty.small).color(k.c.text_base),
                            ));
                        if i == current {
                            swatch_button = swatch_button
                                .radius(16.)
                                .fill(k.c.bg_accent.alpha(0.14))
                                .border(1., k.c.bg_accent);
                        }
                        palette_row = palette_row.child(swatch_button);
                    }
                    items.push(palette_row);
                }
            }
            GroupName => {
                items.push(row().w_full().child(self.group_name_field()));
                items.push(self.primary(t::done(), MobileView::commit_group_rename));
            }
            Sign => {}
            Find => unreachable!(),
        }
        let rule_count = rules.get();
        let read_narrow = width - 32. < 420.;
        let max_height = (h - top - bottom - if centered { 48. } else { 12. }).max(1.);
        let height = match sheet {
            _ if two_columns => {
                let rows = items.len().div_ceil(2) as f32;
                68. + rows.min(((max_height - 68.) / 48.).floor().max(1.)) * 48.
            }
            Pages => {
                let rows = s.layout.len().saturating_sub(s.grid).min(6).div_ceil(3);
                let cell = grid_thumb_h(grid_cell(width - 32.)) + 28.;
                84. + rows as f32 * (cell + 8.) + if s.layout.len() > 6 { 48. } else { 0. }
            }
            More | Arrange | Tools => {
                84. + items.len().saturating_sub(rule_count) as f32 * 52. + rule_count as f32 * 21.
            }
            PageAppearance => 84. + 6. * 48. + 5. * 4. + 17. + 48.,
            Settings => max_height,
            Note | ConfirmRedaction => 370.,
            Read => {
                if s.is_reflowable() {
                    84. + items.len() as f32 * 56.
                } else if read_narrow {
                    336.
                } else {
                    290.
                }
            }
            _ => 84. + items.len() as f32 * 52. + if matches!(sheet, Privacy | Ocr) { 90. } else { 0. },
        };
        let height = height.min(max_height);
        let y = (if centered { top + (h - top - bottom - height) / 2. } else { h - bottom - height }) + s.sheet_offset;
        let head = row()
            .w_full()
            .h(56.)
            .center_y()
            .child(text(title.to_owned()).font(TextStyle::new(18., 600.)).color(k.c.text_base).grow(1.).min_w(0.).truncate_middle())
            .child(self.glyph(t::close(), &ic::CLOSE, MobileView::back).key("close-sheet"));
        let mut body = col().key(format!("sheet-{sheet:?}")).w_full().grow(1.).min_h(0.).scroll(ScrollSpec::default()).gap(4.);
        if two_columns {
            body = body.gap(0.);
            let cell = (width - 40.) * 0.5;
            let mut actions = items.into_iter();
            while let Some(first) = actions.next() {
                let mut pair = row().w_full().h(48.).gap(8.).child(first.w(cell));
                if let Some(second) = actions.next() {
                    pair = pair.child(second.w(cell));
                }
                body = body.child(pair);
            }
        } else {
            for item in items {
                body = body.child(item);
            }
        }
        let mut panel = col()
            .key("mobile-sheet")
            .absolute(x, y)
            .size(width, if centered { height } else { height + bottom + 16. })
            .radius(16.)
            .fill(k.c.bg_base)
            .px(16.);
        if centered {
            panel = panel.pb(12.);
        }
        if sheet == Read || s.dark {
            panel = panel.border(1., k.c.border_base);
        }
        panel = panel
            .role("dialog")
            .a11y_modal()
            .label(title.to_string())
            .child(head)
            .child(body)
            .on_background_press(|_: &mut H| {})
            .drag_threshold(8.)
            .claims_drag_axis(false)
            .on_drag(move |h: &mut H, d: &mut rune::Drag, _: &mut Tx| {
                let s = h.mobile();
                if d.phase == rune::Phase::Up {
                    if !d.cancelled && (d.dy > height * 0.3 || d.velocity[1] > 700.) {
                        s.back();
                    }
                    s.sheet_offset = 0.;
                } else {
                    s.sheet_offset = d.dy.max(0.);
                }
            });
        if !centered {
            panel = panel.child(el().h(bottom + 28.));
        }
        let scrim = el()
            .absolute(0., 0.)
            .size(w, h)
            .fill(Color::BLACK.alpha(if sheet == Read { 0.12 } else { 0.35 }))
            .a11y_hidden()
            .on_background_press(|h: &mut H| h.mobile().back());
        root.child(scrim).child(panel)
    }

    fn grid(&self, width: f32) -> El {
        let s = self.s;
        let k = self.k;
        let mut grid = col().w_full().gap(8.);
        let n = s.layout.len();
        let cell = grid_cell(width);
        let paper_color = reader_view_core::tiles::solid_color(Some(s.page_theme().paper()));
        let rows = n.saturating_sub(s.grid).min(6).div_ceil(3).max(1) as f32;
        let available = s.viewport[1] - s.insets[0] - s.insets[2] - 96. - if n > 6 { 48. } else { 0. };
        let thumb = grid_thumb_h(cell).min((available / rows - 36.).floor().max(48.));
        let cell_h = (thumb + 28.).ceil();
        for start in (s.grid..(s.grid + 6).min(n)).step_by(3) {
            let mut line = row().w_full().gap(8.).justify_center();
            for i in start..(start + 3).min(n) {
                let size = s.layout.sizes[i];
                let scale = ((cell - 8.) / size.w.max(1.)).min(thumb / size.h.max(1.)).max(0.001);
                let mut paper = el().size(size.w * scale, size.h * scale).fill(paper_color);
                if let Some((_, px)) = s.thumbs.iter().find(|(p, _)| *p == i) {
                    paper = paper.pixels(px);
                }
                let page = self
                    .button(&t::mobile_page(i + 1), move |s| {
                        s.goto(i);
                        s.show(None);
                    })
                    .size(cell, cell_h)
                    .fill(k.c.layer_02)
                    .radius(8.)
                    .border(1., if i == s.page() { k.c.border_focus } else { k.c.border_base })
                    .child(col().center().gap(4.).child(paper).child(text((i + 1).to_string()).font(k.ty.small).color(k.c.text_base)));
                line = line.child(page);
            }
            grid = grid.child(line);
        }
        let mut steps = row().w_full();
        if s.grid > 0 {
            steps = steps.child(self.word(t::web_previous(), |s| {
                s.grid = s.grid.saturating_sub(6);
                s.thumbs.clear();
            }));
        }
        if s.grid + 6 < n {
            steps = steps.child(el().grow(1.)).child(self.word(t::web_next(), |s| {
                s.grid += 6;
                s.thumbs.clear();
            }));
        }
        grid.child(steps)
    }
}

impl MobileView {
    pub(crate) fn thumbnail_tick(&mut self) -> bool {
        if self.sheet != Some(Pages) {
            return false;
        }
        let Some(doc) = &self.doc else {
            return false;
        };
        let Some(i) = (self.grid..(self.grid + 6).min(doc.page_count())).find(|i| !self.thumbs.iter().any(|(page, _)| page == i)) else {
            return false;
        };
        let size = self.layout.sizes[i];
        let [w, h] = self.viewport;
        let cell = grid_cell((sheet_width(w, h, self.insets) - 32.).max(1.));
        let target = (cell - 8.).max(grid_thumb_h(cell)).max(1.);
        let dpi = if self.scale.is_finite() { self.scale.max(1.) } else { 1. };
        let pixels = (target * dpi).max(256.);
        let mut req = reader_core::RenderRequest::page(i, pixels / size.w.max(size.h).max(1.));
        req.theme = self.page_theme();
        let px = rune::Pixels::new();
        if let Ok(b) = doc.render(&req, &reader_core::CancelToken::new()) {
            px.set(b.width, b.height, b.data);
        }
        self.thumbs.push((i, px));
        true
    }
}

/// Tablets show sheets as centred cards; phones keep them as full-width bottom sheets.
pub(super) fn sheet_centered(w: f32, h: f32) -> bool {
    w >= 600. && h >= 600.
}

pub(super) fn sheet_width(w: f32, h: f32, insets: [f32; 4]) -> f32 {
    let [_, right, _, left] = insets;
    let available = (w - left - right).max(1.);
    if sheet_centered(w, h) { (available - 48.).clamp(1., 560.) } else { available.clamp(1., 640.) }
}

/// Three columns, capped so tablets do not stretch thumbnails across the card.
fn grid_cell(width: f32) -> f32 {
    ((width - 16.) / 3.).clamp(1., 140.)
}

fn grid_thumb_h(cell: f32) -> f32 {
    ((cell - 8.) * 1.1).clamp(1., 120.)
}
