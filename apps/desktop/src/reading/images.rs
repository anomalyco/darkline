//! Reading mode's pictures, the owner's ask: figures side by side, and a viewer that steps
//! through all of them.
//!
//! A run of figures with no words between them (each with its caption, or one caption under them
//! all) is set as one justified row of tiles, as Google Photos and Flickr set a gallery: each
//! keeps its shape, a row fills the column at about nine lines' height, a last row that would
//! stretch past half again that keeps it. A tile, or any figure, opens the image viewer, the
//! lightbox Apple Books, Kindle, the Wikipedia app and Medium share: the whole window, the picture
//! fitted on a dark ground, its caption and place ("Image 3 of 17 · page 5"), the document's
//! other pictures in reading order a key or a press away (as the Wikipedia app's gallery), zoom
//! and pan (Rune Kit's Preview: a pinch, ⌘+ and ⌘−, a double-click), Save image…, Copy image and
//! Show on page. It opens and closes in one frame; Esc gives focus back to the tile.

use super::{Block, Row};
use crate::app::App;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_export::{FigureRef, Pass};
use reader_i18n::t;
use reader_ops::inspect::{ImageInfo, PixelData};
use rune::{Color, El, FileDialogOptions, Pixels, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, ImageZoom, Kit, Preview};
use rune_theme_opencode::icons as ic;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use rune::time::Instant;
use std::time::Duration;

// ---- Tiles ----

/// A run of figures shown together (`reader_export::figure_runs`), by rows from its first
/// figure's: each figure's and its own caption's, a caption under them all, and whether its tiles
/// start at the right.
#[derive(Clone, Debug, PartialEq)]
pub struct Run {
    pub figures: Vec<(usize, Option<usize>)>,
    pub shared: Option<usize>,
    pub rtl: bool,
}

impl Run {
    /// The run with its first figure at row `n`: its rows in the column.
    pub fn at(&self, n: usize) -> Run {
        Run { figures: self.figures.iter().map(|&(f, c)| (n + f, c.map(|c| n + c))).collect(), shared: self.shared.map(|s| n + s), rtl: self.rtl }
    }
}

/// Where a row stands among figures, set as its window lands (`place_runs`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum At {
    /// The first figure of a run of two or more: the run is drawn here.
    First(Run),
    /// A later figure of a run, or a caption in it: drawn with the first.
    Inside,
    /// Anything else (a page's marker between a run's figures too: it still shows).
    #[default]
    Alone,
}

/// A window's rows (its flow's blocks, in order) placed in its flow's figure runs.
pub fn place_runs(rows: &mut [Row], runs: &[reader_export::FigureRun]) {
    for run in runs {
        let first = run.figures[0].0;
        let members = run.figures.iter().flat_map(|&(f, c)| [Some(f), c]).flatten().chain(run.shared);
        for i in members.filter(|&i| i != first) {
            if let Some(r) = rows.get_mut(i) {
                r.at = At::Inside;
            }
        }
        if let Some(r) = rows.get_mut(first) {
            let off = |i: usize| i - first;
            r.at = At::First(Run { figures: run.figures.iter().map(|&(f, c)| (off(f), c.map(off))).collect(), shared: run.shared.map(off), rtl: run.rtl });
        }
    }
}

fn figure(r: &Row) -> bool {
    matches!(r.block.block, Block::Figure { .. }) && r.block.region.is_some()
}

fn caption(r: &Row) -> bool {
    matches!(r.block.block, Block::Caption(_))
}

fn page(r: &Row) -> bool {
    matches!(r.block.block, Block::Page { .. })
}

/// Which way the document reads around row `i`: the words after it, else before (a figure's own
/// text is its alt, "Figure", whatever the language).
pub fn direction_near(rows: &[Row], i: usize) -> rune::Direction {
    let words = |x: &&Row| !figure(x) && !page(x) && !x.text.trim().is_empty();
    rows[i..].iter().find(words).or_else(|| rows[..i].iter().rev().find(words)).map_or(rune::Direction::Ltr, |x| super::view::direction(&x.text))
}

// ---- The viewer ----

/// The image viewer, over the active tab's reading mode.
#[derive(Default)]
pub struct Viewer {
    pub open: Option<Open>,
    pub zoom: ImageZoom,
    rx: Option<Receiver<Msg>>,
    tx: Option<Sender<Msg>>,
}

