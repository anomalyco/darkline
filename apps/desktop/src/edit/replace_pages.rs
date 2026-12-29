//! Replacing pages in the UI: match pages of the current document to a revised PDF by page label
//! or page number, let each row be overridden, and replace the mapped pages while keeping their
//! markups. Applying is one undoable edit (`Op::ReplacePages`), reported by a neutral hint pill.

use crate::chrome::DialogActions;
use crate::app::App;
use crate::chrome;
use reader_i18n::t;
use reader_ops::Bytes;
use reader_ops::edit::replace_pages::{MatchMode, ReplacePagesPlan, plan_replace_pages};
use reader_ops::edit::{self, Op, PageGeom};
use rune::time::Instant;
use rune::{El, FileDialogOptions, ScrollSpec, Tx, col, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Kit, ScrollBar, SegmentedControl,
};
use rune_theme_opencode::icons as ic;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// How long the done hint stays before it expires.
const HINT_LIFE: Duration = Duration::from_secs(4);
const LIST_H: f32 = 280.0;

pub struct State {
    pub open: bool,
    pub tab_id: Option<u64>,
    pub revised_path: Option<PathBuf>,
    pub revised_name: String,
    pub revised_bytes: Option<Arc<Bytes>>,
    pub mode: MatchMode,
    pub plan: Option<ReplacePagesPlan>,
    pub append_unmatched: bool,
    pub error: Option<String>,
    pub hint: Option<(String, Instant)>,
}

impl Default for State {
    fn default() -> Self {
        State {
            open: false,
            tab_id: None,
            revised_path: None,
            revised_name: String::new(),
            revised_bytes: None,
            mode: MatchMode::Label,
            plan: None,
            append_unmatched: false,
            error: None,
            hint: None,
        }
    }
}

fn tab_matches(s: &App) -> bool {
    s.tab().map(|t| t.id) == s.edit.rpg.tab_id
}

fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn page_title(label: Option<&str>, index: usize) -> String {
    let n = index + 1;
    let number = t::replace_pages_page_n(n as u64);
    let number_text = n.to_string();
    match label.map(str::trim).filter(|l| !l.is_empty() && *l != number_text.as_str()) {
        Some(l) => format!("{l} · {number}"),
        None => number,
    }
}

/// Every revised page as (0-based page index, label), sorted by page index.
fn all_revised_pages(plan: &ReplacePagesPlan) -> Vec<(usize, String)> {
    let mut all: Vec<(usize, String)> = Vec::new();
    for r in &plan.rows {
        if let Some(j) = r.revised_page {
            let label = r.revised_label.clone().unwrap_or_else(|| (j + 1).to_string());
            if !all.iter().any(|(idx, _)| *idx == j) {
                all.push((j, label));
            }
        }
    }
    for (j, label) in &plan.unmatched_revised {
        if !all.iter().any(|(idx, _)| idx == j) {
            all.push((*j, label.clone()));
        }
    }
    all.sort_by_key(|(j, _)| *j);
    all
}

fn discard_picked(s: &App, path: &Path) {
    let in_use = s.edit.rpg.revised_path.as_deref() == Some(path);
    if !in_use {
        crate::files::release(path);
    }
}

fn pick_file(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions {
        title: t::replace_pages_choose().into(),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_open(
        tx,
        options,
        |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| {
            let mut iter = paths.into_iter();
            let Some(path) = iter.next() else { return };
            for extra in iter {
                crate::files::release(&extra);
            }
            load_revised(s, path);
        },
    );
}

/// Edit's Replace pages command: open the dialog and pick a revised PDF when none is loaded.
pub fn open(s: &mut App, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return;
    }
    if s.edit.rpg.tab_id != s.tab().map(|t| t.id) {
        close(s);
    }
    open_dialog(s);
    if s.edit.rpg.revised_bytes.is_none() {
        pick_file(s, tx);
    }
}