/// The picture open.
pub struct Open {
    /// Its place among the document's figures, once they're known.
    pub at: Option<usize>,
    pub fig: FigureRef,
    /// The tile that opened it (focus goes back there).
    pub from: String,
    /// The document reads right to left: the arrows step the other way.
    pub rtl: bool,
    /// Opened from the keyboard: focus goes back to the tile with its ring.
    keys: bool,
    /// What's shown: the column's region at first, then the picture at the screen's scale.
    pub px: Pixels,
    /// Its pixels (RGBA) and size, for Copy image; its size at 100% in points.
    rgba: Option<(Arc<Vec<u8>>, u32, u32)>,
    pub natural: [f32; 2],
    /// Which drawing is wanted (an older one coming in late is dropped).
    want: u64,
    /// A word for a moment: saved, copied, or why not.
    said: Option<(String, Instant)>,
}

enum Msg {
    /// The document's figures (its id), in reading order.
    All(u64, Vec<FigureRef>),
    Drawn { want: u64, rgba: Vec<u8>, w: u32, h: u32, natural: [f32; 2] },
    Said(String),
}

/// The document's file and its password, when the file is the document as shown.
type File = Option<(PathBuf, Option<String>)>;

/// What it was opened from: the tab's document and file, if its file is the document as shown.
fn source(s: &App) -> Option<(Document, File)> {
    let tab = s.tab()?;
    let doc = tab.doc.clone()?;
    // Unsaved edits: the file isn't what's shown, so the region's drawn instead of read from it.
    let file = (!tab.edit.dirty() && tab.path.is_file()).then(|| (tab.path.clone(), crate::edit::document::password(&tab.path)));
    Some((doc, file))
}

/// The one image a figure is, from the document's file (none when it's drawn or several).
fn image_of(file: &File, fig: &FigureRef) -> Option<(ImageInfo, PixelData)> {
    let (path, pw) = file.as_ref()?;
    let bytes = reader_ops::Bytes::open(path).ok()?;
    let insp = reader_ops::inspect::Inspector::open(Arc::new(bytes), pw.as_deref()).ok()?;
    insp.figure_image(fig.page, [fig.rect.x0, fig.rect.y0, fig.rect.x1, fig.rect.y1]).ok().flatten()
}

/// Decoded samples (gray, gray and alpha, RGB, RGBA) as RGBA.
fn rgba(channels: u8, data: &[u8]) -> Vec<u8> {
    let n = channels.max(1) as usize;
    data.chunks_exact(n)
        .flat_map(|p| match n {
            1 => [p[0], p[0], p[0], 255],
            2 => [p[0], p[0], p[0], p[1]],
            3 => [p[0], p[1], p[2], 255],
            _ => [p[0], p[1], p[2], p[3]],
        })
        .collect()
}

fn png(w: u32, h: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().ok()?.write_image_data(rgba).ok()?;
    Some(out)
}

/// The figure's region drawn `scale` times its page size (its longer side 8192 pixels at most).
fn render(doc: &Document, fig: &FigureRef, scale: f32) -> Option<reader_core::Bitmap> {
    let r = fig.rect;
    let scale = scale.min(8192.0 / r.width().max(r.height()).max(1.0)).max(0.5);
    let px = |v: f32| (v * scale).round().max(0.0) as u32;
    let mut req = RenderRequest::page(fig.page, scale).threads(std::thread::available_parallelism().map_or(1, |n| n.get().saturating_sub(1).max(1)) as u16);
    req.region = Some(reader_core::PixelRect { x: px(r.x0), y: px(r.y0), w: px(r.width()).max(1), h: px(r.height()).max(1) });
    doc.render(&req, &CancelToken::new()).ok()
}

fn channel_of(v: &mut Viewer) -> Sender<Msg> {
    if v.tx.is_none() {
        let (tx, rx) = channel();
        v.tx = Some(tx);
        v.rx = Some(rx);
    }
    v.tx.clone().expect("tx")
}