/// Open the dialog with its current state (no picker).
pub fn open_dialog(s: &mut App) {
    s.edit.rpg.tab_id = s.tab().map(|t| t.id);
    s.edit.rpg.open = true;
    s.edit.rpg.error = None;
    s.mark_dirty();
}

/// Read a revised PDF and plan its matches against the current document.
pub fn load_revised(s: &mut App, path: PathBuf) {
    s.edit.rpg.tab_id = s.tab().map(|t| t.id);
    let bytes = match crate::files::bytes(&path) {
        Ok(b) => Arc::new(b),
        Err(e) => {
            tracing::warn!("replace pages: can't open revised PDF: {e}");
            discard_picked(s, &path);
            s.edit.rpg.open = true;
            s.edit.rpg.error = Some(t::replace_pages_open_failed().to_string());
            s.mark_dirty();
            return;
        }
    };
    let mode = s.edit.rpg.mode;
    let plan_result = match super::editor(s) {
        Some(ed) => plan_replace_pages(&ed.doc, bytes.clone(), mode),
        None => {
            discard_picked(s, &path);
            return;
        }
    };
    let plan = match plan_result {
        Ok(plan) => plan,
        Err(e) => {
            tracing::warn!("replace pages: can't open revised PDF: {e}");
            discard_picked(s, &path);
            s.edit.rpg.open = true;
            s.edit.rpg.error = Some(t::replace_pages_open_failed().to_string());
            s.mark_dirty();
            return;
        }
    };
    let name = file_name_of(&path);
    let old = s.edit.rpg.revised_path.replace(path.clone());
    s.edit.rpg.revised_name = name;
    s.edit.rpg.revised_bytes = Some(bytes);
    s.edit.rpg.plan = Some(plan);
    s.edit.rpg.append_unmatched = false;
    s.edit.rpg.error = None;
    s.edit.rpg.open = true;
    if let Some(old) = old && old != path {
        crate::files::release(&old);
    }
    s.mark_dirty();
}

/// Close the dialog and release the picked file.
pub fn close(s: &mut App) {
    let old = s.edit.rpg.revised_path.take();
    s.edit.rpg = State::default();
    if let Some(old) = old {
        crate::files::release(&old);
    }
    s.mark_dirty();
}

pub fn on_tab_closed(s: &mut App, id: u64) {
    if s.edit.rpg.tab_id == Some(id) {
        close(s);
    }
}

pub fn dialog_open(s: &App) -> bool {
    s.edit.rpg.open
}

/// The last done hint, while it is still live.
pub fn pill_note(s: &App) -> Option<String> {
    let (words, at) = s.edit.rpg.hint.as_ref()?;
    if Instant::now() >= *at + HINT_LIFE {
        return None;
    }
    Some(words.clone())
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = if s.edit.rpg.open { None } else { s.edit.rpg.error.clone() }?;
    Some(chrome::error_pill(
        chrome::Failed {
            key: "replace-pages-error",
            title,
            about: None,
            fix: None,
            details: None,
            close: dismiss_error,
        },
        k,
    ))
}

fn dismiss_error(s: &mut App) {
    s.edit.rpg.error = None;
    s.mark_dirty();
}

/// Expire the done hint. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    let expired = s.edit.rpg.hint.as_ref().is_some_and(|(_, at)| Instant::now() >= *at + HINT_LIFE);
    if expired {
        s.edit.rpg.hint = None;
        s.mark_dirty();
    }
    expired
}

fn recompute_plan(s: &mut App, mode: MatchMode) {
    if !tab_matches(s) {
        close(s);
        return;
    }
    let Some(bytes) = s.edit.rpg.revised_bytes.clone() else { return };
    let plan_result = match super::editor(s) {
        Some(ed) => plan_replace_pages(&ed.doc, bytes, mode),
        None => return,
    };
    match plan_result {
        Ok(plan) => {
            s.edit.rpg.mode = mode;
            s.edit.rpg.plan = Some(plan);
            s.edit.rpg.error = None;
        }
        Err(e) => {
            tracing::warn!("replace pages: can't plan matches: {e}");
            s.edit.rpg.error = Some(t::replace_pages_open_failed().to_string());
        }
    }
    s.mark_dirty();
}