/// Draw the picture open for a `view` (points) at screen `scale`: the image itself, its pixels as
/// decoded, when the figure is one image and they're stored decoded; else its region at the
/// image's own resolution, or twice the fit's (room to zoom in), at the screen's scale.
fn draw(s: &mut App) {
    let Some((doc, file)) = source(s) else { return };
    let (view, scale) = (s.viewport, s.scale.max(1.0));
    let tx = channel_of(&mut s.viewer);
    let Some(o) = s.viewer.open.as_mut() else { return };
    o.want += 1;
    let (want, fig) = (o.want, o.fig.clone());
    let wake = crate::ocr::wake;
    let _ = crate::background::spawn("image-view", move || {
        let r = fig.rect;
        let fit = ((view[0] - 96.0) / r.width().max(1.0)).min((view[1] - 160.0) / r.height().max(1.0)).max(0.1);
        let (rgba_, w, h, natural) = match image_of(&file, &fig) {
            Some((_, PixelData::Raw { width, height, channels, data })) => (rgba(channels, &data), width, height, [width as f32 / scale, height as f32 / scale]),
            single => {
                let own = single.map(|(info, _)| info.width as f32 / r.width().max(1.0));
                let Some(b) = render(&doc, &fig, own.unwrap_or(fit * scale * 2.0).max(fit * scale)) else { return };
                let natural = [b.width as f32 / scale, b.height as f32 / scale];
                (b.data, b.width, b.height, natural)
            }
        };
        let _ = tx.send(Msg::Drawn { want, rgba: rgba_, w, h, natural });
        wake();
    });
}

/// The document's figures, read once on a worker for the counter and the steps.
fn ask_all(s: &mut App) {
    let Some(tab) = s.tab_mut() else { return };
    if tab.reading.figures.is_some() || tab.reading.figures_asked {
        return;
    }
    let Some(doc) = tab.doc.clone() else { return };
    tab.reading.figures_asked = true;
    let pass = tab.reading.pass.clone();
    let tx = channel_of(&mut s.viewer);
    let wake = crate::ocr::wake;
    let _ = crate::background::spawn("figures", move || {
        let cancel = CancelToken::new();
        let Some(pass) = pass.or_else(|| Pass::sample(&doc, &cancel).ok().map(Arc::new)) else { return };
        if let Ok(all) = reader_export::figures(&doc, &pass, &cancel) {
            let _ = tx.send(Msg::All(doc.id(), all));
            wake();
        }
    });
}

/// Its place in the document's list: the same page, the nearest box.
fn place(all: &[FigureRef], fig: &FigureRef) -> Option<usize> {
    let d = |f: &FigureRef| (f.rect.x0 - fig.rect.x0).abs() + (f.rect.y0 - fig.rect.y0).abs();
    all.iter().enumerate().filter(|(_, f)| f.page == fig.page).min_by(|a, b| d(a.1).total_cmp(&d(b.1))).filter(|(_, f)| d(f) < 8.0).map(|(i, _)| i)
}

/// Open the figure of row `key` (a tile's press or Return).
pub fn open(s: &mut App, key: &str, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    let r = &tab.reading;
    let Some(i) = r.rows.iter().position(|x| x.key == key) else { return };
    let row = &r.rows[i];
    let (Block::Figure { alt, .. }, Some((page, rect))) = (&row.block.block, row.block.region) else { return };
    // Its caption: the next one past the figures beside it.
    let cap = r.rows[i + 1..].iter().find(|x| !figure(x)).filter(|x| caption(x)).map(|x| x.text.clone());
    let rtl = direction_near(&r.rows, i) == rune::Direction::Rtl;
    let fig = FigureRef { page, rect, alt: alt.clone(), caption: cap };
    let at = r.figures.as_ref().and_then(|all| place(all, &fig));
    let px = r.regions.get(key).map(|g| g.px.clone()).unwrap_or_default();
    let natural = [rect.width(), rect.height()];
    s.viewer.zoom.reset();
    s.viewer.open = Some(Open { at, fig, from: format!("tile-{key}"), rtl, keys: tx.by_keys(), px, rgba: None, natural, want: 0, said: None });
    // The viewer takes the keyboard at once (it's a modal).
    tx.instant();
    tx.focus_when_shown(rune_kit::image_zoom::KEY, false);
    ask_all(s);
    draw(s);
}