fn set_mapping(s: &mut App, row_i: usize, revised: Option<usize>) {
    if !tab_matches(s) {
        close(s);
        return;
    }
    let Some(bytes) = s.edit.rpg.revised_bytes.clone() else { return };
    let Some(all) = s.edit.rpg.plan.as_ref().map(all_revised_pages) else { return };
    let rev_doc = match edit::source(bytes, None, None, 0)
        .map(|src| edit::EditDoc::open(Arc::new(src)))
    {
        Ok(doc) => doc,
        Err(e) => {
            tracing::warn!("replace pages: can't read revised PDF: {e}");
            s.edit.rpg.error = Some(t::replace_pages_open_failed().to_string());
            s.mark_dirty();
            return;
        }
    };
    let (base_sizes, rev_sizes) = {
        let Some(ed) = super::editor(s) else { return };
        let base_pages = ed.doc.pages();
        let base_sizes: Vec<(f64, f64)> = base_pages
            .iter()
            .map(|&b| PageGeom::of(&ed.doc, b).size())
            .collect();
        let rev_pages = rev_doc.pages();
        let rev_sizes: Vec<(f64, f64)> = rev_pages
            .iter()
            .map(|&r| PageGeom::of(&rev_doc, r).size())
            .collect();
        (base_sizes, rev_sizes)
    };
    let changed = {
        let st = &mut s.edit.rpg;
        let Some(plan) = st.plan.as_mut() else { return };
        let Some(chosen) = plan.rows.get_mut(row_i) else { return };
        chosen.revised_page = revised;
        for row in &mut plan.rows {
            match row.revised_page {
                Some(j) => {
                    let label = all
                        .iter()
                        .find(|(idx, _)| *idx == j)
                        .map(|(_, l)| l.clone());
                    let differs = match (base_sizes.get(row.base_page), rev_sizes.get(j)) {
                        (Some(&(bw, bh)), Some(&(rw, rh))) => {
                            (bw - rw).abs() > 0.5 || (bh - rh).abs() > 0.5
                        }
                        _ => false,
                    };
                    row.revised_label = label;
                    row.size_differs = differs;
                }
                None => {
                    row.revised_label = None;
                    row.size_differs = false;
                }
            }
        }
        let used: HashSet<usize> = plan.rows.iter().filter_map(|r| r.revised_page).collect();
        plan.matched_count = plan
            .rows
            .iter()
            .filter(|r| r.revised_page.is_some())
            .count();
        plan.total_markups_kept = plan.rows.iter().map(|r| r.markup_count).sum();
        plan.unmatched_revised = all
            .iter()
            .filter(|(j, _)| !used.contains(j))
            .cloned()
            .collect();
        true
    };
    if changed {
        s.edit.rpg.error = None;
        s.mark_dirty();
    }
}

fn open_pick_menu(s: &mut App, row_i: usize) {
    let Some(plan) = s.edit.rpg.plan.clone() else { return };
    let Some(row) = plan.rows.get(row_i) else { return };
    let all = all_revised_pages(&plan);
    let mut rows =
        crate::own_menu::Rows::new().item(
            crate::own_menu::Item::new("keep", t::replace_pages_keep_existing())
                .checked(row.revised_page.is_none()),
        );
    if !all.is_empty() {
        rows = rows.group();
    }
    for (j, label) in all {
        rows = rows.item(
            crate::own_menu::Item::new(j.to_string(), page_title(Some(&label), j))
                .checked(row.revised_page == Some(j)),
        );
    }
    let at = crate::own_menu::At::Under(format!("rp-pick-{row_i}"));
    crate::own_menu::open(s, t::replace_pages_col_replace(), rows.done(), at, move |s, id, _tx| {
        let revised = if id == "keep" {
            None
        } else {
            match id.parse::<usize>() {
                Ok(j) => Some(j),
                Err(_) => return,
            }
        };
        set_mapping(s, row_i, revised);
    });
}