/// Go to figure `to` of the document's list.
fn go(s: &mut App, to: usize) {
    let Some(all) = s.tab().and_then(|t| t.reading.figures.clone()) else { return };
    let Some(fig) = all.get(to).cloned() else { return };
    let Some(o) = s.viewer.open.as_mut() else { return };
    if o.at == Some(to) {
        return;
    }
    // The column's drawing while the screen's comes, if it has this one.
    let key = s.tabs.get(s.active).and_then(|t| t.reading.rows.iter().find(|x| x.block.region.is_some_and(|(p, b)| p == fig.page && (b.x0 - fig.rect.x0).abs() + (b.y0 - fig.rect.y0).abs() < 8.0)).map(|x| x.key.clone()));
    let px = key.as_ref().and_then(|k| s.tabs.get(s.active).and_then(|t| t.reading.regions.get(k)).map(|g| g.px.clone()));
    let o = s.viewer.open.as_mut().expect("open");
    o.at = Some(to);
    o.natural = [fig.rect.width(), fig.rect.height()];
    o.fig = fig;
    o.px = px.unwrap_or_default();
    o.rgba = None;
    if let Some(k) = key {
        o.from = format!("tile-{k}");
    }
    s.viewer.zoom.reset();
    draw(s);
}

/// Steps through the document's pictures in reading order: `by` 1 the next, -1 the one before.
pub fn step(s: &mut App, by: isize) {
    let (Some(o), Some(n)) = (s.viewer.open.as_ref(), s.tab().and_then(|t| t.reading.figures.as_ref()).map(|a| a.len())) else { return };
    let Some(at) = o.at else { return };
    let to = at as isize + by;
    if (0..n as isize).contains(&to) {
        go(s, to as usize);
    }
}

/// ← and →: in reading order, mirrored where the document reads right to left.
pub fn left(s: &mut App) {
    let rtl = s.viewer.open.as_ref().is_some_and(|o| o.rtl);
    step(s, if rtl { 1 } else { -1 });
}

pub fn right(s: &mut App) {
    let rtl = s.viewer.open.as_ref().is_some_and(|o| o.rtl);
    step(s, if rtl { -1 } else { 1 });
}

pub fn first(s: &mut App) {
    go(s, 0);
}

pub fn last(s: &mut App) {
    if let Some(n) = s.tab().and_then(|t| t.reading.figures.as_ref()).map(|a| a.len()) {
        go(s, n.saturating_sub(1));
    }
}

/// Esc or the close button: focus back on the tile of the picture shown (the one that opened it,
/// or the one stepped to when it's in the column), as a pressed screen-reader button gives none.
pub fn close(s: &mut App, tx: &mut Tx) {
    if let Some(o) = s.viewer.open.take() {
        tx.focus(o.from, o.keys);
    }
    tx.instant();
}

pub fn zoom_in(s: &mut App, tx: &mut Tx) {
    s.viewer.zoom.zoom_in(tx);
}

pub fn zoom_out(s: &mut App, tx: &mut Tx) {
    s.viewer.zoom.zoom_out(tx);
}

pub fn fit(s: &mut App, tx: &mut Tx) {
    s.viewer.zoom.fit(tx);
}

/// Show on page: out of the viewer and reading mode, on the figure's page.
pub fn show_on_page(s: &mut App, tx: &mut Tx) {
    let Some(o) = s.viewer.open.take() else { return };
    tx.instant();
    let key = o.from.trim_start_matches("tile-").to_string();
    super::show_on_page(s, &key);
}

fn say(o: &mut Open, words: String) {
    o.said = Some((words, Instant::now()));
}

/// Copy image: the picture as shown, at the screen's scale, as PNG.
pub fn copy(s: &mut App, tx: &mut Tx) {
    let Some(o) = s.viewer.open.as_mut() else { return };
    let Some((data, w, h)) = o.rgba.clone() else { return };
    if let Some(image) = png(w, h, &data).and_then(rune::ClipboardImage::from_png) {
        tx.copy_rich(rune::ClipboardContent::default().with_image(image));
        say(o, t::image_copied().to_string());
    }
}

/// Save image…: the image itself in its own format (JPEG, JPEG 2000) when the figure is one, as
/// PNG when it's stored decoded; else its region as PNG at full resolution (300 dpi).
pub fn save(s: &mut App, tx: &mut Tx) {
    let Some((doc, file)) = source(s) else { return };
    let Some(o) = s.viewer.open.as_ref() else { return };
    let fig = o.fig.clone();
    let n = o.at.map_or(1, |i| i + 1);
    let single = image_of(&file, &fig).map(|(_, px)| px);
    let ext = match &single {
        Some(PixelData::Encoded { ext, .. }) => *ext,
        _ => "png",
    };
    let stem = s.tab().and_then(|t| t.path.file_stem()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let options = FileDialogOptions { title: t::image_save().trim_end_matches('…').trim_end().into(), file_name: Some(format!("{}.{ext}", t::image_file_name(stem, n.to_string()))), ..Default::default() }.filter(ext.to_uppercase(), &[ext]);
    let back = channel_of(&mut s.viewer);
    crate::files::ask_save(tx, options, move |_: &mut App, target, _tx| {
        tracing::debug!("image: save to {}", crate::files::name(&target));
        let _ = crate::background::spawn("save-image", move || {
            let bytes = match single {
                Some(PixelData::Encoded { bytes, .. }) => Some(bytes),
                Some(PixelData::Raw { width, height, channels, data }) => png(width, height, &rgba(channels, &data)),
                None => render(&doc, &fig, 300.0 / 72.0).and_then(|b| png(b.width, b.height, &b.data)),
            };
            let ok = bytes.is_some_and(|b| crate::files::write(&target, &b).map_err(|e| tracing::warn!("image: can't save {}: {e}", crate::files::name(&target))).is_ok());
            tracing::debug!("image: saved {} ({ok})", crate::files::name(&target));
            let _ = back.send(Msg::Said(if ok { t::image_saved() } else { t::image_save_failed() }.to_string()));
            crate::ocr::wake();
        });
    });
}

/// The viewer's messages, and its zoom's glide.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = s.viewer.zoom.poll(tx.clock(), tx);
    let msgs: Vec<Msg> = s.viewer.rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default();
    for m in msgs {
        changed = true;
        match m {
            Msg::All(doc, all) => {
                let all = Arc::new(all);
                for tab in s.tabs.iter_mut().filter(|t| t.doc.as_ref().is_some_and(|d| d.id() == doc)) {
                    tab.reading.figures = Some(all.clone());
                }
                if let Some(o) = s.viewer.open.as_mut().filter(|o| o.at.is_none()) {
                    o.at = place(&all, &o.fig);
                }
            }
            Msg::Drawn { want, rgba, w, h, natural } => {
                if let Some(o) = s.viewer.open.as_mut().filter(|o| o.want == want) {
                    let px = Pixels::new();
                    px.set(w, h, rgba.clone());
                    o.px = px;
                    o.rgba = Some((Arc::new(rgba), w, h));
                    o.natural = natural;
                }
            }
            Msg::Said(words) => {
                if let Some(o) = s.viewer.open.as_mut() {
                    say(o, words);
                }
            }
        }
    }
    if let Some(o) = s.viewer.open.as_mut()
        && let Some((_, at)) = &o.said
    {
        const SAID: Duration = Duration::from_secs(3);
        match SAID.checked_sub(at.elapsed()) {
            Some(left) => tx.wake_after(left),
            None => {
                o.said = None;
                changed = true;
            }
        }
    }
    changed
}