fn fail(s: &mut App) {
    close(s);
    s.edit.rpg.error = Some(t::replace_pages_failed().to_string());
    s.mark_dirty();
}

fn apply(s: &mut App) {
    if !tab_matches(s) {
        close(s);
        return;
    }
    let (path, bytes, plan, append_unmatched) = {
        let st = &s.edit.rpg;
        (
            st.revised_path.clone(),
            st.revised_bytes.clone(),
            st.plan.clone(),
            st.append_unmatched,
        )
    };
    let (Some(path), Some(bytes), Some(plan)) = (path, bytes, plan) else { return };
    let mappings: Vec<(usize, usize)> = plan
        .rows
        .iter()
        .filter_map(|r| r.revised_page.map(|j| (r.base_page, j)))
        .collect();
    if mappings.is_empty() {
        return;
    }
    let count = mappings.len();
    let source = {
        let Some(ed) = super::editor(s) else {
            fail(s);
            return;
        };
        let Ok(index) = u16::try_from(ed.doc.source_count()) else {
            fail(s);
            return;
        };
        match edit::source(bytes, None, Some(&path), index) {
            Ok(src) => ed.doc.add_source(Arc::new(src)),
            Err(_) => {
                fail(s);
                return;
            }
        }
    };
    let (id, date) = reader_ops::edit::annots::stamp();
    if super::apply(
        s,
        Op::ReplacePages {
            source,
            mappings,
            append_unmatched,
            id,
            date,
        },
    )
    .is_some()
    {
        let words = t::replace_pages_done(count as u64);
        close(s);
        s.edit.rpg.hint = Some((words, Instant::now()));
        s.mark_dirty();
    } else {
        fail(s);
    }
}