/// The viewer, over everything: Rune Kit's Preview (the picture, zoom and pan, its zoom bar)
/// on a dark ground, with the picture's place and caption above and its steps beside it.
pub fn layer(s: &App, window: Option<[f32; 2]>, insets: rune::ChromeInsets, reduced_motion: bool, layer: &mut Vec<El>) {
    let Some(o) = s.viewer.open.as_ref() else { return };
    // Dark whatever the theme, as every lightbox: the kit's dark controls on it.
    let k: &Kit = crate::chrome::kit(true);
    let window = window.unwrap_or(s.viewport);
    let all = s.tab().and_then(|t| t.reading.figures.clone());
    let n = all.as_ref().map(|a| a.len());
    let place = match (o.at, n) {
        (Some(at), Some(n)) => t::image_position((at + 1).to_string(), n.to_string(), (o.fig.page + 1).to_string()).to_string(),
        _ => t::page_n(o.fig.page + 1).to_string(),
    };
    let words = o.fig.caption.clone().or_else(|| Some(o.fig.alt.clone()).filter(|a| !a.trim().is_empty() && a != "Figure"));
    let name = words.as_ref().map_or(place.clone(), |w| format!("{place}, {w}"));
    let picture = el().key("image-view-picture").pixels(&o.px).fill(Color::WHITE).label(name.clone()).role("img");
    let fg = Color::WHITE.alpha(0.94);
    let dim = Color::WHITE.alpha(0.7);
    let preview = Preview::new(|s: &mut App| &mut s.viewer.zoom, o.natural, picture)
        .on_close(close)
        .icons(&ic::MINUS, &ic::PLUS)
        .labels(t::zoom_out(), t::image_fit(), t::zoom_in(), t::close())
        .build(&s.viewer.zoom, k, window, reduced_motion);
    // Its place and caption, and what can be done with it, across the top.
    let tool = |label: &str, glyph: &'static rune::Icon, keys: String, f: fn(&mut App, &mut Tx)| {
        IconButton::new(glyph).variant(IconButtonVariant::Ghost).label(label.to_string()).help(label.to_string()).shortcut(keys).on_press(f).build(k)
    };
    let said = o.said.as_ref().map(|(w, _)| text(w.clone()).font(k.ty.small).color(dim));
    let top = row()
        .key("image-view-top")
        .pin(Some(0.0), Some(0.0), Some(0.0), None)
        // Clear of the window's own controls (macOS's traffic lights, Windows' caption buttons).
        .pl(16.0f32.max(insets.leading + 8.0))
        .pr(16.0f32.max(insets.trailing + 8.0))
        .py(12.0)
        .gap(12.0)
        .center_y()
        .child(
            col().grow(1.0).shrink().min_w(0.0).gap(2.0)
                .child(text(place).font(k.ty.small_medium).color(fg))
                // The caption in its own direction, as reading mode sets each paragraph's (an
                // English caption in an Arabic window started with its full stop).
                .children(words.map(|w| {
                    let dir = super::view::direction(&w);
                    text(w).font(k.ty.small).color(dim).wrap().max_lines(2).dir(dir)
                }))
                .children(said),
        )
        .child(Button::new(t::reading_show_on_page().to_string()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(show_on_page).build(k))
        .child(tool(t::image_copy(), &ic::COPY, crate::keymap::label("image-copy"), copy))
        .child(tool(t::image_save().trim_end_matches('…').trim_end(), &ic::DOWNLOAD, crate::keymap::label("image-save"), save));
    // The steps at the window's sides: before at the start, after at the end (mirrored right to
    // left), shown only where there's one to go to (DESIGN.md: no greyed-out buttons).
    let (prev, next) = (o.at.is_some_and(|a| a > 0), o.at.zip(n).is_some_and(|(a, n)| a + 1 < n));
    let side = |glyph: &'static rune::Icon, label: String, f: fn(&mut App, &mut Tx), left: bool| {
        IconButton::new(glyph).variant(IconButtonVariant::Ghost).control_size(ControlSize::Large).label(label.clone()).help(label).on_press(f).build(k)
            .pin(if left { Some(8.0) } else { None }, Some(window[1] / 2.0 - 16.0), if left { None } else { Some(8.0) }, None)
    };
    let back = |s: &mut App, _: &mut Tx| step(s, -1);
    let ahead = |s: &mut App, _: &mut Tx| step(s, 1);
    let (l, r) = if o.rtl { ((next, &ic::CHEVRON_LEFT, t::image_next(), ahead as fn(&mut App, &mut Tx)), (prev, &ic::CHEVRON_RIGHT, t::image_previous(), back as fn(&mut App, &mut Tx))) } else { ((prev, &ic::CHEVRON_LEFT, t::image_previous(), back as fn(&mut App, &mut Tx)), (next, &ic::CHEVRON_RIGHT, t::image_next(), ahead as fn(&mut App, &mut Tx))) };
    let root = preview
        .role("dialog")
        .label(name)
        .focus_return(o.from.clone())
        .child(top)
        .children(l.0.then(|| side(l.1, l.2.to_string(), l.3, true)))
        .children(r.0.then(|| side(r.1, r.2.to_string(), r.3, false)));
    layer.push(el().key("image-view").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).fill(Color::BLACK.alpha(0.92)).child(root));
}