/// The Replace pages dialog, while open.
pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !s.edit.rpg.open {
        return;
    }
    let base_title = s.tab().map(|t| t.title.clone()).unwrap_or_default();
    let st = &s.edit.rpg;
    {
        let c = &k.c;
        let dialog = chrome::dialog("replace-pages", t::replace_pages_title(), None, k)
            .width(560.0)
            .fit()
            .open(true)
            .on_close(close);
        let Some(plan) = st.plan.as_ref() else {
            let mut body = col().w_full().px(16.0).py(16.0).gap(12.0).items_center();
            body = body.child(
                text(t::replace_pages_empty_prompt())
                    .font(k.ty.ui)
                    .color(c.text_muted)
                    .wrap_anywhere()
                    .align(rune::Align::Center)
                    .key("replace-pages-empty"),
            );
            body = body.child(
                Button::new(t::replace_pages_choose())
                    .variant(ButtonVariant::Submit)
                    .on_press(pick_file)
                    .build(k)
                    .key("replace-pages-choose"),
            );
            if let Some(e) = st.error.clone() {
                body = body.child(chrome::inline_error("replace-pages-error", e, k).w_full());
            }
            let foot = row()
                .w_full()
                .px(16.0)
                .pb(16.0)
                .justify_end()
                .child(
                    Button::new(t::cancel())
                        .variant(ButtonVariant::Ghost)
                        .on_press(close)
                        .build(k)
                        .key("replace-pages-cancel"),
                );
            dialog.child(body).actions(foot).build(k, layer);
            return;
        };
        let rev_pages = all_revised_pages(plan);
        let mut body = col().w_full().px(16.0).gap(12.0);
        let header = row()
            .w_full()
            .gap(12.0)
            .center_y()
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(base_title)
                            .font(k.ty.ui_medium)
                            .color(c.text_base)
                            .truncate_middle(),
                    )
                    .child(
                        text(t::merge_pages_count(plan.rows.len() as u64))
                            .font(k.ty.small.features(chrome::TNUM))
                            .color(c.text_faint),
                    ),
            )
            .child(
                col()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(2.0)
                    .child(
                        text(st.revised_name.clone())
                            .font(k.ty.ui_medium)
                            .color(c.text_base)
                            .truncate_middle(),
                    )
                    .child(
                        text(t::merge_pages_count(rev_pages.len() as u64))
                            .font(k.ty.small.features(chrome::TNUM))
                            .color(c.text_faint),
                    ),
            )
            .child(
                Button::new(t::replace_pages_change())
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(pick_file)
                    .build(k)
                    .key("replace-pages-change"),
            );
        body = body.child(header);

        let labels = vec![
            t::replace_pages_match_label().to_string(),
            t::replace_pages_match_index().to_string(),
        ];
        let picked = if st.mode == MatchMode::Label { 0 } else { 1 };
        let avail = chrome::dialog_body_w(s, 560.0, 16.0);
        let widest = labels
            .iter()
            .map(|w| rune::text::measure(w, &[], k.ty.small_medium, None).0 + 24.0)
            .fold(0.0_f32, f32::max);
        let equal_w = widest * labels.len() as f32 + 16.0;
        let mode = SegmentedControl::new(&labels, Some(picked)).label(t::replace_pages_title()).on_pick(|s: &mut App, i: usize, _tx: &mut Tx| {
            let mode = if i == 0 { MatchMode::Label } else { MatchMode::Index };
            recompute_plan(s, mode);
        });
        let mode = if equal_w > avail { mode.width(Some(avail)) } else { mode.fit() };
        body = body.child(mode.build(k).key("replace-pages-mode"));

        let headers = row()
            .w_full()
            .gap(8.0)
            .px(8.0)
            .center_y()
            .child(
                text(t::replace_pages_col_current())
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(t::replace_pages_col_replace())
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0),
            )
            .child(
                text(t::replace_pages_col_markups())
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .grow(1.0)
                    .min_w(0.0),
            );
        body = body.child(headers);

        let list_h = chrome::dialog_body_h(s, 340.0, LIST_H);
        let mut list = col()
            .w_full()
            .gap(2.0)
            .max_h(list_h)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .key("replace-pages-list");
        for (i, r) in plan.rows.iter().enumerate() {
            let current = page_title(Some(r.base_label.as_str()), r.base_page);
            let replace = match r.revised_page {
                Some(j) => page_title(r.revised_label.as_deref(), j),
                None => t::replace_pages_keep_existing().to_string(),
            };
            let pick_key = format!("rp-pick-{i}");
            let shown = replace.clone();
            let button_font = k.ty.ui;
            let pick = Button::new(replace)
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .expanded(crate::own_menu::open_under(s, &pick_key))
                .label_with(move |_, ink| {
                    row()
                        .w_full()
                        .justify_between()
                        .center_y()
                        .gap(4.0)
                        .child(
                            text(shown)
                                .font(button_font)
                                .color(ink)
                                .truncate_middle()
                                .min_w(0.0)
                                .shrink(),
                        )
                        .child(rune::icon(&ic::CHEVRON_DOWN, 12.0).color(ink).shrink())
                })
                .on_press(move |s: &mut App| open_pick_menu(s, i))
                .build(k)
                .key(pick_key)
                .w_full()
                .justify_start()
                .px(0.0);
            let markups = if r.markup_count > 0 {
                t::replace_pages_markups_kept(r.markup_count as u64)
            } else {
                t::replace_pages_markups_none().to_string()
            };
            let mut marks = col().grow(1.0).min_w(0.0).gap(2.0).child(
                text(markups)
                    .font(k.ty.small.features(chrome::TNUM))
                    .color(if r.markup_count > 0 {
                        c.text_base
                    } else {
                        c.text_muted
                    })
                    .wrap_anywhere(),
            );
            if r.size_differs {
                let warn = if k.dark {
                    c.warning.fg
                } else {
                    rune::Color::srgb(0x92400e)
                };
                marks = marks.child(
                    row()
                        .shrink()
                        .px(6.0)
                        .py(1.0)
                        .gap(4.0)
                        .radius(6.0)
                        .fill(c.warning.bg)
                        .border(1.0, c.warning.border)
                        .child(rune::icon(&ic::CIRCLE_EXCLAMATION, 12.0).color(warn))
                        .child(
                            text(t::replace_pages_size_differs())
                                .font(k.ty.small)
                                .color(warn)
                                .wrap_anywhere(),
                        ),
                );
            }
            list = list.child(
                row()
                    .key(format!("rp-row-{i}"))
                    .w_full()
                    .gap(8.0)
                    .px(8.0)
                    .py(4.0)
                    .center_y()
                    .radius(k.radius.sm)
                    .child(
                        text(current)
                            .font(k.ty.ui)
                            .color(c.text_base)
                            .truncate_middle()
                            .grow(1.0)
                            .min_w(0.0)
                            .shrink(),
                    )
                    .child(col().grow(1.0).min_w(0.0).child(pick))
                    .child(marks),
            );
        }
        body = body.child(list.scroll_bar(k));

        if !plan.unmatched_revised.is_empty() {
            body = body.child(
                Checkbox::new(st.append_unmatched)
                    .label(t::replace_pages_append_unmatched(
                        plan.unmatched_revised.len() as u64,
                    ))
                    .wrap_anywhere()
                    .on_toggle(|s: &mut App| {
                        s.edit.rpg.append_unmatched = !s.edit.rpg.append_unmatched;
                        s.mark_dirty();
                    })
                    .build(k)
                    .key("replace-pages-append"),
            );
        }
        body = body.child(
            text(t::replace_pages_summary(
                plan.total_markups_kept as u64,
                plan.matched_count as u64,
                plan.rows.len() as u64,
            ))
            .font(k.ty.small.features(chrome::TNUM))
            .color(c.text_muted)
            .wrap_anywhere()
            .w_full()
            .key("replace-pages-summary"),
        );
        if plan.matched_count == 0 && st.mode == MatchMode::Index {
            body = body.child(
                text(t::replace_pages_no_match_hint())
                    .font(k.ty.small)
                    .color(c.text_muted)
                    .wrap_anywhere()
                    .w_full()
                    .key("replace-pages-no-match"),
            );
        }
        if let Some(e) = st.error.clone() {
            body = body.child(chrome::inline_error("replace-pages-error", e, k).w_full());
        }

        let mut foot = row().w_full().padding(16.0).gap(8.0).justify_end().flex_wrap();
        if plan.matched_count == 0 {
            foot = foot.child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .on_press(close)
                    .build(k)
                    .key("replace-pages-cancel"),
            );
            if st.mode == MatchMode::Label {
                foot = foot.child(
                    Button::new(t::replace_pages_match_index())
                        .variant(ButtonVariant::Submit)
                        .on_press(|s: &mut App| recompute_plan(s, MatchMode::Index))
                        .build(k)
                        .key("replace-pages-use-index"),
                );
            }
        } else {
            foot = foot
                .child(
                    Button::new(t::cancel())
                        .variant(ButtonVariant::Ghost)
                        .on_press(close)
                        .build(k)
                        .key("replace-pages-cancel"),
                )
                .child(
                    Button::new(t::replace_pages_apply(plan.matched_count as u64))
                        .variant(ButtonVariant::Submit)
                        .shortcut("↩")
                        .on_press(apply)
                        .build(k)
                        .key("replace-pages-apply")
                        .default_button(),
                );
        }
        dialog.child(body).actions(foot).build(k, layer);
    }
}
