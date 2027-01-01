//! Marking up, with no mode to turn on: highlight, underline and strike-through on the selected
//! text (recognised text too); notes, text boxes, drawings (pen, rectangles, ellipses, arrows,
//! lines) and
//! redaction areas on the pages; annotations picked with a click at any time, to move, recolour,
//! retext or delete. They're reader-ops' markup annotations (`edit::annots`), standard PDF
//! annotations every reader shows.
//!
//! What concerns a selection appears beside it: selected text gets a strip of what can be done
//! with it, a picked annotation its Colour, Edit text and Delete. Drawing is the one mode (its pill
//! at the foot of the pages, left with Done or Esc); a text mark asked for with nothing selected
//! stays on, marking each selection, until Esc. The tools are commands in the one table
//! (`menu.rs`), so the toolbar, the menus, the palette and the shortcuts all come here.

use reader_i18n::{Msg, msg, t};
use crate::app::App;
use crate::tab::Tab;
use reader_core::Point;
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::text::{self as page_text, StyledSpan, TextStyle};
use reader_ops::edit::{FontSpec, Op, OpResult, StandardFont};
use reader_ops::pdf::Ref;
use rune::shape::Shape as Drawn;
use rune::{Color, Cursor, Drag, El, Icon, LineCap, Phase, TextEdit, Tx, canvas, el, row, text, text_input};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Placement, Popover, ScrollBar, ScrollBarStyle};
use rune_theme_opencode::icons as ic;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

/// What the pointer is over with nothing armed: an annotation a drag moves, a picked text box's
/// edge (its width, or its height), a picked drawing's handle or a picked text mark's start or
/// end, or nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hover {
    Nothing,
    Movable,
    Edge(Edge),
    Handle(Handle),
}

/// A picked text box's edge a drag moves: its left or right (its width), or, for one whose text
/// fits its rectangle, its foot (its height).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edge {
    Left,
    Right,
    Foot,
}

/// A picked drawing's handles: a rectangle's, an ellipse's or ink's turn, above it, and its
/// outline's corners and sides (-1 left or top, 1 right or foot, 0 neither), which stretch it; a
/// line's or an arrow's start (0) and end (1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    Turn,
    Size([i8; 2]),
    End(usize),
}

impl Handle {
    fn cursor(self, held: bool) -> Cursor {
        match self {
            Handle::Turn if held => Cursor::Grabbing,
            Handle::Turn => Cursor::Grab,
            Handle::Size([0, _]) => Cursor::ResizeNs,
            Handle::Size([_, 0]) => Cursor::ResizeEw,
            Handle::Size([x, y]) if x == y => Cursor::ResizeNwse,
            Handle::Size(_) => Cursor::ResizeNesw,
            Handle::End(_) => Cursor::Crosshair,
        }
    }
}

/// A picked drawing's handle being dragged: which handle, where the press landed (page space),
/// whether it has passed the drag threshold (`sign::DRAG`), and the shape as it goes.
#[derive(Clone, Debug)]
struct Handling {
    handle: Handle,
    from: [f64; 2],
    going: bool,
    shape: Shape,
}

/// A handle's radius, and how far above the picked drawing's outline the turn handle sits, in
/// view points.
const HANDLE: f32 = 4.5;
const TURN_GAP: f32 = 22.0;
/// The least a drawing is stretched down to, in points.
const MIN_SIDE: f64 = 4.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    /// Nothing armed: a press selects text or picks an annotation.
    #[default]
    Select,
    Highlight,
    Underline,
    StrikeOut,
    /// The next click puts a note there.
    Note,
    /// The next click puts a text box there.
    TextBox,
    Ink,
    Rect,
    Ellipse,
    Arrow,
    Line,
    Redact,
    /// Edit: changes what the page itself draws, its text, images and tables (see `elements`).
    Text,
    /// Format painter: copies a text area's font, weight, slant, size and colour onto another text
    /// box or editable line of page text.
    FormatPainter,
    /// Style eyedropper from the Add text / text box menu: samples text on the page for a text box.
    SampleStyle,
}

/// What `Tool::SampleStyle` applies the sampled style to once clicked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum SampleTarget {
    /// Set new text box defaults and arm `Tool::TextBox`.
    #[default]
    NewTextBox,
    /// Restyle the currently open text box being typed in on `tab_id` and keep typing.
    OpenTextBox(u64),
    /// Restyle a picked text box annotation on `(tab_id, page, annot)`.
    Picked(u64, usize, Ref),
}

impl Tool {
    /// A text mark: marks the selection.
    fn marks(self) -> bool {
        matches!(self, Tool::Highlight | Tool::Underline | Tool::StrikeOut)
    }
    /// Drawing, the one mode.
    pub fn draws(self) -> bool {
        matches!(self, Tool::Ink | Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Line)
    }
}

/// The six colours: the theme's light scales, since annotations sit on paper in both modes.
/// Each colour's name (in the current language when asked) and its theme scale.
pub const COLORS: [(Msg, &str); 6] = [(msg::COLOUR_YELLOW, "solaris"), (msg::COLOUR_GREEN, "apple"), (msg::COLOUR_BLUE, "blue"), (msg::COLOUR_PURPLE, "lilac"), (msg::COLOUR_RED, "ember"), (msg::COLOUR_BLACK, "ink")];
const YELLOW: usize = 0;
const BLACK: usize = 5;
/// A rectangle's fills after None (its outline alone): White, to cover what's under it, then the
/// six as its lines take them; `fill` and `fill_name` index them.
pub const FILLS: usize = COLORS.len() + 1;
/// Ink, rectangles, arrows and lines, in points: a new drawing's until another is picked.
const WIDTH: f64 = 2.0;
/// The drawings' widths, in points.
pub const WIDTHS: [f64; 5] = [1.0, 2.0, 3.0, 5.0, 8.0];
/// Highlights are the colour's step 9 at this opacity (as search hits); the rest step 11, opaque.
const HIGHLIGHT_OPACITY: f64 = 0.4;
/// Text boxes' sizes, in points: the size presets, and a new box's until another is picked.
pub const SIZES: [f64; 7] = [8.0, 10.0, 12.0, 14.0, 18.0, 24.0, 36.0];
const BOX_SIZE: f64 = 12.0;
/// How near a picked text box's left or right edge a press takes the edge (its width), in view
/// points.
const EDGE_GRAB: f32 = 5.0;
/// How near a picked text mark's start or end handle a press takes it, in view points: its knob
/// is 10 across, past the line's top or bottom.
const END_GRAB: f32 = 9.0;

/// A picked text mark's start or end being dragged: which annotation it is, the caret its other
/// end stays at, the caret the dragged end began at (returning there leaves the mark untouched),
/// where the press landed, the offset from the press to the handle's line-edge point (so grabbing
/// a knob outside the line doesn't jump to the neighbouring line), whether it has passed
/// `sign::DRAG`, and its lines as they'd be (page space; empty until it moves to another caret).
struct Stretch {
    annot: (usize, Ref),
    anchor: usize,
    start: usize,
    from: [f64; 2],
    grab: [f64; 2],
    going: bool,
    lines: Vec<[f64; 4]>,
}

/// Cached page style spans per `(doc_id, page)` so pointer hover stays instantaneous.
type StyleCache = RefCell<HashMap<(u64, usize), Rc<Vec<StyledSpan>>>>;

pub struct State {
    pub tool: Tool,
    /// The drawing tool Drawing starts with: the last one used.
    pub pen: Tool,
    /// Session colours (indices into COLORS). Notes use Highlight, text boxes use drawing ink.
    pub color: usize,
    underline: usize,
    strike: usize,
    pub ink: usize,
    /// What a new rectangle is filled with (an index into the fills), none for its outline alone.
    pub fill: Option<usize>,
    /// A new drawing's line width (one of `WIDTHS`).
    pub width: f64,
    /// The picked annotation's colours, or the drawing pill's, are showing; and its fills.
    color_open: bool,
    ink_open: bool,
    fill_open: bool,
    /// What's being drawn: its page and its points (page space).
    drawing: Option<(usize, Vec<[f64; 2]>)>,
    /// The picked annotation: its page and object.
    pub picked: Option<(usize, Ref)>,
    /// Everything picked when that's several of a page's annotations, `picked` last. Whatever sets
    /// `picked` to something else ends it (`grouped`).
    group: Vec<Ref>,
    /// What's picked once the press held is let go without a drag (`press_group`).
    on_click: Option<Vec<Ref>>,
    /// The picked annotation being dragged: where the press was and how far it has moved.
    moving: Option<([f64; 2], [f64; 2])>,
    /// A picked text box's edge being dragged: which, and the box's rectangle as it goes.
    sizing: Option<(Edge, [f64; 4])>,
    /// A picked drawing's handle being dragged, and the shape as it goes (page space).
    handling: Option<Handling>,
    /// A drawing just turned, reshaped or moved (`apply_drawn`).
    linger: Option<Linger>,
    /// A picked text mark's start or end being dragged.
    stretch: Option<Stretch>,
    /// A text box being placed: its page, where the press was, and where the pointer is.
    boxing: Option<(usize, [f64; 2], [f64; 2])>,
    /// The size of a new text box (one of `SIZES`), and the size presets are showing.
    pub size: f64,
    pub font: Option<FontSpec>,
    /// Custom RGB colour captured by the style eyedropper (`None` uses the preset `ink` swatch).
    pub sampled_color: Option<[f64; 3]>,
    /// Style loaded into Format painter (`None` while waiting to click source text).
    pub(crate) painter: Option<TextStyle>,
    /// Why the last Format painter click could not apply, shown in [`error_pill`] until dismissed.
    painter_error: Option<String>,
    /// Where `Tool::SampleStyle` applies the sampled style.
    sample_target: SampleTarget,
    /// A style sample into an open text box is still in its pointer press.
    sample_pressed: bool,
    /// Text span under the pointer while Format painter or `Tool::SampleStyle` is active.
    sample_hover: Option<(u64, usize, StyledSpan)>,
    /// Cached page style spans per `(doc_id, page)` so pointer hover stays instantaneous.
    style_cache: StyleCache,
    size_open: bool,
    /// What the pointer is over with nothing armed, for its cursor.
    hover: Hover,
    /// A note or text box was just placed: the rest of its press, to the release, is its own. As
    /// a text selection, its release picked what was under it, nothing after a drag, and let go
    /// of the new one: its editor went unseen and its text was lost (an empty box saved).
    placing: bool,
    /// The picked annotation's text, while its editor is open.
    pub note: TextEdit,
    pub(super) note_open: bool,
    /// The note editor just opened: its field takes the keys on the next poll (`app::poll`).
    pub focus_note: bool,
}

impl State {
    fn color_of(&self, tool: Tool) -> usize {
        match tool {
            Tool::Underline => self.underline,
            Tool::StrikeOut => self.strike,
            _ => self.color,
        }
    }

    pub(super) fn set_color(&mut self, tool: Tool, i: usize) {
        match tool {
            Tool::Underline => self.underline = i,
            Tool::StrikeOut => self.strike = i,
            _ => self.color = i,
        }
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            pen: Tool::Ink,
            color: YELLOW,
            underline: YELLOW,
            strike: YELLOW,
            ink: BLACK,
            fill: None,
            width: WIDTH,
            color_open: false,
            ink_open: false,
            fill_open: false,
            drawing: None,
            picked: None,
            group: Vec::new(),
            on_click: None,
            moving: None,
            sizing: None,
            handling: None,
            linger: None,
            stretch: None,
            boxing: None,
            size: BOX_SIZE,
            font: None,
            sampled_color: None,
            painter: None,
            painter_error: None,
            sample_target: SampleTarget::NewTextBox,
            sample_pressed: false,
            sample_hover: None,
            style_cache: RefCell::new(HashMap::new()),
            size_open: false,
            hover: Hover::Nothing,
            placing: false,
            note: TextEdit::default(),
            note_open: false,
            focus_note: false,
        }
    }
}

/// A drawing just turned, reshaped or moved, drawn as it now is over the page drawn without it
/// where it was, until the page is drawn anew: the old tiles showed it where it was meanwhile,
/// for a frame or more (about half a second in a debug build), after its preview had gone.
struct Linger {
    tab: u64,
    page: usize,
    /// The document the edit made (another edit, or an undo, ends it).
    doc: u64,
    layers: u64,
    z: f32,
    theme: reader_core::PageTheme,
    drawn: Vec<Markup>,
    under: Option<std::rc::Rc<super::text_box::Under>>,
}

/// Colour `i`: a highlight's at the scale's step 9; ink, shapes and stamps a step darker (11),
/// to read as lines on paper, except Yellow, whose 11 is olive: it's the highlight's yellow too,
/// so a colour is one colour whatever draws with it; and Black, whose 11 is a mid grey: its ink
/// is the scale's darkest, 12, as a signature's (`sign::ink_color`).
pub fn color(i: usize, highlight: bool) -> Color {
    let i = i % COLORS.len();
    let step = if highlight || i == YELLOW { 9 } else if i == BLACK { 12 } else { 11 };
    rune_theme_opencode::scale(COLORS[i].1, false, step)
}

fn rgb(c: Color) -> [f64; 3] {
    [c.r as f64, c.g as f64, c.b as f64]
}

/// Fill `i`: White, then the six in their lines' step, so a colour is one colour inside and out.
pub fn fill(i: usize) -> Color {
    if i == 0 { Color::WHITE } else { color(i - 1, false) }
}

/// What a mark in `c` shows once written: `rgb` gives the file `c`'s linear components, which
/// a reader takes as sRGB; so the shape being drawn shows what letting go leaves, no change of
/// colour at the release.
fn as_written(c: Color, theme: reader_core::PageTheme) -> Color {
    if !theme.is_original() {
        let rgba = [c.r, c.g, c.b, c.a].map(|v| (v * 255.0).round() as u8);
        return reader_view_core::tiles::solid_color(Some(theme.ink(rgba, false)));
    }
    let [r, g, b] = [c.r, c.g, c.b].map(rune::color::srgb_decode);
    Color { r, g, b, a: c.a }
}

pub fn fill_name(i: usize) -> &'static str {
    if i == 0 { t::colour_white() } else { COLORS[(i - 1) % COLORS.len()].0.text() }
}

pub use reader_view_core::icons::HIGHLIGHT;
pub use reader_view_core::icons::UNDERLINE;
pub use reader_view_core::icons::STRIKE;
pub use reader_view_core::icons::INK;
static ALIGN_LEFT: Icon = Icon { name: "align-left", view: 16.0, body: r#"<path d="M2.5 2V14" stroke="currentColor"/><rect x="4.5" y="4" width="9" height="3" fill="currentColor"/><rect x="4.5" y="9" width="5" height="3" fill="currentColor"/>"# };
static ALIGN_CENTRE: Icon = Icon { name: "align-centre", view: 16.0, body: r#"<path d="M8 2V14" stroke="currentColor"/><rect x="3" y="4" width="10" height="3" fill="currentColor"/><rect x="5" y="9" width="6" height="3" fill="currentColor"/>"# };
static ALIGN_RIGHT: Icon = Icon { name: "align-right", view: 16.0, body: r#"<path d="M13.5 2V14" stroke="currentColor"/><rect x="2.5" y="4" width="9" height="3" fill="currentColor"/><rect x="6.5" y="9" width="5" height="3" fill="currentColor"/>"# };
static ALIGN_TOP: Icon = Icon { name: "align-top", view: 16.0, body: r#"<path d="M2 2.5H14" stroke="currentColor"/><rect x="4" y="4.5" width="3" height="9" fill="currentColor"/><rect x="9" y="4.5" width="3" height="5" fill="currentColor"/>"# };
static ALIGN_MIDDLE: Icon = Icon { name: "align-middle", view: 16.0, body: r#"<path d="M2 8H14" stroke="currentColor"/><rect x="4" y="3" width="3" height="10" fill="currentColor"/><rect x="9" y="5" width="3" height="6" fill="currentColor"/>"# };
static ALIGN_BOTTOM: Icon = Icon { name: "align-bottom", view: 16.0, body: r#"<path d="M2 13.5H14" stroke="currentColor"/><rect x="4" y="2.5" width="3" height="9" fill="currentColor"/><rect x="9" y="6.5" width="3" height="5" fill="currentColor"/>"# };
static LINE: Icon = Icon { name: "markup-line", view: 16.0, body: r#"<path d="M3.5 12.5L12.5 3.5" stroke="currentColor" stroke-linecap="round"/>"# };
/// Width: three strokes, thin to thick.
static WIDTH_ICON: Icon = Icon { name: "markup-width", view: 16.0, body: r#"<path d="M2.5 3.5H13.5" stroke="currentColor" stroke-width="0.75"/><path d="M2.5 7.5H13.5" stroke="currentColor" stroke-width="1.5"/><path d="M2.5 12H13.5" stroke="currentColor" stroke-width="3"/>"# };
static ELLIPSE: Icon = Icon { name: "markup-ellipse", view: 16.0, body: r#"<ellipse cx="8" cy="8" rx="5.5" ry="4.5" stroke="currentColor"/>"# };
static RECT: Icon = Icon { name: "markup-rect", view: 16.0, body: r#"<rect x="2.5" y="3.5" width="11" height="9" rx="0.5" stroke="currentColor"/>"# };
pub use reader_view_core::icons::REDACT;
pub use reader_view_core::icons::UNDO;
/// Paint roller for Format painter, in the toolbar's 16 pt stroke style.
pub static FORMAT_PAINTER: Icon = Icon {
    name: "format-painter",
    view: 16.0,
    body: r#"<rect x="2.5" y="2.5" width="9.5" height="4" rx="1" fill="none" stroke="currentColor"/><path d="M12 4.5H13.5V8H8V10" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/><rect x="6.75" y="10" width="2.5" height="3.5" rx="0.8" fill="none" stroke="currentColor"/>"#,
};
/// Eyedropper for sampling a font, size and colour directly from existing document text.
pub static EYEDROPPER: Icon = Icon {
    name: "eyedropper",
    view: 16.0,
    body: r#"<path d="M10.3 3.2C11.1 2.4 12.4 2.4 13.2 3.2C14 4 14 5.3 13.2 6.1L11.3 8" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/><path d="M8.3 4.8L11.5 8" fill="none" stroke="currentColor" stroke-linecap="round"/><path d="M9.1 5.6L3.9 10.8L2.5 13.5L5.2 12.1L10.4 6.9" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};


// ---- Commands ----

/// The tool's command (the toolbar, Edit ▸ Mark up, the palette, its shortcut): with text
/// selected a text tool acts on it at once; otherwise the tool is armed, or put down if it was.
pub fn command(s: &mut App, tool: Tool) {
    if tool == Tool::FormatPainter {
        return start_format_painter(s);
    }
    let selected = s.tab().and_then(|t| t.view.selection).is_some_and(|sel| !sel.is_empty());
    if selected {
        match tool {
            Tool::Highlight | Tool::Underline | Tool::StrikeOut => return mark_selection(s, tool),
            Tool::Note => return note_selection(s),
            Tool::Redact => return redact_selection(s),
            Tool::Text => return edit_selection(s),
            _ => {}
        }
    }
    let tool = if tool == Tool::Ink { s.edit.mk.pen } else { tool };
    let same = s.edit.mk.tool == tool || (tool.draws() && s.edit.mk.tool.draws());
    set_tool(s, if same { Tool::Select } else { tool });
}

/// Toggle Format painter on or off. When a text box is open/picked or page text is already
/// selected, its style is captured immediately so the next click applies it; otherwise the next
/// click samples a source text area on the page.
fn start_format_painter(s: &mut App) {
    if s.edit.mk.tool == Tool::FormatPainter {
        set_tool(s, Tool::Select);
        return;
    }
    if !super::forms::leave_focused(s) || !super::text_edit::commit(s) || !super::elements::commit(s) {
        return;
    }
    let initial = if let Some(o) = s.edit.tb.open.as_ref() {
        let font = annots::normalize_text_box_font(o.font.clone());
        let eff = super::text_box::set_size(s.edit.tb.text.text.trim_end(), o.rect, o.size, o.fit, font.as_ref());
        let color = o.color;
        if !super::text_box::commit(s) {
            return;
        }
        Some(style_from_parts(font, eff, color))
    } else if let Some((_, a)) = picked_annot(s)
        && let Some(m) = a.markup
        && let Shape::FreeText { rect, size, font, fit, .. } = m.shape
    {
        let font = annots::normalize_text_box_font(font);
        let eff = super::text_box::set_size(m.contents.as_deref().unwrap_or(""), rect, size, fit, font.as_ref());
        Some(style_from_parts(font, eff, m.color))
    } else if let Some((page, first)) = first_selection_rect(s) {
        let sampled = super::editor(s).and_then(|ed| page_text::sample_style_in_rect(&ed.doc, page, first).ok().flatten()).map(|sp| sp.style);
        clear_selection(s);
        sampled
    } else {
        None
    };
    set_tool(s, Tool::FormatPainter);
    if s.edit.mk.tool == Tool::FormatPainter {
        s.edit.mk.painter = initial;
    }
}

/// Arms `t` (Select puts the tool down): what was picked, typed or open goes with the last one.
pub fn set_tool(s: &mut App, t: Tool) {
    // A cell's text that can't be kept stays open, saying why, and the tool with it.
    if !super::elements::commit(s) {
        return;
    }
    super::tool_palette::cancel_placing(s);
    if t != Tool::Select && super::measure::active(s) {
        super::measure::close(s);
    }
    close_note(s);
    super::text_edit::commit(s);
    super::text_box::commit(s);
    super::elements::reset(s);
    s.edit.pi.picked = None;
    s.edit.te.note = None;
    super::sign::reset(s);
    super::stamping::reset(s);
    s.edit.placement.reset_tool();
    s.edit.mk.tool = t;
    s.edit.mk.picked = None;
    (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
    s.edit.mk.painter = None;
    s.edit.mk.painter_error = None;
    s.edit.mk.sample_target = SampleTarget::NewTextBox;
    s.edit.mk.sample_pressed = false;
    s.edit.mk.sample_hover = None;
    (s.edit.mk.color_open, s.edit.mk.ink_open, s.edit.mk.fill_open, s.edit.mk.size_open) = (false, false, false, false);
    if t.draws() {
        s.edit.mk.pen = t;
    }
    // Picking reads the annotations through the editor (opening it changes nothing).
    if t != Tool::Select {
        let _ = super::editor(s);
    }
    if t == Tool::Text {
        super::text_edit::started(s);
    }
}

/// Whether the font/style eyedropper is currently waiting for a click on the page.
pub fn sampling(s: &App) -> bool {
    s.edit.mk.tool == Tool::SampleStyle
}

/// Cancel style sampling without discarding an open or picked text box that invoked it.
pub fn cancel_sample(s: &mut App) {
    let target = std::mem::take(&mut s.edit.mk.sample_target);
    s.edit.mk.sample_pressed = false;
    s.edit.mk.sample_hover = None;
    s.edit.mk.tool = Tool::Select;
    match target {
        SampleTarget::OpenTextBox(tab_id) if super::text_box::typing(s) && s.tab().is_some_and(|t| t.id == tab_id) => s.edit.tb.focus = true,
        SampleTarget::Picked(tab_id, page, annot) if s.tab().is_some_and(|t| t.id == tab_id) => s.edit.mk.picked = Some((page, annot)),
        _ => {}
    }
}

/// Leaving the active tab (tab switch, new tab, or focusing the other split pane): an open text
/// box kept alive by the style eyedropper (`choosing`) skipped its blur commit, so end sampling
/// and commit it while its own tab is still active.
pub fn leave_tab(s: &mut App) {
    s.edit.mk.sample_pressed = false;
    s.edit.mk.sample_hover = None;
    s.edit.mk.painter_error = None;
    if s.edit.mk.tool == Tool::SampleStyle && matches!(s.edit.mk.sample_target, SampleTarget::OpenTextBox(_)) {
        s.edit.mk.sample_target = SampleTarget::NewTextBox;
        s.edit.mk.tool = Tool::Select;
        let _ = super::text_box::commit(s);
    }
    // `mk.picked` holds a `(page, Ref)` of the outgoing tab only: flush its note bubble against
    // that tab and drop the pick so the incoming tab cannot reuse its object id.
    close_note(s);
    s.edit.mk.picked = None;
}

/// The pointer left the pages: drop any style-eyedropper hover highlight and readout.
pub fn left(s: &mut App) -> bool {
    s.edit.mk.sample_hover.take().is_some()
}

/// Pick a preset drawing/text-box ink swatch, clearing any custom colour captured by the style
/// eyedropper so new text boxes follow the chosen swatch.
pub fn set_ink(s: &mut App, i: usize) {
    s.edit.mk.ink = i;
    s.edit.mk.sampled_color = None;
}

fn start_sample_style(s: &mut App, target: SampleTarget) {
    if !super::forms::leave_focused(s) || !super::elements::commit(s) {
        return;
    }
    let _ = super::editor(s);
    super::tool_palette::cancel_placing(s);
    if super::measure::active(s) {
        super::measure::close(s);
    }
    close_note(s);
    super::text_edit::commit(s);
    super::elements::reset(s);
    clear_selection(s);
    s.edit.pi.picked = None;
    s.edit.te.note = None;
    super::sign::reset(s);
    super::stamping::reset(s);
    s.edit.placement.reset_tool();
    (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
    s.edit.mk.painter = None;
    s.edit.mk.painter_error = None;
    s.edit.mk.sample_pressed = false;
    s.edit.mk.sample_hover = None;
    (s.edit.mk.color_open, s.edit.mk.ink_open, s.edit.mk.fill_open, s.edit.mk.size_open) = (false, false, false, false);
    match target {
        SampleTarget::OpenTextBox(_) => {}
        SampleTarget::Picked(_, page, annot) => {
            super::text_box::commit(s);
            s.edit.mk.picked = Some((page, annot));
        }
        SampleTarget::NewTextBox => {
            super::text_box::commit(s);
            s.edit.mk.picked = None;
        }
    }
    s.edit.mk.sample_target = target;
    s.edit.mk.tool = Tool::SampleStyle;
}

/// Whether a press on the pages goes to a tool (armed, or a signature or stamp waiting to be
/// placed) rather than to links and form fields.
pub fn busy(s: &App) -> bool {
    !(s.edit.mk.tool == Tool::Select || s.edit.mk.tool.marks()) || super::placement::active(s)
}

// ---- Acting ----

fn markup(s: &App, shape: Shape) -> Markup {
    // Drawings, and text boxes (typed as a pen would write), take the drawing colour.
    let lines = matches!(shape, Shape::Ink(_) | Shape::Square(_) | Shape::Circle(_) | Shape::Arrow(..) | Shape::Line { .. });
    let i = if lines || matches!(shape, Shape::FreeText { .. }) {
        s.edit.mk.ink
    } else {
        text_tool(&shape).map_or(s.edit.mk.color, |tool| s.edit.mk.color_of(tool))
    };
    let mut m = mark(shape, i);
    if lines {
        m.width = s.edit.mk.width;
    }
    if filled(&m.shape) {
        m.fill_color = s.edit.mk.fill.map(|f| rgb(fill(f)));
    }
    m
}

/// A new text box's colour: the sampled colour when captured via the style eyedropper, else the
/// drawing colour (`markup`).
pub(super) fn text_box_color(s: &App) -> [f64; 3] {
    s.edit.mk.sampled_color.unwrap_or_else(|| rgb(color(s.edit.mk.ink, false)))
}

fn srgb_color(c: [f64; 3]) -> Color {
    Color {
        r: rune::color::srgb_decode(c[0].clamp(0.0, 1.0) as f32),
        g: rune::color::srgb_decode(c[1].clamp(0.0, 1.0) as f32),
        b: rune::color::srgb_decode(c[2].clamp(0.0, 1.0) as f32),
        a: 1.0,
    }
}

fn nearest_color(now: [f64; 3], light: bool) -> usize {
    let near = |i: usize| {
        let c = rgb(color(i, light));
        (0..3).map(|j| (c[j] - now[j]).abs()).sum::<f64>()
    };
    (0..COLORS.len()).min_by(|a, b| near(*a).total_cmp(&near(*b))).unwrap_or(BLACK)
}

fn style_from_parts(font: Option<FontSpec>, size: f64, color: [f64; 3]) -> TextStyle {
    let (bold, italic) = reader_ops::edit::fonts::font_style(font.as_ref());
    TextStyle { font, size: ((size * 10.0).round() / 10.0).clamp(annots::FIT_MIN, 144.0), color: Some(color.map(|v| v.clamp(0.0, 1.0))), bold, italic }
}

fn format_size(size: f64) -> String {
    if (size - size.round()).abs() < 0.05 { format!("{:.0}", size.round()) } else { format!("{size:.1}") }
}

fn style_summary(style: &TextStyle) -> String {
    t::markup_style_summary(annots::text_box_font_label(style.font.as_ref()), format_size(style.size))
}

/// The colours' English names, as agents give them (`agents::live`), in [`COLORS`]' order.
#[cfg(all(feature = "agents", not(feature = "mas")))]
pub(crate) const COLOR_NAMES: [&str; 6] = ["yellow", "green", "blue", "purple", "red", "black"];

/// A mark in colour `i`, as the markup tools make it (an agent's look the same as the person's).
pub(crate) fn mark(shape: Shape, i: usize) -> Markup {
    let highlight = matches!(shape, Shape::Highlight(_));
    // A note is a filled icon: the lighter step, like a highlight but opaque.
    let c = rgb(color(i, highlight || matches!(shape, Shape::Note(_))));
    let opacity = if highlight { HIGHLIGHT_OPACITY } else { 1.0 };
    Markup { shape, color: c, opacity, width: WIDTH, contents: None, ..Markup::default() }
}

fn add(s: &mut App, page: usize, m: Markup) -> Option<Ref> {
    let (id, date) = annots::stamp();
    match super::apply(s, Op::AddMarkup { page, markup: m, id, date }) {
        Some(OpResult::Annot(r)) => Some(r),
        _ => None,
    }
}

/// The first line rectangle of the selected text (page space), stopping at the first page with one
/// so Select All on a long document does not read every page.
fn first_selection_rect(s: &App) -> Option<(usize, [f64; 4])> {
    let tab = s.tab()?;
    let (doc, sel) = (tab.doc.as_ref()?, tab.view.selection?);
    if sel.is_empty() {
        return None;
    }
    let (a, b) = sel.range();
    for p in a.page..=b.page.min(doc.page_count().saturating_sub(1)) {
        let Ok(tp) = doc.text_page(p) else { continue };
        if let Some(r) = sel.page_range(p, tp.chars.len())
            && let Some(&first) = line_rects(&tp, r).first()
        {
            return Some((p, first));
        }
    }
    None
}

/// The selected text's line rectangles (page space), by page.
fn selection_rects(s: &App) -> Vec<(usize, Vec<[f64; 4]>)> {
    let Some(tab) = s.tab() else { return vec![] };
    let (Some(doc), Some(sel)) = (tab.doc.as_ref(), tab.view.selection) else { return vec![] };
    if sel.is_empty() {
        return vec![];
    }
    let (a, b) = sel.range();
    let mut out = Vec::new();
    for p in a.page..=b.page.min(doc.page_count().saturating_sub(1)) {
        let Ok(tp) = doc.text_page(p) else { continue };
        if let Some(r) = sel.page_range(p, tp.chars.len()) {
            let rects = line_rects(&tp, r);
            if !rects.is_empty() {
                out.push((p, rects));
            }
        }
    }
    out
}

/// Caret range `r`'s line rectangles (page space), as a text mark takes them.
fn line_rects(tp: &reader_core::TextPage, r: std::ops::Range<usize>) -> Vec<[f64; 4]> {
    tp.range_rects(r).iter().filter(|r| r.width() > 0.5).map(|r| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]).collect()
}

/// A text mark's lines.
fn mark_lines(m: &Markup) -> Option<&Vec<[f64; 4]>> {
    match &m.shape {
        Shape::Highlight(rs) | Shape::Underline(rs) | Shape::StrikeOut(rs) | Shape::Squiggly(rs) if !rs.is_empty() => Some(rs),
        _ => None,
    }
}

/// Whether a picked text mark shows and accepts drags on its start and end handles.
fn can_stretch(s: &App) -> bool {
    s.edit.mk.tool == Tool::Select && !busy(s) && !super::measure::active(s) && !super::tool_palette::placing(s)
}

/// Two sets of line rectangles match within PDF coordinate rounding (`real` keeps 3 decimals).
fn same_lines(a: &[[f64; 4]], b: &[[f64; 4]]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (0..4).all(|i| (x[i] - y[i]).abs() < 0.01))
}

/// Whether the text line covering `r` (page space) runs right-to-left.
fn line_rtl(tp: &reader_core::TextPage, r: [f64; 4]) -> bool {
    let mid_y = ((r[1] + r[3]) / 2.0) as f32;
    let (x0, x1) = (r[0] as f32, r[2] as f32);
    tp.lines
        .iter()
        .filter(|l| mid_y >= l.bbox.y0 && mid_y <= l.bbox.y1 && l.bbox.x1 >= x0 && l.bbox.x0 <= x1)
        .min_by(|a, b| ((a.bbox.y0 + a.bbox.y1) * 0.5 - mid_y).abs().total_cmp(&((b.bbox.y0 + b.bbox.y1) * 0.5 - mid_y).abs()))
        .is_some_and(|l| l.rtl)
}

/// Which horizontal edge of `first` and `last` holds a text mark's start and end handles
/// (`true` for the right edge, `false` for the left): reversed on right-to-left lines.
fn mark_sides(s: &App, page: usize, first: [f64; 4], last: [f64; 4]) -> (bool, bool) {
    match s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| d.text_page(page).ok()) {
        Some(tp) => (line_rtl(&tp, first), !line_rtl(&tp, last)),
        None => (false, true),
    }
}

/// The end of the picked text mark on `page` whose handle is under `pt`, with nothing armed: its
/// annotation, lines and which end (false its start, true its end). When a short mark's two
/// handles overlap, the nearer one wins.
fn mark_end(s: &App, page: usize, pt: [f64; 2]) -> Option<(Ref, Vec<[f64; 4]>, bool)> {
    if !can_stretch(s) {
        return None;
    }
    let (_, a) = picked_annot(s).filter(|(p, _)| *p == page)?;
    let rs = mark_lines(a.markup.as_ref()?)?.clone();
    let z = s.tab()?.view.layout.zoom;
    let (grab, pad) = ((END_GRAB / z) as f64, (EDGE_GRAB / z) as f64);
    // Start's knob sits above its line's top; end's sits below its line's bottom.
    let dist = |x: f64, r: [f64; 4], top: bool| {
        let (y0, y1) = if top { (r[1] - grab, r[3] + pad) } else { (r[1] - pad, r[3] + grab) };
        if (pt[0] - x).abs() > grab || pt[1] < y0 || pt[1] > y1 {
            return None;
        }
        let cy = pt[1].clamp(if top { r[1] - grab } else { r[1] }, if top { r[3] } else { r[3] + grab });
        Some((pt[0] - x).hypot(pt[1] - cy))
    };
    let (first, last) = (rs[0], rs[rs.len() - 1]);
    let (start_right, end_right) = mark_sides(s, page, first, last);
    let sx = if start_right { first[2] } else { first[0] };
    let ex = if end_right { last[2] } else { last[0] };
    let end = match (dist(sx, first, true), dist(ex, last, false)) {
        (Some(ds), Some(de)) => de < ds,
        (Some(_), None) => false,
        (None, Some(_)) => true,
        (None, None) => return None,
    };
    Some((a.annot, rs, end))
}

/// The point just inside a line rectangle's left or right edge, at its vertical middle (page space).
fn edge_point(r: [f64; 4], right: bool) -> [f64; 2] {
    let inset = ((r[2] - r[0]) * 0.25).clamp(0.0, 0.1);
    [if right { r[2] - inset } else { r[0] + inset }, (r[1] + r[3]) / 2.0]
}

fn clear_selection(s: &mut App) {
    if let Some(t) = s.tab_mut() {
        t.view.selection = None;
    }
}

/// The selected text, highlighted, underlined or struck through: one annotation per page, one
/// rectangle per line. When the selection lies inside an existing mark of the same kind, that mark
/// is recoloured in place instead of stacking a second annotation on top; a selection extending
/// onto unmarked text adds a new mark.
fn mark_selection(s: &mut App, tool: Tool) {
    let pages = selection_rects(s);
    if !pages.is_empty() {
        let _ = super::editor(s);
    }
    for (p, rects) in pages {
        if let Some((annot, m)) = matching_text_mark(s, p, tool, &rects) {
            recolor_markup(s, p, annot, m, s.edit.mk.color_of(tool));
            continue;
        }
        let shape = match tool {
            Tool::Underline => Shape::Underline(rects),
            Tool::StrikeOut => Shape::StrikeOut(rects),
            _ => Shape::Highlight(rects),
        };
        let m = markup(s, shape);
        add(s, p, m);
    }
    clear_selection(s);
}

/// Add note, with text selected: one highlight that carries the note (as Preview and Edge make
/// it), its bubble open for the words; a selection over pages, one highlight a page,
/// the first carrying it.
fn note_selection(s: &mut App) {
    let mut first = None;
    for (p, rects) in selection_rects(s) {
        let m = markup(s, Shape::Highlight(rects));
        let r = add(s, p, m);
        first = first.or(r.map(|r| (p, r)));
    }
    clear_selection(s);
    if first.is_some() {
        s.edit.mk.picked = first;
        open_note(s);
    }
}

/// Redact, with text selected: its lines marked for redaction.
fn redact_selection(s: &mut App) {
    for (p, rects) in selection_rects(s) {
        for r in rects {
            super::redact::add(s, p, [r[0] - 0.5, r[1] - 0.5, r[2] + 0.5, r[3] + 0.5]);
        }
    }
    clear_selection(s);
}

/// Edit text, with text selected: its first line opens for typing.
fn edit_selection(s: &mut App) {
    let Some((page, rects)) = selection_rects(s).into_iter().next() else { return };
    let r = rects[0];
    set_tool(s, Tool::Text);
    clear_selection(s);
    super::text_edit::press(s, page, [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0], false);
}

/// Edit text at page point `pt` of `page` (the page's right-click menu): the tool on, and the
/// paragraph or line there opened.
pub fn edit_text_at(s: &mut App, page: usize, pt: [f64; 2]) {
    if s.edit.mk.tool != Tool::Text {
        set_tool(s, Tool::Text);
    }
    super::text_edit::press(s, page, pt, false);
}

/// After the text selection's drag (the viewer's): a text mark that's on marks what was selected.
pub fn after_select(s: &mut App, phase: Phase) {
    if phase == Phase::Up && s.edit.mk.tool.marks() {
        let tool = s.edit.mk.tool;
        mark_selection(s, tool);
    }
}

pub(super) fn picked_annot(s: &App) -> Option<(usize, annots::PageAnnot)> {
    let (page, r) = single(s)?;
    let ed = s.tab()?.edit.editor.as_ref()?;
    annots::list(&ed.doc, page).ok()?.into_iter().find(|a| a.annot == r).map(|a| (page, a))
}

// ---- Several picked ----

/// Several annotations are picked: what works on one (handles, colours, its text) is off.
fn grouped(s: &App) -> bool {
    let mk = &s.edit.mk;
    mk.group.len() > 1 && mk.picked.is_some_and(|(_, r)| mk.group.last() == Some(&r))
}

/// The one annotation picked; none while several are.
pub(super) fn single(s: &App) -> Option<(usize, Ref)> {
    s.edit.mk.picked.filter(|_| !grouped(s))
}

/// Annotation `r` of `page` is picked, alone or with others.
pub(super) fn is_picked(s: &App, page: usize, r: Ref) -> bool {
    s.edit.mk.picked.is_some_and(|(p, one)| p == page && (one == r || grouped(s) && s.edit.mk.group.contains(&r)))
}

/// `r` is one of several picked.
pub(super) fn in_group(s: &App, page: usize, r: Ref) -> bool {
    grouped(s) && is_picked(s, page, r)
}

/// The several annotations picked, and their page.
fn group(s: &App) -> Option<(usize, Vec<annots::PageAnnot>)> {
    let (page, _) = s.edit.mk.picked.filter(|_| grouped(s))?;
    let ed = s.tab()?.edit.editor.as_ref()?;
    Some((page, annots::list(&ed.doc, page).ok()?.into_iter().filter(|a| s.edit.mk.group.contains(&a.annot)).collect()))
}

/// Pick exactly `refs` of `page`.
pub(super) fn select(s: &mut App, page: usize, refs: Vec<Ref>) {
    s.edit.mk.picked = refs.last().map(|r| (page, *r));
    s.edit.mk.group = refs;
}

/// A press on annotation `r`: with Shift it joins what's picked on its page, or leaves it when let
/// go there; without, on one of several, it holds them all to drag, and a click picks it alone.
/// False when it's an ordinary press. Text marks don't join: they belong to their text.
pub(super) fn press_group(s: &mut App, page: usize, r: Ref, shift: bool) -> bool {
    if !shift && !in_group(s, page, r) {
        return false;
    }
    close_note(s);
    super::text_box::commit(s);
    let Some(list) = super::editor(s).and_then(|ed| annots::list(&ed.doc, page).ok()) else { return false };
    let moves = |r: Ref| list.iter().any(|a| a.annot == r && a.markup.as_ref().map_or(a.subtype == "Stamp", |m| m.shape.shifted([0.0, 0.0]).is_some()));
    if !moves(r) {
        return false;
    }
    let mut refs = if grouped(s) { s.edit.mk.group.clone() } else { s.edit.mk.picked.map(|p| p.1).into_iter().collect() };
    refs.retain(|&x| is_picked(s, page, x) && moves(x));
    let click = if !shift {
        vec![r]
    } else if refs.contains(&r) {
        refs.iter().copied().filter(|x| *x != r).collect()
    } else {
        refs.push(r);
        refs.clone()
    };
    s.edit.pi.picked = None;
    (s.edit.mk.color_open, s.edit.mk.size_open) = (false, false);
    select(s, page, refs);
    s.edit.mk.on_click = Some(click);
    true
}

/// The press `press_group` took, let go: `off` how far it was dragged, none for a click. False
/// leaves it to the one annotation picked.
fn release_group(s: &mut App, off: Option<[f64; 2]>) -> bool {
    let click = s.edit.mk.on_click.take();
    if let (None, Some(refs), Some((page, _))) = (off, click, s.edit.mk.picked) {
        select(s, page, refs);
        return true;
    }
    move_group(s, off.unwrap_or_default())
}

/// Move the several picked by `off`, as one edit. False when there aren't several.
fn move_group(s: &mut App, off: [f64; 2]) -> bool {
    let Some((page, list)) = group(s) else { return false };
    if off != [0.0, 0.0] {
        let items = list.iter().map(|a| (a.annot, off)).collect();
        shift_annots(s, page, &list, items);
    }
    true
}

/// Move `items`, some of the several picked (`list`), each by its own distance, as one edit.
fn shift_annots(s: &mut App, page: usize, list: &[annots::PageAnnot], items: Vec<(Ref, [f64; 2])>) {
    if items.is_empty() {
        return;
    }
    let under = group_under(s, page, list, s.tab().map_or(1.0, |t| t.view.layout.zoom));
    let by = |r: Ref| items.iter().find(|x| x.0 == r).map_or([0.0, 0.0], |x| x.1);
    let drawn = list.iter().filter_map(|a| a.markup.as_ref().and_then(|m| Some(Markup { shape: m.shape.shifted(by(a.annot))?, ..m.clone() }))).collect();
    apply_lingering(s, page, Op::MoveAnnots { page, items, date: annots::stamp().1 }, drawn, under);
}

/// The page without the drawings among `list` (`preview` draws them where they go).
fn group_under(s: &App, page: usize, list: &[annots::PageAnnot], z: f32) -> Option<Rc<super::text_box::Under>> {
    let drawn: Vec<_> = list.iter().filter(|a| a.markup.as_ref().is_some_and(previewable)).collect();
    let area = drawn.iter().map(|a| a.rect).reduce(|b, r| [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])])?;
    super::text_box::under(s, page, &drawn.iter().map(|a| a.annot).collect::<Vec<_>>(), area, z)
}

/// The several picked annotations' menu: their colour, fill and line width, Align, and Delete.
fn open_group_menu(s: &mut App, at: crate::own_menu::At) {
    use crate::own_menu::{Item, Rows};
    use annots::Align::*;
    let Some((_, list)) = group(s) else { return };
    let marks: Vec<&Markup> = list.iter().filter_map(|a| a.markup.as_ref()).collect();
    let mut rows = Rows::new();
    if let Some(first) = marks.first() {
        let light = marks.iter().all(|m| matches!(m.shape, Shape::Note(_)));
        let now = shared(marks.iter().map(|m| nearest_color(m.color, light)));
        rows = rows.item(colour_item(now, Some(first.color).filter(|c| marks.iter().all(|m| same_color(m.color, *c))), light));
    }
    // Fill only when every one takes it; Colour and Line width go to those that do.
    if marks.len() == list.len() && marks.iter().all(|m| filled(&m.shape)) {
        rows = rows.item(fill_item(shared(marks.iter().map(|m| fill_of(m)))));
    }
    let mut lined = marks.iter().filter(|m| draws_lines(&m.shape)).map(|m| m.width).peekable();
    if lined.peek().is_some() {
        // Different widths: none is checked.
        rows = rows.item(Item::new("widths", t::markup_line_width()).submenu(width_rows(shared(lined).unwrap_or(f64::NAN))));
    }
    let to = [
        ("left", Left, t::at_left(), &ALIGN_LEFT),
        ("right", Right, t::at_right(), &ALIGN_RIGHT),
        ("top", Top, t::at_top(), &ALIGN_TOP),
        ("bottom", Bottom, t::at_bottom(), &ALIGN_BOTTOM),
        ("middle", Middle, t::markup_align_middle(), &ALIGN_MIDDLE),
        ("centre", Center, t::markup_align_centre(), &ALIGN_CENTRE),
    ];
    let edges = to.iter().fold(Rows::new(), |rows, (id, _, label, icon)| rows.item(Item::new(*id, *label).icon(icon))).done();
    let rows = rows.group().item(Item::new("align", t::markup_align()).icon(&ALIGN_LEFT).submenu(edges)).group();
    let rows = rows.item(Item::new("delete", t::pages_delete()).icon(&ic::TRASH).shortcut_of("delete-selected").danger()).done();
    crate::own_menu::open(s, t::markup_align(), rows, at, move |s, picked, _| {
        if picked == "delete" {
            delete_picked(s);
        } else if let Some(x) = to.iter().find(|x| x.0 == picked)
            && let Some((page, list)) = group(s)
        {
            shift_annots(s, page, &list, annots::align(&list, x.1));
        } else {
            pick_style(s, picked);
        }
    });
}

/// What all of `values` are, if they're the same.
fn shared<T: PartialEq>(mut values: impl Iterator<Item = T>) -> Option<T> {
    let first = values.next()?;
    values.all(|v| v == first).then_some(first)
}

/// Change the markup of the several picked, as one undo step. False when there aren't several.
fn edit_group(s: &mut App, change: impl Fn(&mut Markup)) -> bool {
    let Some((page, list)) = group(s) else { return false };
    let date = annots::stamp().1;
    let ops = list
        .into_iter()
        .filter_map(|a| {
            let was = a.markup?;
            let mut markup = was.clone();
            change(&mut markup);
            (markup != was).then(|| Op::EditMarkup { page, annot: a.annot, markup, date: date.clone() })
        })
        .collect();
    super::apply_joined(s, ops);
    true
}

fn is_text_mark(shape: &Shape) -> bool {
    text_tool(shape).is_some() || matches!(shape, Shape::Squiggly(_))
}

/// Whether every rectangle in `inner` lies inside a line rectangle of `outer` within 1.5 pt, so
/// selecting all or part of an existing mark (including one with slightly different quad padding
/// from another reader) matches it, while a selection extending onto unmarked text does not.
fn rects_within(inner: &[[f64; 4]], outer: &[[f64; 4]]) -> bool {
    const TOL: f64 = 1.5;
    !inner.is_empty()
        && inner.iter().all(|r| {
            outer.iter().any(|e| r[0] >= e[0] - TOL && r[1] >= e[1] - TOL && r[2] <= e[2] + TOL && r[3] <= e[3] + TOL)
        })
}

/// Same RGB within `annots::edit`'s 0.002 tolerance, so re-picking a saved mark's own colour does
/// not record a no-op edit or dirty the document.
fn same_color(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|i| (a[i] - b[i]).abs() < 0.002)
}

fn text_tool(shape: &Shape) -> Option<Tool> {
    match shape {
        Shape::Highlight(_) => Some(Tool::Highlight),
        Shape::Underline(_) => Some(Tool::Underline),
        Shape::StrikeOut(_) => Some(Tool::StrikeOut),
        _ => None,
    }
}

fn picked_text_mark(s: &App, tool: Tool) -> Option<(usize, Ref, Markup)> {
    let (page, a) = picked_annot(s)?;
    let m = a.markup?;
    (text_tool(&m.shape) == Some(tool)).then_some((page, a.annot, m))
}

fn matching_text_mark(s: &App, page: usize, tool: Tool, rects: &[[f64; 4]]) -> Option<(Ref, Markup)> {
    let ed = s.tab()?.edit.editor.as_ref()?;
    annots::list(&ed.doc, page).ok()?.into_iter().rev().find_map(|a| {
        let m = a.markup?;
        let existing = match (tool, &m.shape) {
            (Tool::Underline, Shape::Underline(rs))
            | (Tool::StrikeOut, Shape::StrikeOut(rs))
            | (Tool::Highlight, Shape::Highlight(rs)) => rs,
            _ => return None,
        };
        rects_within(rects, existing).then_some((a.annot, m))
    })
}

fn recolor_markup(s: &mut App, page: usize, annot: Ref, mut m: Markup, i: usize) {
    let next = rgb(color(i, matches!(m.shape, Shape::Highlight(_) | Shape::Note(_))));
    if !same_color(m.color, next) {
        m.color = next;
        super::apply(s, Op::EditMarkup { page, annot, markup: m, date: annots::stamp().1 });
    }
}

/// A colour from the strip's swatches: the picked annotation takes it, or the selected text is
/// highlighted in it.
fn pick_color(s: &mut App, i: usize) {
    s.edit.mk.color_open = false;
    if super::text_box::restyle(s, None, Some(rgb(color(i, false))), None) {
        set_ink(s, i);
        return;
    }
    if let Some((_, list)) = group(s) {
        // As for one: a note's colour is the next note's, a text box's the next box's.
        let has = |f: fn(&Shape) -> bool| list.iter().any(|a| a.markup.as_ref().is_some_and(|m| f(&m.shape)));
        if has(|x| matches!(x, Shape::Note(_))) {
            s.edit.mk.color = i;
        }
        if has(|x| matches!(x, Shape::FreeText { .. })) {
            set_ink(s, i);
        }
        edit_group(s, |m| m.color = rgb(color(i, matches!(m.shape, Shape::Note(_)))));
        return;
    }
    if let Some((page, a)) = picked_annot(s)
        && let Some(m) = a.markup
    {
        if let Some(tool) = text_tool(&m.shape) {
            s.edit.mk.set_color(tool, i);
        } else if matches!(m.shape, Shape::Note(_)) {
            s.edit.mk.color = i;
        } else if matches!(m.shape, Shape::FreeText { .. }) {
            set_ink(s, i);
        }
        recolor_markup(s, page, a.annot, m, i);
    } else if s.tab().and_then(|t| t.view.selection).is_some_and(|sel| !sel.is_empty()) {
        s.edit.mk.color = i;
        mark_selection(s, Tool::Highlight);
    }
}

/// A colour from the toolbar's text mark menu: acts on a non-empty text selection first
/// (recolouring an enclosing mark of the same kind in place), else recolours a picked mark of that kind
/// in place (keeping it picked and the active tool unchanged), else arms that tool in
/// the new colour.
pub fn pick_mark_color(s: &mut App, mark: Tool, i: usize) {
    let i = i % COLORS.len();
    s.edit.mk.set_color(mark, i);
    if s.tab().and_then(|t| t.view.selection).is_some_and(|sel| !sel.is_empty()) {
        command(s, mark);
        return;
    }
    if s.edit.mk.picked.is_some() {
        let _ = super::editor(s);
    }
    if let Some((page, annot, m)) = picked_text_mark(s, mark) {
        recolor_markup(s, page, annot, m, i);
        return;
    }
    if s.edit.mk.tool != mark {
        command(s, mark);
    }
}

/// The colour checked in the toolbar's text mark menu: for a non-empty text selection, the
/// enclosing mark's colour when it is on one page and the editor is already open; else the picked
/// text mark's; else the last used.
pub fn mark_color(s: &App, mark: Tool) -> usize {
    if let Some(sel) = s.tab().and_then(|t| t.view.selection).filter(|sel| !sel.is_empty()) {
        // Single-page only so opening the menu with a whole-document selection stays fast.
        let (a, b) = sel.range();
        if a.page == b.page
            && s.tab().and_then(|t| t.edit.editor.as_ref()).is_some()
            && let [(p, rects)] = selection_rects(s).as_slice()
            && let Some((_, m)) = matching_text_mark(s, *p, mark, rects)
        {
            return nearest_color(m.color, matches!(m.shape, Shape::Highlight(_)));
        }
        return s.edit.mk.color_of(mark);
    }
    if let Some((_, _, m)) = picked_text_mark(s, mark) {
        return nearest_color(m.color, matches!(m.shape, Shape::Highlight(_)));
    }
    s.edit.mk.color_of(mark)
}

/// A fill from Draw's pill or a picked rectangle's menu (none: its outline alone): the picked
/// rectangle takes it, in one edit, and new ones after it.
fn pick_fill(s: &mut App, f: Option<usize>) {
    (s.edit.mk.fill, s.edit.mk.fill_open) = (f, false);
    if edit_group(s, |m| if filled(&m.shape) { m.fill_color = f.map(|i| rgb(fill(i))) }) {
        return;
    }
    if let Some((page, a)) = picked_annot(s)
        && let Some(m) = a.markup
        && filled(&m.shape)
    {
        let fill_color = f.map(|i| rgb(fill(i)));
        if fill_color != m.fill_color {
            super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: Markup { fill_color, ..m }, date: annots::stamp().1 });
        }
    }
}

/// A drawing's width (the toolbar's Width or a picked drawing's menu): the picked drawing takes
/// it, and new ones after it.
pub fn pick_width(s: &mut App, w: f64) {
    s.edit.mk.width = w;
    if edit_group(s, |m| if draws_lines(&m.shape) { m.width = w }) {
        return;
    }
    if let Some((page, a)) = picked_annot(s)
        && let Some(m) = a.markup
        && draws_lines(&m.shape)
        && m.width != w
    {
        super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: Markup { width: w, ..m }, date: annots::stamp().1 });
    }
}

/// A drawing with an inside to fill: a rectangle, one turned (a polygon), an ellipse.
fn filled(shape: &Shape) -> bool {
    matches!(shape, Shape::Square(_) | Shape::Polygon(_) | Shape::Circle(_))
}

/// A drawing whose lines have a width to pick.
fn draws_lines(shape: &Shape) -> bool {
    matches!(shape, Shape::Ink(_) | Shape::PressureInk(_) | Shape::Square(_) | Shape::Circle(_) | Shape::Arrow(..) | Shape::Line { .. } | Shape::Polygon(_) | Shape::PolyLine(_))
}

/// The width presets as menu rows, `now`'s checked.
fn width_rows(now: f64) -> Vec<crate::own_menu::Row> {
    use crate::own_menu::{Item, Row};
    WIDTHS.iter().map(|w| Row::Item(Item::new(format!("width-{w}"), format!("{w} pt")).checked((w - now).abs() < 0.01))).collect()
}

/// The toolbar's Width, beside Page Layout while drawing: new drawings' width.
pub fn width_button(s: &App, k: &Kit) -> Option<El> {
    if !s.edit.mk.tool.draws() {
        return None;
    }
    let b = IconButton::new(&WIDTH_ICON).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).help(t::markup_line_width()).expanded(crate::own_menu::open_under(s, "draw-width"));
    Some(b.on_press(|s: &mut App| {
        let rows = width_rows(s.edit.mk.width);
        crate::own_menu::open(s, t::markup_line_width(), rows, crate::own_menu::At::Under("draw-width".into()), |s, picked, _| {
            if let Some(w) = picked.strip_prefix("width-").and_then(|w| w.parse().ok()) {
                s.edit.mk.width = w;
            }
        });
    })
    .build(k)
    .key("draw-width")
    .preserve_focus_on_press(true))
}

/// Shift held while drawing: a line or arrow from `a` turned to the nearest 45°, its length kept;
/// a rectangle or an ellipse made a square or a circle, as wide as the drag's longer side, toward
/// the pointer.
fn snapped(tool: Tool, a: [f64; 2], b: [f64; 2]) -> [f64; 2] {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    match tool {
        Tool::Arrow | Tool::Line => {
            let step = std::f64::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let len = dx.hypot(dy);
            [a[0] + len * angle.cos(), a[1] + len * angle.sin()]
        }
        Tool::Rect | Tool::Ellipse => {
            let side = dx.abs().max(dy.abs());
            [a[0] + side.copysign(dx), a[1] + side.copysign(dy)]
        }
        _ => b,
    }
}

/// The fill `m` has, as near as the fills go.
fn fill_of(m: &Markup) -> Option<usize> {
    let now = m.fill_color?;
    let near = |i: usize| {
        let c = rgb(fill(i));
        (0..3).map(|j| (c[j] - now[j]).abs()).sum::<f64>()
    };
    (0..FILLS).min_by(|a, b| near(*a).total_cmp(&near(*b)))
}

pub(super) fn delete_picked(s: &mut App) {
    s.edit.mk.note_open = false;
    let (h, st) = (s.edit.mk.handling.take(), s.edit.mk.stretch.take());
    if h.is_some() || st.is_some() {
        s.edit.mk.placing = true;
    }
    s.edit.nt.hover = None;
    if let Some((page, list)) = group(s) {
        s.edit.mk.picked = None;
        super::apply(s, Op::DeleteAnnots { items: list.iter().map(|a| (page, a.annot)).collect() });
    } else if let Some((page, r)) = s.edit.mk.picked.take() {
        super::apply(s, Op::DeleteAnnots { items: vec![(page, r)] });
    }
}

/// Discard any open note bubble without saving (e.g. when reloading the document from disk).
pub(super) fn discard_note(s: &mut App) {
    s.edit.mk.note_open = false;
    s.edit.mk.picked = None;
    (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
    s.edit.mk.linger = None;
    s.edit.mk.painter_error = None;
    s.edit.mk.sample_hover = None;
    s.edit.mk.style_cache.borrow_mut().clear();
}

pub(crate) fn dragging(s: &App) -> bool {
    let mk = &s.edit.mk;
    mk.drawing.is_some() || mk.moving.is_some() || mk.sizing.is_some() || mk.handling.is_some() || mk.stretch.is_some() || mk.boxing.is_some()
}

/// A drag scrolls the pages at their edge except when placing a signature or stamp or turning a handle.
pub fn edge_scrolls(s: &App) -> bool {
    !super::placement::active(s) && !s.edit.placement.pressed
        && !matches!(s.edit.mk.handling, Some(Handling { handle: Handle::Turn, .. })) && !super::stamping::turning(s)
}

/// Whether an open note bubble has typed text that differs from its saved contents.
#[cfg(any(test, feature = "fs"))]
pub(super) fn has_uncommitted(s: &App) -> bool {
    if !s.edit.mk.note_open {
        return false;
    }
    let text = s.edit.mk.note.text.trim();
    picked_annot(s).and_then(|(_, a)| a.markup).is_some_and(|m| m.contents.as_deref().unwrap_or("") != text)
}

/// Whether tab `tab_id` has an open note bubble with uncommitted changes.
#[cfg(any(test, feature = "fs"))]
pub(super) fn has_uncommitted_in(s: &App, tab_id: u64) -> bool {
    s.tab().is_some_and(|t| t.id == tab_id) && has_uncommitted(s)
}

/// Close the note editor, keeping its text if it changed.
pub(super) fn close_note(s: &mut App) {
    if !std::mem::take(&mut s.edit.mk.note_open) {
        return;
    }
    let text = s.edit.mk.note.text.trim().to_string();
    let Some((page, a)) = picked_annot(s) else { return };
    let Some(mut m) = a.markup else { return };
    if m.contents.as_deref().unwrap_or("") == text {
        return;
    }
    m.contents = (!text.is_empty()).then_some(text);
    super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: m, date: annots::stamp().1 });
}

/// The picked note's bubble, its words ready to type into (a new note, Edit text).
fn open_note(s: &mut App) {
    open_bubble(s, true);
}

/// The picked note's bubble: its words, edited in place, its colour and Delete (`layers`). A
/// click to read it doesn't take the keys (`focus` false) until the words are clicked.
fn open_bubble(s: &mut App, focus: bool) {
    s.edit.mk.color_open = false;
    let text = picked_annot(s).and_then(|(_, a)| a.markup.and_then(|m| m.contents)).unwrap_or_default();
    s.edit.mk.note = TextEdit::new(text);
    (s.edit.mk.note_open, s.edit.mk.focus_note) = (true, focus);
}

/// The picked annotation is a note, or a markup with words: a click opens its bubble rather
/// than the strip.
fn has_bubble(s: &App) -> bool {
    picked_annot(s).and_then(|(_, a)| a.markup).is_some_and(|m| matches!(m.shape, Shape::Note(_)) || (m.contents.is_some() && !matches!(m.shape, Shape::FreeText { .. })))
}

/// The picked note's or comment's bubble, its words taking the keys (its marker was clicked,
/// or pressed from the keyboard).
pub fn open_picked_bubble(s: &mut App) {
    open_bubble(s, true);
}

/// A note's bubble is open.
pub fn bubble_open(s: &App) -> bool {
    s.edit.mk.note_open
}

/// The bubble closed by a press outside it (or Esc, or Done), its words kept. A press on another
/// note's marker opens that one: one click, as with no bubble up (it only closed this one).
fn close_from(s: &mut App, tx: &mut Tx) {
    let was = super::notes::picked(s);
    close_note(s);
    if let Some(p) = tx.press_point() {
        super::notes::press_at(s, p.window_x, p.window_y, was);
    }
}

/// The bubble closed, its words kept.
pub fn close_bubble(s: &mut App) {
    close_note(s);
}

/// How far the picked annotation has been dragged (page space), while it is.
pub fn moving(s: &App) -> Option<[f64; 2]> {
    s.edit.mk.moving.map(|(_, o)| o)
}

/// The picked note dragged by its marker, which takes its own press (a focusable button):
/// `off` its travel in page space. Let go after a drag it moves; after a click its bubble
/// opens, its words taking the keys.
pub fn note_drag(s: &mut App, phase: Phase, off: [f64; 2]) {
    match phase {
        Phase::Down => {
            s.edit.mk.color_open = false;
            s.edit.mk.moving = Some(([0.0, 0.0], [0.0, 0.0]));
        }
        Phase::Move => {
            if let Some((from, _)) = s.edit.mk.moving {
                s.edit.mk.moving = Some((from, off));
            }
        }
        Phase::Up => {
            let Some((_, off)) = s.edit.mk.moving.take() else { return };
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            // A drag's distance on screen, not a click's jitter (`sign::DRAG`).
            let moved = off[0].hypot(off[1]) * z as f64 >= super::sign::DRAG;
            if release_group(s, moved.then_some(off)) {
                return;
            }
            if moved
                && let Some((page, a)) = picked_annot(s)
                && let Some(m) = a.markup
                && let Some(shape) = m.shape.shifted(off)
            {
                super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 });
            } else if !moved {
                open_bubble(s, true);
            }
        }
    }
}

/// A note put down on `page`: picked, its editor open.
fn place(s: &mut App, page: usize, m: Markup) {
    if let Some(r) = add(s, page, m) {
        s.edit.mk.picked = Some((page, r));
        open_note(s);
    }
}

/// A note with its icon's top left at `at` (page space).
fn place_note(s: &mut App, page: usize, at: [f64; 2]) {
    let m = markup(s, Shape::Note(at));
    place(s, page, m);
}

/// The annotation under a page point, topmost first, from the shown document's own listing:
/// microseconds, no editor (`Document::annot_at`).
/// A note's marker first: it's drawn at one size at any zoom, not over its rectangle.
pub(super) fn hit(s: &App, page: usize, pt: [f64; 2]) -> Option<reader_core::outline::PageAnnot> {
    hit_in(s.tab()?, page, pt)
}

/// `hit` for a tab alone (the image picking's press, which has the tab in hand).
pub(super) fn hit_in(tab: &Tab, page: usize, pt: [f64; 2]) -> Option<reader_core::outline::PageAnnot> {
    let doc = tab.doc.as_ref()?;
    super::notes::under(doc, page, pt, tab.view.layout.zoom).or_else(|| doc.annot_at(page, [pt[0] as f32, pt[1] as f32]))
}

/// The annotation under a page point as the editor's object: the editor is opened for it, as
/// something is there to move, recolour or delete.
fn pick(s: &mut App, page: usize, pt: [f64; 2]) -> Option<Ref> {
    let a = hit(s, page, pt)?;
    annots::at(&super::editor(s)?.doc, page, a.index)
}

/// A click on the pages that selected nothing (the viewer's): an annotation there is picked, so
/// a text mark (which a press leaves to the text selection) is picked by a click; with a text mark
/// tool armed, only a text mark is picked so it can be recoloured or deleted without disarming.
/// True when one was.
pub fn click(s: &mut App, page: usize, pt: [f64; 2]) -> bool {
    let tool = s.edit.mk.tool;
    if tool != Tool::Select && !tool.marks() {
        return false;
    }
    let found = pick(s, page, pt).filter(|&r| {
        tool == Tool::Select
            || s.tab()
                .and_then(|t| t.edit.editor.as_ref())
                .and_then(|ed| annots::list(&ed.doc, page).ok())
                .and_then(|list| list.into_iter().find(|a| a.annot == r))
                .and_then(|a| a.markup)
                .is_some_and(|m| is_text_mark(&m.shape))
    });
    s.edit.mk.picked = found.map(|r| (page, r));
    // Only picked: its comment opens from its marker (or Edit text), not over the lines below
    // when the words were clicked to place the caret or select there.
    found.is_some()
}

fn page_point(s: &App, page: usize, d: &Drag) -> Option<[f64; 2]> {
    let tab = s.tab()?;
    let l = &tab.view.layout;
    let sz = l.sizes.get(page)?;
    let x = ((tab.view.scroll[0] + d.x - l.lefts[page]) / l.zoom).clamp(0.0, sz.w);
    let y = ((tab.view.scroll[1] + d.y - l.tops[page]) / l.zoom).clamp(0.0, sz.h);
    Some([x as f64, y as f64])
}

/// The viewer's drag: drawing, placing notes and text boxes, picking and moving annotations.
/// False leaves it to the text selection (the text marks, and a press off anything movable).
pub fn on_drag(s: &mut App, d: &mut Drag, alt: bool, shift: bool) -> bool {
    if d.phase == Phase::Down {
        s.edit.mk.sample_pressed = false;
    }
    // A signature or stamp goes down on press. Its drag must not select text or follow a link.
    if std::mem::take(&mut s.edit.placement.pressed) && d.phase != Phase::Down {
        s.edit.placement.pressed = d.phase == Phase::Move;
        return true;
    }
    let Some(tab) = s.tab() else {
        if d.phase == Phase::Up {
            (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
        }
        return false;
    };
    if tab.doc.is_none() || tab.view.layout.is_empty() || tab.view.pinch != 1.0 || tab.view.layout.arrange.grid() {
        if d.phase == Phase::Up {
            (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
        }
        return false;
    }
    // The editor opens for a tool, or a press on an annotation (found in the shown document's
    // listing, `hit`): opening it reads the file again, 17–49 ms on a 756- to 1,310-page document,
    // which a press that only selects text shouldn't pay. A save closes it.
    let world = Point::new(tab.view.scroll[0] + d.x, tab.view.scroll[1] + d.y);
    let under = tab.view.layout.page_at_point(world);
    // A press in the gutter owns its whole drag, even if released on the paper.
    if super::placement::active(s) && (d.phase != Phase::Down || !tab.view.layout.page_rect(under).contains(world)) {
        return true;
    }
    if d.phase == Phase::Down && tab.edit.editor.is_none() {
        if !busy(s) && page_point(s, under, d).and_then(|pt| hit(s, under, pt)).is_none() {
            return false;
        }
        if super::editor(s).is_none() {
            return false;
        }
    }
    // The rest of the press that placed a note or text box (`State::placing`).
    if std::mem::take(&mut s.edit.mk.placing) && d.phase != Phase::Down {
        let moving = d.phase == Phase::Move;
        s.edit.mk.placing = moving;
        if !moving {
            s.edit.mk.sample_pressed = false;
        }
        return true;
    }
    let page = match (d.phase, &s.edit.mk.drawing, s.edit.mk.picked) {
        (Phase::Down, _, _) => under,
        (_, Some((p, _)), _) => *p,
        (_, None, Some((p, _))) => p,
        // What the page draws stays on the page it was taken from.
        _ => super::elements::grabbed_page(s).unwrap_or(under),
    };
    let Some(pt) = page_point(s, page, d) else {
        if d.phase == Phase::Up {
            (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
        }
        return false;
    };
    // A note, a stamp or a drawing over what the page draws: the Edit tool gives way to it.
    if d.phase == Phase::Down && !super::placement::active(s) && super::elements::yields(s, page, pt) {
        set_tool(s, Tool::Select);
    }
    let placing = super::placement::active(s);
    // A picked drawing's or text mark's handles sit just outside its box, so a stamp, signature or
    // added image beneath must not steal a press on one (placing a new stamp or signature still
    // goes first).
    let on_handle = d.phase == Phase::Down
        && s.edit.mk.tool == Tool::Select
        && !placing
        && !super::sign::placing(s)
        && !super::stamping::placing(s)
        && (handle_at(s, page, pt).is_some() || mark_end(s, page, pt).is_some());
    if d.phase == Phase::Down {
        // Before the stamps' own press, as one can be among the several picked.
        if s.edit.mk.tool == Tool::Select && !placing && !on_handle
            && let Some(r) = pick(s, page, pt)
            && press_group(s, page, r, shift)
        {
            s.edit.mk.moving = Some((pt, [0.0, 0.0]));
            return true;
        }
        (s.edit.mk.group, s.edit.mk.on_click) = (Vec::new(), None);
    }
    if !on_handle && (super::stamping::on_drag(s, page, pt, d) || super::sign::on_drag(s, page, pt, d) || super::picture::on_drag(s, page, pt, d, shift)) {
        if placing {
            s.edit.placement = Default::default();
            s.edit.placement.pressed = true;
        }
        return true;
    }
    let tool = s.edit.mk.tool;
    match tool {
        Tool::Highlight | Tool::Underline | Tool::StrikeOut => {
            if d.phase == Phase::Down {
                close_note(s);
                s.edit.mk.picked = None;
            }
            false
        }
        Tool::Text => {
            super::elements::on_drag(s, page, pt, d, alt, shift);
            true
        }
        Tool::Select => match d.phase {
            Phase::Down => {
                (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
                close_note(s);
                super::text_box::commit(s);
                (s.edit.mk.color_open, s.edit.mk.size_open) = (false, false);
                // A double-click on a text box types in it, the caret where it was pressed (at an
                // edge too: the first press of it took the edge).
                let hit = pick(s, page, pt).or(s.edit.mk.picked.filter(|_| d.clicks >= 2 && text_box_edge(s, page, pt).is_some()).map(|p| p.1));
                if d.clicks >= 2
                    && let Some(r) = hit
                    && super::text_box::edit(s, page, r, Some(pt))
                {
                    s.edit.mk.sizing = None;
                    return true;
                }
                // A picked drawing's handle: it turns or stretches, or a line's end moves.
                if let Some(h) = handle_at(s, page, pt)
                    && let Some(m) = picked_annot(s).and_then(|(_, a)| a.markup)
                {
                    s.edit.mk.handling = Some(Handling { handle: h, from: pt, going: !matches!(h, Handle::Size(_)), shape: m.shape });
                    return true;
                }
                // A picked text mark's start or end: the other end stays, at the caret just inside
                // it (before its first character, after its last).
                if let Some((annot, rs, end)) = mark_end(s, page, pt)
                    && let Some(tp) = s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| d.text_page(page).ok())
                    && !tp.lines.is_empty()
                {
                    let (first, last) = (rs[0], rs[rs.len() - 1]);
                    let (start_right, end_right) = (line_rtl(&tp, first), !line_rtl(&tp, last));
                    let (sp, ep) = (edge_point(first, start_right), edge_point(last, end_right));
                    let (ap, dp) = if end { (sp, ep) } else { (ep, sp) };
                    let anchor = tp.caret_at(Point::new(ap[0] as f32, ap[1] as f32));
                    let start = tp.caret_at(Point::new(dp[0] as f32, dp[1] as f32));
                    let grab = [dp[0] - pt[0], dp[1] - pt[1]];
                    s.edit.mk.stretch = Some(Stretch { annot: (page, annot), anchor, start, from: pt, grab, going: false, lines: Vec::new() });
                    return true;
                }
                // A picked text box's left or right edge: its width.
                if let Some((p, r, side)) = text_box_edge(s, page, pt) {
                    s.edit.mk.picked = Some((p, r.0));
                    s.edit.mk.sizing = Some((side, r.1));
                    return true;
                }
                s.edit.mk.picked = hit.map(|r| (page, r));
                // What can move is grabbed; a text mark is left to the selection, and a click
                // picks it (`click`).
                let movable = picked_annot(s).is_some_and(|(_, a)| a.markup.is_none_or(|m| m.shape.shifted([0.0, 0.0]).is_some()));
                if movable {
                    s.edit.mk.moving = Some((pt, [0.0, 0.0]));
                } else {
                    s.edit.mk.picked = None;
                }
                movable
            }
            Phase::Move if s.edit.mk.handling.is_some() => {
                let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
                if let (Some(cur), Some((_, a))) = (s.edit.mk.handling.as_ref(), picked_annot(s))
                    && let Some(m) = a.markup.as_ref()
                {
                    let (h, from) = (cur.handle, cur.from);
                    let going = cur.going || super::sign::beyond(from, pt, z);
                    if going
                        && let Some(to) = handled(&a, &m.shape, h, from, pt, shift, turn_below(a.rect, z))
                    {
                        s.edit.mk.handling = Some(Handling { handle: h, from, going, shape: to });
                    }
                }
                true
            }
            Phase::Up if s.edit.mk.handling.is_some() => {
                let shape = s.edit.mk.handling.take().filter(|c| c.going).map(|c| c.shape);
                if !d.cancelled()
                    && let (Some(shape), Some((page, a))) = (shape, picked_annot(s))
                    && let Some(m) = a.markup.clone()
                    && shape != m.shape
                {
                    let mut next = Markup { shape, ..m.clone() };
                    // Keep a measurement's generated /Contents in step with its reshaped label,
                    // while leaving any comment the user edited in place.
                    if let Some(md) = next.measure.clone() {
                        // Match the 1/1000 pt precision written to PDF coordinates so /Contents,
                        // the drawn label and the read-back shape stay equal across later resizes.
                        let r3 = |p: [f64; 2]| p.map(|v| (v * 1000.0).round() / 1000.0);
                        next.shape = match next.shape {
                            Shape::Polygon(pts) => Shape::Polygon(pts.into_iter().map(r3).collect()),
                            Shape::PolyLine(pts) => Shape::PolyLine(pts.into_iter().map(r3).collect()),
                            Shape::Line { from, to, start_end, end_end } => Shape::Line { from: r3(from), to: r3(to), start_end, end_end },
                            Shape::Arrow(a, b) => Shape::Arrow(r3(a), r3(b)),
                            other => other,
                        };
                        let page_scale = s.tab().and_then(|t| t.edit.editor.as_ref()).and_then(|ed| reader_ops::edit::measure::page_scale(&ed.doc, page));
                        let was = reader_ops::edit::measure::label_lines(&m.shape, &md, page_scale.as_ref(), true).join("\n");
                        if m.contents.as_deref() == Some(was.as_str()) {
                            let now = reader_ops::edit::measure::label_lines(&next.shape, &md, page_scale.as_ref(), true);
                            next.contents = (!now.is_empty()).then(|| now.join("\n"));
                        }
                    }
                    apply_drawn(s, page, &a, next);
                }
                true
            }
            Phase::Move if s.edit.mk.stretch.is_some() => {
                let Some((annot, anchor, start, from, grab, going)) = s.edit.mk.stretch.as_ref().map(|st| (st.annot, st.anchor, st.start, st.from, st.grab, st.going)) else { return true };
                if s.edit.mk.picked != Some(annot) {
                    s.edit.mk.stretch = None;
                    return true;
                }
                let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
                if !going {
                    if (pt[0] - from[0]).hypot(pt[1] - from[1]) * (z as f64) < super::sign::DRAG {
                        return true;
                    }
                    if let Some(st) = s.edit.mk.stretch.as_mut() {
                        st.going = true;
                    }
                }
                if let Some(tp) = s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| d.text_page(page).ok()) {
                    let c = tp.caret_at(Point::new((pt[0] + grab[0]) as f32, (pt[1] + grab[1]) as f32));
                    if c == start {
                        if let Some(st) = s.edit.mk.stretch.as_mut() {
                            st.lines.clear();
                        }
                    } else {
                        let rs = line_rects(&tp, anchor.min(c)..anchor.max(c));
                        if !rs.is_empty()
                            && let Some(st) = s.edit.mk.stretch.as_mut()
                        {
                            st.lines = rs;
                        }
                    }
                }
                true
            }
            Phase::Move if s.edit.mk.sizing.is_some() => {
                if let (Some((side, r)), Some((_, a))) = (s.edit.mk.sizing, picked_annot(s)) {
                    // Room for a character across; a line of the least size its text fits at down.
                    let min = a.markup.as_ref().map_or(12.0, |m| if let Shape::FreeText { size, .. } = m.shape { size * 2.0 } else { 12.0 });
                    let r = match side {
                        Edge::Right => [r[0], r[1], pt[0].max(r[0] + min), r[3]],
                        Edge::Left => [pt[0].min(r[2] - min), r[1], r[2], r[3]],
                        Edge::Foot => [r[0], r[1], r[2], pt[1].max(r[1] + annots::FIT_MIN * 1.2 + 4.0)],
                    };
                    s.edit.mk.sizing = Some((side, r));
                }
                true
            }
            Phase::Move => match s.edit.mk.moving {
                Some((from, off)) => {
                    // A click's jitter isn't a move (it moved the box a little and hid its strip
                    // until the release): none until the press goes a drag's distance on screen
                    // (`sign::DRAG`), then it follows.
                    let to = [pt[0] - from[0], pt[1] - from[1]];
                    let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
                    if off != [0.0, 0.0] || to[0].hypot(to[1]) * z as f64 >= super::sign::DRAG {
                        s.edit.mk.moving = Some((from, to));
                    }
                    true
                }
                None => false,
            },
            Phase::Up if s.edit.mk.stretch.is_some() => {
                if let Some(st) = s.edit.mk.stretch.take()
                    && !d.cancelled()
                    && !st.lines.is_empty()
                    && let Some((page, a)) = picked_annot(s)
                    && (page, a.annot) == st.annot
                    && let Some(m) = a.markup
                    && mark_lines(&m).is_some_and(|old| !same_lines(old, &st.lines))
                {
                    let shape = match m.shape {
                        Shape::Underline(_) => Shape::Underline(st.lines),
                        Shape::StrikeOut(_) => Shape::StrikeOut(st.lines),
                        Shape::Squiggly(_) => Shape::Squiggly(st.lines),
                        _ => Shape::Highlight(st.lines),
                    };
                    super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 });
                }
                true
            }
            Phase::Up if s.edit.mk.sizing.is_some() => {
                // The text wraps at the new width; the box is as tall as its lines then, or, one
                // whose text fits it, as it was made, its text set to fit it again.
                if let (Some((_, r)), Some((page, a))) = (s.edit.mk.sizing.take(), picked_annot(s))
                    && let Some(mut m) = a.markup.clone()
                    && let Shape::FreeText { rect, .. } = &mut m.shape
                    && r != *rect
                {
                    *rect = r;
                    reflow_box(s, page, &a, m);
                }
                true
            }
            Phase::Up => match s.edit.mk.moving.take() {
                Some((_, off)) => {
                    let by = if d.cancelled() { Some([0.0, 0.0]) } else { (off != [0.0, 0.0]).then_some(off) };
                    if release_group(s, by) {
                        return true;
                    }
                    // Moved a drag's distance on screen, not a click's jitter (`Phase::Move`).
                    if off != [0.0, 0.0]
                        && let Some((page, a)) = picked_annot(s)
                        && let Some(m) = a.markup.clone()
                        && let Some(shape) = m.shape.shifted(off)
                    {
                        let to = Markup { shape, ..m };
                        if previewable(&to) {
                            apply_drawn(s, page, &a, to);
                        } else {
                            super::text_box::apply_moved(s, page, &a, &to.clone(), Op::EditMarkup { page, annot: a.annot, markup: to, date: annots::stamp().1 });
                        }
                    } else if off == [0.0, 0.0] && has_bubble(s) {
                        // A click on a note's marker: its words, at once, taking the keys.
                        open_bubble(s, true);
                    }
                    true
                }
                None => false,
            },
        },
        Tool::Note => {
            if d.phase == Phase::Down {
                close_note(s);
                s.edit.mk.tool = Tool::Select;
                let h = annots::NOTE / 2.0;
                place_note(s, page, [pt[0] - h, pt[1] - h]);
                s.edit.mk.placing = true;
            }
            true
        }
        // A click puts the caret there, the box growing as it's typed in; a drag across sets the
        // width its text wraps at, and across and down a box of that size its text fits (its
        // outline follows the drag, `overlay`). Typed in place either way (`text_box`).
        Tool::TextBox => {
            match d.phase {
                Phase::Down => {
                    close_note(s);
                    super::text_box::commit(s);
                    s.edit.mk.boxing = Some((page, pt, pt));
                }
                Phase::Move => {
                    if let Some((p, from, _)) = s.edit.mk.boxing
                        && let Some(at) = page_point(s, p, d)
                    {
                        s.edit.mk.boxing = Some((p, from, at));
                    }
                }
                Phase::Up => {
                    // A drag cancelled places nothing; the tool stays on.
                    if let Some((p, from, to)) = s.edit.mk.boxing.take().filter(|_| !d.cancelled()) {
                        s.edit.mk.tool = Tool::Select;
                        let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
                        super::text_box::place(s, p, from, super::text_box::dragged(from, to, s.edit.mk.size, z));
                    }
                }
            }
            true
        }
        Tool::SampleStyle | Tool::FormatPainter => {
            if d.phase == Phase::Down {
                press_style_tool(s, page, pt);
                s.edit.mk.placing = true;
            }
            true
        }
        Tool::Ink | Tool::Rect | Tool::Ellipse | Tool::Arrow | Tool::Line | Tool::Redact => {
            match d.phase {
                Phase::Down => {
                    close_note(s);
                    s.edit.mk.picked = None;
                    (s.edit.mk.ink_open, s.edit.mk.fill_open) = (false, false);
                    s.edit.mk.drawing = Some((page, vec![pt]));
                }
                Phase::Move => {
                    if let Some((_, pts)) = &mut s.edit.mk.drawing {
                        match tool {
                            // A point at least half a point from the last one.
                            Tool::Ink => {
                                if pts.last().is_none_or(|l| (l[0] - pt[0]).abs() + (l[1] - pt[1]).abs() > 0.5) {
                                    pts.push(pt);
                                }
                            }
                            _ => {
                                pts.truncate(1);
                                pts.push(if shift { snapped(tool, pts[0], pt) } else { pt });
                            }
                        }
                    }
                }
                Phase::Up => {
                    if let Some((page, pts)) = s.edit.mk.drawing.take() {
                        let (a, b) = (pts[0], *pts.last().unwrap_or(&pts[0]));
                        let size = (b[0] - a[0]).abs().max((b[1] - a[1]).abs());
                        let r = [a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])];
                        if tool == Tool::Redact {
                            // A drag marks an area; a click on a mark takes it away.
                            if size > 2.0 {
                                super::redact::add(s, page, r);
                            } else {
                                super::redact::remove_at(s, page, a);
                            }
                            return true;
                        }
                        let shape = match tool {
                            Tool::Ink => Some(Shape::Ink(vec![pts])),
                            Tool::Rect if size > 2.0 => Some(Shape::Square(r)),
                            Tool::Ellipse if size > 2.0 && r[2] > r[0] && r[3] > r[1] => Some(Shape::Circle(r)),
                            Tool::Arrow if size > 4.0 => Some(Shape::Arrow(a, b)),
                            Tool::Line if size > 4.0 => Some(Shape::Line { from: a, to: b, start_end: Default::default(), end_end: Default::default() }),
                            _ => None,
                        };
                        // A new drawing stays as drawn until the page shows it (it went for a moment).
                        if let Some(shape) = shape {
                            let m = markup(s, shape);
                            if add(s, page, m.clone()).is_some() {
                                linger(s, page, vec![m], None);
                            }
                        }
                    }
                }
            }
            true
        }
    }
}

/// The pointer over the pages: the placement preview or a crosshair for drawing.
pub fn cursor(s: &App) -> Option<Cursor> {
    if let Some(c) = super::placement::cursor(s).or_else(|| super::stamping::cursor(s)) {
        return Some(c);
    }
    let mk = &s.edit.mk;
    let t = mk.tool;
    if t == Tool::Text {
        return super::elements::cursor(s);
    }
    if matches!(t, Tool::FormatPainter | Tool::SampleStyle) {
        return Some(if mk.sample_hover.is_some() { Cursor::Pointer } else { Cursor::Crosshair });
    }
    if t == Tool::Select && !super::text_box::typing(s) {
        // What's picked, or could be, moves where it's dragged; a text box's edges set its width.
        if mk.stretch.is_some() {
            return Some(Cursor::ResizeEw);
        }
        if let Some((side, _)) = mk.sizing {
            return Some(if side == Edge::Foot { Cursor::ResizeNs } else { Cursor::ResizeEw });
        }
        if let Some(cur) = &mk.handling {
            return Some(cur.handle.cursor(true));
        }
        if mk.moving.is_some() {
            return Some(Cursor::Move);
        }
        return match mk.hover {
            Hover::Edge(Edge::Foot) => Some(Cursor::ResizeNs),
            Hover::Edge(_) => Some(Cursor::ResizeEw),
            Hover::Movable => Some(Cursor::Move),
            Hover::Handle(h) => Some(h.cursor(false)),
            Hover::Nothing => None,
        };
    }
    // Something picked being dragged (a note's marker, a shape): Move.
    if mk.moving.is_some_and(|(_, o)| o != [0.0, 0.0]) {
        return Some(Cursor::Move);
    }
    (!(t == Tool::Select || t.marks())).then_some(Cursor::Crosshair)
}

/// Cached styled spans on `page` for the active document (cleared automatically when `doc.id()`
/// changes after an edit).
fn page_style_spans(s: &App, page: usize) -> Option<Rc<Vec<StyledSpan>>> {
    let tab = s.tab()?;
    let (doc, ed) = (tab.doc.as_ref()?, tab.edit.editor.as_ref()?);
    let key = (doc.id(), page);
    let mut cache = s.edit.mk.style_cache.borrow_mut();
    if let Some(spans) = cache.get(&key) {
        return Some(spans.clone());
    }
    cache.retain(|k, _| k.0 == key.0);
    if cache.len() >= 8 {
        cache.clear();
    }
    let spans = Rc::new(page_text::page_styles(&ed.doc, page).ok()?);
    cache.insert(key, spans.clone());
    Some(spans)
}

fn sample_at(s: &mut App, page: usize, pt: [f64; 2]) -> Option<StyledSpan> {
    let _ = super::editor(s)?;
    let spans = page_style_spans(s, page)?;
    page_text::hit_style(&spans, pt).cloned()
}

enum PaintTarget {
    TextBox(Box<(annots::PageAnnot, Markup)>),
    Run(page_text::Run),
}

/// Target under `pt` for Format painter: exact text box, exact page run, then nearest padded text
/// box and nearest padded page run (so a nearby box's margin never steals a direct hit on a line).
fn paint_target_at(s: &App, page: usize, pt: [f64; 2]) -> Option<PaintTarget> {
    const PAD: f64 = 2.5;
    let inside = |r: &[f64; 4], pad: f64| pt[0] >= r[0] - pad && pt[0] <= r[2] + pad && pt[1] >= r[1] - pad && pt[1] <= r[3] + pad;
    let dist2 = |r: &[f64; 4]| {
        let dx = (r[0] - pt[0]).max(0.0).max(pt[0] - r[2]);
        let dy = (r[1] - pt[1]).max(0.0).max(pt[1] - r[3]);
        dx * dx + dy * dy
    };
    let boxes: Vec<(annots::PageAnnot, Markup, [f64; 4])> = s
        .tab()
        .and_then(|t| t.edit.editor.as_ref())
        .and_then(|ed| annots::list(&ed.doc, page).ok())
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let m = a.markup.clone()?;
            let Shape::FreeText { rect, .. } = m.shape else { return None };
            Some((a, m, rect))
        })
        .collect();
    if let Some((a, m, _)) = boxes.iter().rev().find(|(_, _, r)| inside(r, 0.0)) {
        return Some(PaintTarget::TextBox(Box::new((a.clone(), m.clone()))));
    }
    let runs = super::text_edit::runs(s, page);
    if let Some(r) = runs.iter().rev().find(|r| inside(&r.rect, 0.0)) {
        return Some(PaintTarget::Run(r.clone()));
    }
    if let Some((a, m, _)) = boxes.iter().rev().filter(|(_, _, r)| inside(r, PAD)).min_by(|a, b| dist2(&a.2).total_cmp(&dist2(&b.2))) {
        return Some(PaintTarget::TextBox(Box::new((a.clone(), m.clone()))));
    }
    runs.iter().rev().filter(|r| inside(&r.rect, PAD)).min_by(|a, b| dist2(&a.rect).total_cmp(&dist2(&b.rect))).cloned().map(PaintTarget::Run)
}

fn hover_span_at(s: &App, page: usize, pt: [f64; 2]) -> Option<StyledSpan> {
    let mk = &s.edit.mk;
    if mk.tool == Tool::FormatPainter && mk.painter.is_some() {
        return match paint_target_at(s, page, pt)? {
            PaintTarget::TextBox(tb) => {
                let m = tb.1;
                let Shape::FreeText { rect, size, font, fit, .. } = m.shape else { return None };
                let font = annots::normalize_text_box_font(font);
                let eff = super::text_box::set_size(m.contents.as_deref().unwrap_or(""), rect, size, fit, font.as_ref());
                Some(StyledSpan { rect, style: style_from_parts(font, eff, m.color) })
            }
            PaintTarget::Run(run) if run.visible && run.blocked.is_none() => Some(StyledSpan { rect: run.rect, style: mk.painter.clone()? }),
            PaintTarget::Run(_) => None,
        };
    }
    let spans = page_style_spans(s, page)?;
    page_text::hit_style(&spans, pt).cloned()
}

/// Apply a style captured by the font/style eyedropper to its target (open text box, picked text
/// box, or new text box defaults with `Tool::TextBox` armed).
fn apply_sampled_style(s: &mut App, style: TextStyle) {
    let font = annots::normalize_text_box_font(style.font);
    s.edit.mk.font = font.clone();
    s.edit.mk.size = style.size;
    if let Some(color) = style.color {
        s.edit.mk.sampled_color = Some(color);
        s.edit.mk.ink = nearest_color(color, false);
    }
    let target = std::mem::take(&mut s.edit.mk.sample_target);
    s.edit.mk.sample_hover = None;
    match target {
        SampleTarget::OpenTextBox(tab_id) if super::text_box::typing(s) && s.tab().is_some_and(|t| t.id == tab_id) => {
            s.edit.mk.sample_pressed = true;
            s.edit.mk.tool = Tool::Select;
            let _ = super::text_box::restyle(s, Some(style.size), style.color, Some(font));
        }
        SampleTarget::Picked(tab_id, page, annot) if s.tab().is_some_and(|t| t.id == tab_id) => {
            s.edit.mk.tool = Tool::Select;
            s.edit.mk.picked = Some((page, annot));
            if let Some((p, a)) = picked_annot(s)
                && let Some(m) = a.markup.clone()
            {
                apply_style_to_text_box(s, p, &a, m, &TextStyle { font, ..style });
            }
        }
        _ => {
            s.edit.mk.tool = Tool::TextBox;
        }
    }
}

fn apply_style_to_text_box(s: &mut App, page: usize, a: &annots::PageAnnot, mut m: Markup, style: &TextStyle) -> bool {
    let font = annots::normalize_text_box_font(style.font.clone());
    let Shape::FreeText { size, font: old_font, .. } = &mut m.shape else { return false };
    let same_color = style.color.is_none_or(|c| (0..3).all(|j| (m.color[j] - c[j]).abs() < 0.002));
    let same = same_font(old_font, &font) && (*size - style.size).abs() < 0.05 && same_color;
    if same {
        return false;
    }
    *size = style.size;
    *old_font = font;
    if let Some(c) = style.color {
        m.color = c;
    }
    reflow_box(s, page, a, m);
    s.edit.mk.style_cache.borrow_mut().clear();
    s.edit.mk.sample_hover = None;
    true
}

pub(super) fn press_style_tool(s: &mut App, page: usize, pt: [f64; 2]) {
    match s.edit.mk.tool {
        Tool::SampleStyle => {
            if let Some(span) = sample_at(s, page, pt) {
                apply_sampled_style(s, span.style);
            }
        }
        Tool::FormatPainter => {
            if let Some(style) = s.edit.mk.painter.clone() {
                apply_painter_at(s, page, pt, style);
            } else if let Some(span) = sample_at(s, page, pt) {
                s.edit.mk.painter = Some(span.style);
                s.edit.mk.painter_error = None;
                s.edit.mk.sample_hover = None;
            }
        }
        _ => {}
    }
}

/// Apply Format painter's loaded style to the text box or editable page text run under `pt`.
fn apply_painter_at(s: &mut App, page: usize, pt: [f64; 2], style: TextStyle) {
    s.edit.mk.painter_error = None;
    if super::editor(s).is_none() {
        s.edit.mk.painter_error = s.edit.error.take();
        return;
    }
    match paint_target_at(s, page, pt) {
        Some(PaintTarget::TextBox(tb)) => {
            let (a, m) = *tb;
            let prev = s.edit.error.take();
            let changed = apply_style_to_text_box(s, page, &a, m, &style);
            if let Some(e) = s.edit.error.take() {
                s.edit.mk.painter_error = Some(e);
            } else if !changed {
                s.edit.error = prev;
            }
        }
        Some(PaintTarget::Run(run)) => {
            if let Some(why) = run.blocked {
                s.edit.mk.painter_error = Some(why);
                return;
            }
            let norm_font = annots::normalize_text_box_font(style.font);
            let face = norm_font.clone().unwrap_or(FontSpec::Standard(StandardFont::Helvetica));
            // Skip a no-op paint (e.g. a double-click) so Undo always reverts a real change.
            if (run.size - style.size).abs() < 0.05
                && let Some(cur) = s.tab().and_then(|t| t.edit.editor.as_ref()).and_then(|ed| page_text::run_style(&ed.doc, page, run.index).ok().flatten())
            {
                let same_face = match &face {
                    FontSpec::Standard(sf) => run.font == sf.name(),
                    _ => same_font(&cur.font, &norm_font),
                };
                let same_color = style.color.is_none_or(|c| cur.color.is_some_and(|rc| (0..3).all(|j| (rc[j] - c[j]).abs() < 0.002)));
                if same_face && same_color {
                    return;
                }
            }
            let op = Op::EditText { page, index: run.index, text: run.text, font: Some(face), size: Some(style.size), color: style.color };
            if super::apply(s, op).is_some() {
                s.edit.mk.style_cache.borrow_mut().clear();
                s.edit.mk.sample_hover = None;
            } else {
                s.edit.mk.painter_error = s.edit.error.take();
            }
        }
        None => {}
    }
}

/// The pointer at view point (x, y) of the pages with nothing armed (the viewer's hover): over an
/// annotation a drag moves, or a picked text box's edge. From the shown document's listing
/// (`Document::annot_at`): microseconds, no editor. True when that changed (the cursor with it).
pub fn hover(s: &mut App, x: f32, y: f32) -> bool {
    if matches!(s.edit.mk.tool, Tool::FormatPainter | Tool::SampleStyle) {
        let next = (|| {
            let (tab_id, page, pt) = {
                let tab = s.tab()?;
                if tab.doc.is_none() || tab.view.layout.is_empty() || tab.view.layout.arrange.grid() {
                    return None;
                }
                let page = tab.view.layout.to_page(Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y)).0;
                let l = &tab.view.layout;
                let pt = [((tab.view.scroll[0] + x - l.lefts.get(page)?) / l.zoom) as f64, ((tab.view.scroll[1] + y - l.tops.get(page)?) / l.zoom) as f64];
                (tab.id, page, pt)
            };
            // Open the editor on demand (e.g. after switching to an unedited tab or a file reload)
            // so hover feedback matches what a click samples or paints.
            let _ = super::editor(s)?;
            let span = hover_span_at(s, page, pt)?;
            Some((tab_id, page, span))
        })();
        return std::mem::replace(&mut s.edit.mk.sample_hover, next) != s.edit.mk.sample_hover;
    }
    let mut changed = s.edit.mk.sample_hover.take().is_some();
    let h = (|| {
        let tab = s.tab()?;
        if s.edit.mk.tool != Tool::Select || super::placement::active(s) || tab.doc.is_none() || tab.view.layout.is_empty() || super::text_box::typing(s) {
            return None;
        }
        let page = tab.view.layout.to_page(Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y)).0;
        let l = &tab.view.layout;
        let pt = [((tab.view.scroll[0] + x - l.lefts.get(page)?) / l.zoom) as f64, ((tab.view.scroll[1] + y - l.tops.get(page)?) / l.zoom) as f64];
        if let Some(h) = handle_at(s, page, pt) {
            return Some(Hover::Handle(h));
        }
        if let Some((_, _, side)) = text_box_edge(s, page, pt) {
            return Some(Hover::Edge(side));
        }
        if let Some((_, _, end)) = mark_end(s, page, pt) {
            return Some(Hover::Edge(if end { Edge::Right } else { Edge::Left }));
        }
        hit(s, page, pt).filter(|a| !a.text_mark()).map(|_| Hover::Movable)
    })()
    .unwrap_or(Hover::Nothing);
    changed |= std::mem::replace(&mut s.edit.mk.hover, h) != h;
    changed
}

/// The picked text box's edge under page point `pt` of `page`: its left or right, or the foot
/// of one whose text fits it. The box, its rectangle, which edge.
fn text_box_edge(s: &App, page: usize, pt: [f64; 2]) -> Option<(usize, (Ref, [f64; 4]), Edge)> {
    let (p, a) = picked_annot(s).filter(|(p, _)| *p == page)?;
    let Shape::FreeText { rect, fit, .. } = a.markup?.shape else { return None };
    let grab = (EDGE_GRAB / s.tab()?.view.layout.zoom) as f64;
    if pt[1] < rect[1] - grab || pt[1] > rect[3] + grab || pt[0] < rect[0] - grab || pt[0] > rect[2] + grab {
        return None;
    }
    let side = if (pt[0] - rect[2]).abs() <= grab {
        Edge::Right
    } else if (pt[0] - rect[0]).abs() <= grab {
        Edge::Left
    } else if fit && (pt[1] - rect[3]).abs() <= grab {
        Edge::Foot
    } else {
        return None;
    };
    Some((p, (a.annot, rect), side))
}

/// Whether the turn handle flips below `rect` (when it would sit past the page's top edge).
fn turn_below(rect: [f64; 4], zoom: f32) -> bool {
    let up = ((2.0 + TURN_GAP) / zoom) as f64;
    rect[1] - up < 0.0
}

/// The picked drawing's handles on `page` and where they are (page space): a rectangle's, an
/// ellipse's, a polygon's or ink's turn above its outline's middle (or below at the page's top),
/// and its outline's corners and sides; a line's or an arrow's two ends.
fn handles(s: &App, page: usize) -> Vec<(Handle, [f64; 2])> {
    let Some((_, a)) = picked_annot(s).filter(|(p, _)| *p == page) else { return vec![] };
    let (Some(m), Some(tab)) = (a.markup, s.tab()) else { return vec![] };
    if let Some([a, b]) = m.shape.ends() {
        return vec![(Handle::End(0), a), (Handle::End(1), b)];
    }
    // A count measurement draws only a fixed-size badge at its centre, not its circle.
    if m.measure.as_ref().is_some_and(|md| md.kind == reader_core::measure::MeasureKind::Count) {
        return vec![];
    }
    if !matches!(m.shape, Shape::Ink(_) | Shape::PressureInk(_) | Shape::Square(_) | Shape::Circle(_) | Shape::Polygon(_)) {
        return vec![];
    }
    let z = tab.view.layout.zoom;
    let up = ((2.0 + TURN_GAP) / z) as f64;
    let y = if turn_below(a.rect, z) { a.rect[3] + up } else { a.rect[1] - up };
    let mut hs = vec![(Handle::Turn, [(a.rect[0] + a.rect[2]) / 2.0, y])];
    let Some(b) = m.shape.extent() else { return hs };
    let pad = (2.0 / z) as f64;
    let at = |i: usize, d: i8| match d {
        -1 => a.rect[i] - pad,
        0 => (a.rect[i] + a.rect[i + 2]) / 2.0,
        _ => a.rect[i + 2] + pad,
    };
    // Skip resize handles where they would cover the whole drawing and leave nowhere to drag it
    // (as `sign::grips` does, keyed on the longer side so thin or flat strokes keep theirs).
    let span = [0, 1].map(|i| (a.rect[i + 2] - a.rect[i]) as f32 * z);
    if span[0].max(span[1]) < 16.0 {
        return hs;
    }
    // A side's handle has room between its corners' and leaves some to move the drawing by. A flat
    // one (a level pen stroke) has nothing to stretch across.
    let room = span.map(|s| s >= HANDLE * 8.0);
    let flat = [0, 1].map(|i| b[i + 2] - b[i] < 1.0);
    for d in [[-1, -1], [0, -1], [1, -1], [1, 0], [1, 1], [0, 1], [-1, 1], [-1, 0]] {
        if (0..2).all(|i| if d[i] == 0 { room[i] || flat[i] } else { !flat[i] }) {
            hs.push((Handle::Size(d), [at(0, d[0]), at(1, d[1])]));
        }
    }
    hs
}

/// The picked drawing's handle under page point `pt` of `page`.
fn handle_at(s: &App, page: usize, pt: [f64; 2]) -> Option<Handle> {
    let grab = ((HANDLE + 4.0) / s.tab()?.view.layout.zoom) as f64;
    handles(s, page).into_iter().find(|(_, q)| (q[0] - pt[0]).hypot(q[1] - pt[1]) <= grab).map(|(h, _)| h)
}

/// The picked drawing's shape with handle `h` dragged to page point `pt`: turned about its
/// middle, the handle's way from its resting stalk (to 15° steps with Shift); stretched from the
/// side or corner across (a corner keeping its proportions with Shift); or a line's end moved
/// there (to 45° steps from its other end with Shift, as it's drawn).
fn handled(a: &annots::PageAnnot, shape: &Shape, h: Handle, press: [f64; 2], pt: [f64; 2], shift: bool, below: bool) -> Option<Shape> {
    match h {
        Handle::Turn => {
            let c = [(a.rect[0] + a.rect[2]) / 2.0, (a.rect[1] + a.rect[3]) / 2.0];
            let deg = (pt[1] - c[1]).atan2(pt[0] - c[0]).to_degrees() + if below { -90.0 } else { 90.0 };
            shape.rotated(if shift { (deg / 15.0).round() * 15.0 } else { deg })
        }
        Handle::Size(d) => {
            if !press[0].is_finite() || !press[1].is_finite() || !pt[0].is_finite() || !pt[1].is_finite() {
                return None;
            }
            // Move the held side(s) by pointer travel from the press so grabbing a handle off its
            // centre does not jump, and the line's width stays unstretched. A side already shorter
            // than MIN_SIDE stays at least its own length so shrinking (or Shift) cannot enlarge it.
            let from = shape.extent()?;
            let mut to = from;
            for i in 0..2 {
                let least = MIN_SIDE.min(from[i + 2] - from[i]).max(1e-3);
                let by = pt[i] - press[i];
                match d[i] {
                    -1 => to[i] = (from[i] + by).min(from[i + 2] - least),
                    1 => to[i + 2] = (from[i + 2] + by).max(from[i] + least),
                    _ => {}
                }
            }
            if shift && d[0] != 0 && d[1] != 0 {
                let side = [0, 1].map(|i| from[i + 2] - from[i]);
                if side[0] > 1e-6 && side[1] > 1e-6 {
                    let k = [0, 1].map(|i| (to[i + 2] - to[i]) / side[i]);
                    let k = k[0].max(k[1]);
                    for i in 0..2 {
                        if d[i] < 0 { to[i] = from[i + 2] - side[i] * k } else { to[i + 2] = from[i] + side[i] * k }
                    }
                }
            }
            if !to.iter().all(|v| v.is_finite()) {
                return None;
            }
            shape.fitted(from, to)
        }
        Handle::End(i) => {
            let ends = shape.ends()?;
            let to = if shift { snapped(Tool::Line, ends[1 - i], pt) } else { pt };
            if to == ends[1 - i] {
                return None;
            }
            let [a0, b0] = ends;
            if i == 0 { shape.with_ends(to, b0) } else { shape.with_ends(a0, to) }
        }
    }
}

/// A text box is picked, or the page's text or a table's cell (Return types in it).
pub fn picked_text_box(s: &App) -> bool {
    super::elements::enters(s) || !super::text_box::typing(s) && picked_annot(s).is_some_and(|(_, a)| matches!(a.markup.map(|m| m.shape), Some(Shape::FreeText { .. })))
}

/// Return on what's picked to type in: the caret at its end.
pub fn edit_picked(s: &mut App) {
    if super::elements::enters(s) {
        return super::elements::enter(s, None, false);
    }
    if let Some((page, r)) = s.edit.mk.picked {
        super::text_box::edit(s, page, r, None);
    }
}

/// The text box tool is armed (Return puts a box in the page in view).
pub fn boxing(s: &App) -> bool {
    s.edit.mk.tool == Tool::TextBox && !super::text_box::typing(s)
}

/// Return with the text box tool: a box in the middle of the page in view, typed in.
pub fn place_in_view(s: &mut App) {
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return };
    let page = tab.view.current_page(viewport);
    let Some(sz) = tab.view.layout.sizes.get(page).copied() else { return };
    s.edit.mk.tool = Tool::Select;
    super::text_box::place(s, page, [sz.w as f64 * 0.3, sz.h as f64 * 0.5], None);
}

/// An arrow key on what's picked: moved `d` points (one edit).
pub fn nudge(s: &mut App, d: [f64; 2]) {
    if super::elements::nudgeable(s) {
        super::elements::nudge(s, d);
    } else if move_group(s, d) {
    } else if let Some((page, a)) = picked_annot(s)
        && let Some(m) = a.markup
        && let Some(shape) = m.shape.shifted(d)
    {
        super::apply(s, Op::EditMarkup { page, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 });
    } else {
        // A stamp or signature: its rectangle.
        super::stamping::nudge(s, d[0], d[1]);
    }
}

/// Something that moves is picked (the arrow keys move it): a markup's shape, a stamp, an image,
/// the page's text.
pub fn nudgeable(s: &App) -> bool {
    super::elements::nudgeable(s) || !super::text_box::typing(s) && (grouped(s) || picked_annot(s).is_some_and(|(_, a)| a.markup.is_some_and(|m| m.shape.shifted([0.0, 0.0]).is_some())) || super::stamping::picked_movable(s))
}

/// The colours, the ink or the note editor is open (each a popover with its own Esc).
pub fn popover_open(s: &App) -> bool {
    let mk = &s.edit.mk;
    mk.color_open || mk.ink_open || mk.fill_open || mk.note_open || mk.size_open || super::measure::popover_open(s)
}

/// An annotation, an image, or the page's text or a table's cell is picked on the page.
pub fn picked(s: &App) -> bool {
    super::elements::picked(s) || s.edit.mk.picked.is_some() || super::picture::current(s).is_some()
}

/// Esc on what's picked: let go of it.
pub fn let_go(s: &mut App) {
    // If a drag is still held when `let_go` runs directly (Rune's Esc cancels a held drag first),
    // swallow the rest of the press so its release does not act as a click in the viewer.
    let (h, st) = (s.edit.mk.handling.take(), s.edit.mk.stretch.take());
    if h.is_some() || st.is_some() {
        s.edit.mk.placing = true;
    }
    super::elements::deselect(s);
    if !super::picture::reset(s) {
        s.edit.mk.picked = None;
    }
}

/// ⌫ on what's picked: the page's text or a cell's, the image, else the annotation.
pub fn delete_selected(s: &mut App) {
    if !super::elements::delete(s) && !super::picture::delete(s) {
        delete_picked(s);
    }
}

/// A tool other than Select is armed (Esc puts it down, leaving Drawing or a text mark).
pub fn armed(s: &App) -> bool {
    (s.edit.mk.tool != Tool::Select && s.tab().is_some_and(|t| t.doc.is_some())) || super::measure::active(s)
}

/// Redaction is the tool (⌫ takes back its last mark).
pub fn redacting(s: &App) -> bool {
    s.edit.mk.tool == Tool::Redact
}

// ---- Where the action happens ----

/// A strip's button: its icon and words, or in the danger colour.
pub fn strip_button(k: &Kit, glyph: Option<&'static Icon>, label: &str, danger: bool) -> Button {
    let b = Button::new(label.to_string()).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Large);
    let b = match glyph {
        Some(g) => b.icon(g),
        None => b,
    };
    if danger {
        let ink = k.c.danger.fg;
        b.skin_with(move |skin| skin.ink(ink).icon(ink))
    } else {
        b
    }
}

/// A strip of buttons floating over the pages, raised as a popover is.
pub fn strip(key: &str, k: &Kit, items: Vec<El>) -> El {
    let r = row().key(key.to_string()).min_h(36.0).padding(4.0).gaps(4.0, 2.0).center_y().flex_wrap().shrink().min_w(0.0).radius(18.0).fill(k.c.bg_base).border(1.0, k.c.border_base).hit().children(items);
    k.elevate(r, &k.elevation.floating)
}

pub fn strip_rule(k: &Kit) -> El {
    el().w(1.0).h(16.0).mx(4.0).fill(k.c.border_muted)
}



/// The colours' popover over a strip's Colour (`ink`: the drawing pill's).
fn colours(s: &App, k: &Kit, ink: bool) -> Popover {
    let (i, light) = strip_color(s, ink);
    let (open, key) = if ink { (s.edit.mk.ink_open, "pill-colours") } else { (s.edit.mk.color_open, "strip-colours") };
    let trigger = strip_button(k, None, t::colour(), false)
        .label_with(move |font, ink_| row().gap(6.0).center_y().child(swatch(color(i, light), 14.0, crate::chrome::kit(false))).child(text(t::colour()).font(font).color(ink_)))
        .on_press(move |s: &mut App| {
            let mk = &mut s.edit.mk;
            if ink { mk.ink_open = !mk.ink_open } else { mk.color_open = !mk.color_open }
        })
        .build(k)
        .key(format!("{key}-button"))
        .preserve_focus_on_press(true);
    let placement = if ink { Placement::Top } else { Placement::BottomStart };
    // Closed with the box being typed in, its field takes the keys again.
    Popover::new(key).label(t::colour()).trigger(trigger).open(open).placement(placement).on_close(move |s: &mut App| {
        if ink {
            s.edit.mk.ink_open = false
        } else {
            s.edit.mk.color_open = false;
            s.edit.tb.focus |= super::text_box::typing(s);
        }
    })
}

/// Draw's Fill over its pill, with Rectangle: none (the outline alone) or a colour inside.
fn fills(s: &App, k: &Kit) -> Popover {
    let now = s.edit.mk.fill;
    let trigger = strip_button(k, None, t::markup_fill(), false)
        .label_with(move |font, ink| row().gap(6.0).center_y().child(fill_swatch(now, 14.0, crate::chrome::kit(false))).child(text(t::markup_fill()).font(font).color(ink)))
        .on_press(|s: &mut App| s.edit.mk.fill_open = !s.edit.mk.fill_open)
        .build(k)
        .key("pill-fills-button")
        .preserve_focus_on_press(true);
    Popover::new("pill-fills").label(t::markup_fill()).trigger(trigger).open(s.edit.mk.fill_open).placement(Placement::Top).on_close(|s: &mut App| s.edit.mk.fill_open = false)
}

/// The colours, the sizes, the menu or the style eyedropper of a text box being typed in are open
/// (its field gives them the keys and stays open).
pub fn choosing(s: &App) -> bool {
    s.edit.mk.color_open
        || s.edit.mk.size_open
        || (super::text_box::typing(s)
            && (s.own_menu.is_some()
                || (s.edit.mk.tool == Tool::SampleStyle && matches!(s.edit.mk.sample_target, SampleTarget::OpenTextBox(_)))))
}

/// Whether the style eyedropper is sampling into an open text box on `tab_id`: pressing on that
/// tab's pages must preserve the text field's focus so the queued blur does not commit the box
/// right after `apply_sampled_style` exits `Tool::SampleStyle`.
pub fn sampling_open_text_box(s: &App, tab_id: u64) -> bool {
    super::text_box::typing(s)
        && ((s.edit.mk.tool == Tool::SampleStyle && s.edit.mk.sample_target == SampleTarget::OpenTextBox(tab_id))
            || (s.edit.mk.sample_pressed && super::text_box::open_tab(s) == Some(tab_id)))
}

/// Rewrap after a width, size or family change. A box drawn to fit keeps its height; a single-click
/// non-wrapping box expands or contracts its width cleanly when its font or size changes.
fn reflow_box(s: &mut App, page: usize, a: &annots::PageAnnot, mut m: Markup) {
    let Shape::FreeText { rect, size, fit, font, .. } = &mut m.shape else { return };
    let text = m.contents.as_deref().unwrap_or_default();
    let old_unwrapped = if let Some(Markup { shape: Shape::FreeText { rect: old_rect, size: old_size, fit: old_fit, font: old_font, .. }, .. }) = &a.markup {
        let width_unchanged = ((old_rect[2] - old_rect[0]) - (rect[2] - rect[0])).abs() < 0.01;
        !*fit
            && !old_fit
            && width_unchanged
            && annots::text_box_preview_with_font(text, *old_rect, *old_size, old_font.as_ref())
                .ok()
                .is_some_and(|p| p.lines.len() == text.split('\n').count())
    } else {
        false
    };
    let page_w = s.tab().and_then(|t| t.view.layout.sizes.get(page)).map_or(612.0, |z| z.w as f64);
    let measure_rect = if old_unwrapped { [rect[0], rect[1], (page_w - 8.0).max(rect[0] + *size * 2.0), rect[3]] } else { *rect };
    let set = super::text_box::set_size(text, measure_rect, *size, *fit, font.as_ref());
    match annots::text_box_preview_with_font(text, measure_rect, set, font.as_ref()) {
        Ok(p) => {
            if !*fit {
                if old_unwrapped {
                    let max_w = (page_w - 8.0 - rect[0]).max(*size);
                    rect[2] = rect[0] + (p.width + 1.0).ceil().max(*size).min(max_w);
                }
                rect[3] = rect[1] + p.height;
            }
            let op = Op::EditMarkup { page, annot: a.annot, markup: m.clone(), date: annots::stamp().1 };
            super::text_box::apply_moved(s, page, a, &m, op);
        }
        Err(e) => s.edit.error = Some(e.to_string()),
    }
}

pub(super) fn pick_size(s: &mut App, v: f64) {
    (s.edit.mk.size, s.edit.mk.size_open) = (v, false);
    if super::text_box::restyle(s, Some(v), None, None) {
        return;
    }
    if let Some((page, a)) = picked_annot(s)
        && let Some(mut m) = a.markup.clone()
        && let Shape::FreeText { size, .. } = &mut m.shape
        && *size != v
    {
        *size = v;
        reflow_box(s, page, &a, m);
    }
}

pub fn pick_font(s: &mut App, font: Option<FontSpec>) {
    let font = annots::normalize_text_box_font(font);
    s.edit.mk.font = font.clone();
    if super::text_box::restyle(s, None, None, Some(font.clone())) {
        return;
    }
    if let Some((page, a)) = picked_annot(s)
        && let Some(mut m) = a.markup.clone()
        && let Shape::FreeText { font: old, .. } = &mut m.shape
        && !same_font(old, &font)
    {
        *old = font;
        reflow_box(s, page, &a, m);
    }
}

fn same_font(a: &Option<FontSpec>, b: &Option<FontSpec>) -> bool {
    match (a, b) {
        (Some(FontSpec::System(a)), Some(FontSpec::System(b))) => a.eq_ignore_ascii_case(b),
        _ => a == b,
    }
}

fn font_submenu(s: &App, page: Option<usize>, current: &Option<FontSpec>) -> (Vec<crate::own_menu::Row>, Vec<Option<FontSpec>>) {
    use crate::own_menu::{Item, Rows};
    let mut fonts = page.and_then(|p| s.tab()?.edit.editor.as_ref().map(|ed| annots::page_font_families(&ed.doc, p))).unwrap_or_default();
    let on_page = fonts.len();
    for font in annots::common_text_box_fonts().into_iter().chain([current.clone()]) {
        if !fonts.iter().any(|other| same_font(other, &font)) {
            fonts.push(font);
        }
    }
    let mut rows = Rows::new().item(Item::new("font-sample-style", t::markup_sample_style()).icon(&EYEDROPPER)).group();
    for (i, font) in fonts.iter().enumerate() {
        if i == on_page && on_page > 0 {
            rows = rows.group();
        }
        rows = rows.item(Item::new(format!("font-{i}"), annots::text_box_font_label(font.as_ref())).checked(same_font(font, current)));
    }
    (rows.done(), fonts)
}

/// The Fill submenu, `now`'s checked (none when several picked differ).
fn fill_item(now: Option<Option<usize>>) -> crate::own_menu::Item {
    use crate::own_menu::{Item, Row};
    // None's swatch is an empty ring (White's is filled), so the words line up.
    let none = Row::Item(Item::new("fill-none", t::markup_fill_none()).swatch(Color::TRANSPARENT).checked(now == Some(None)));
    let fills = std::iter::once(none).chain((0..FILLS).map(|i| Row::Item(Item::new(format!("fill-{i}"), fill_name(i)).swatch(fill(i)).checked(now == Some(Some(i)))))).collect();
    Item::new("fills", t::markup_fill()).swatch(now.flatten().map_or(Color::TRANSPARENT, fill)).submenu(fills)
}

/// A colour, fill or line width picked in a drawing's menu.
fn pick_style(s: &mut App, picked: &str) {
    if picked == "fill-none" {
        pick_fill(s, None);
    } else if let Some(i) = picked.strip_prefix("fill-").and_then(|i| i.parse().ok()) {
        pick_fill(s, Some(i));
    } else if let Some(w) = picked.strip_prefix("width-").and_then(|w| w.parse().ok()) {
        pick_width(s, w);
    } else if let Some(i) = picked.strip_prefix("colour-").and_then(|i| i.parse().ok()) {
        pick_color(s, i);
    }
}

/// The Colour submenu, `now`'s checked (none when several picked differ).
fn colour_item(now: Option<usize>, custom: Option<[f64; 3]>, light: bool) -> crate::own_menu::Item {
    use crate::own_menu::{Item, Row};
    let custom_differs = custom.filter(|c| now.is_some_and(|now| (0..3).any(|j| (rgb(color(now, light))[j] - c[j]).abs() > 0.03)));
    let swatches = COLORS
        .iter()
        .enumerate()
        .map(|(i, (name, _))| Row::Item(Item::new(format!("colour-{i}"), name.text()).swatch(color(i, light)).checked(custom_differs.is_none() && Some(i) == now)))
        .collect();
    let lead = custom_differs.map_or_else(|| now.map_or(Color::TRANSPARENT, |i| color(i, light)), srgb_color);
    Item::new("colours", t::colour()).swatch(lead).submenu(swatches)
}

fn text_rows(s: &App, page: Option<usize>, size: f64, font: &Option<FontSpec>, ink: usize, custom_color: Option<[f64; 3]>) -> (crate::own_menu::Rows, Vec<Option<FontSpec>>) {
    use crate::own_menu::{Item, Row, Rows};
    let (families, fonts) = font_submenu(s, page, font);
    let mut sizes: Vec<f64> = SIZES.to_vec();
    if !sizes.iter().any(|v| (*v - size).abs() < 0.05) {
        sizes.push(size);
        sizes.sort_by(f64::total_cmp);
    }
    let presets = sizes.iter().map(|v| Row::Item(Item::new(format!("size-{v}"), format_size(*v)).checked((*v - size).abs() < 0.05))).collect();
    let rows = Rows::new()
        .item(Item::new("fonts", t::markup_text_font()).submenu(families))
        .item(Item::new("sizes", t::markup_text_size()).submenu(presets))
        .item(colour_item(Some(ink), custom_color, false))
        .group()
        .item(Item::new("sample-style", t::markup_sample_style()).icon(&EYEDROPPER));
    (rows, fonts)
}

fn pick_text_option(s: &mut App, picked: &str, fonts: &[Option<FontSpec>], target: SampleTarget) {
    if matches!(picked, "sample-style" | "font-sample-style") {
        start_sample_style(s, target);
        return;
    }
    let new_box = target == SampleTarget::NewTextBox;
    if let Some(font) = picked.strip_prefix("font-").and_then(|i| i.parse::<usize>().ok()).and_then(|i| fonts.get(i)) {
        pick_font(s, font.clone());
    } else if let Some(v) = picked.strip_prefix("size-").and_then(|v| v.parse::<f64>().ok()) {
        pick_size(s, v);
    } else if let Some(i) = picked.strip_prefix("colour-").and_then(|i| i.parse::<usize>().ok()) {
        if new_box {
            set_ink(s, i);
        } else {
            pick_color(s, i);
        }
    } else {
        return;
    }
    if new_box && s.edit.mk.tool != Tool::TextBox {
        set_tool(s, Tool::TextBox);
    }
}

pub fn text_box_arrow(s: &App, k: &Kit) -> El {
    crate::tools::arrow_button(k, "text-box-arrow", t::text_box(), crate::own_menu::open_under(s, "text-box-arrow"), open_text_box_options)
}

pub(super) fn open_text_box_options(s: &mut App) {
    use crate::own_menu::At;
    let _ = super::editor(s);
    let tab_id = s.tab().map(|t| t.id).unwrap_or(0);
    let active = s
        .edit
        .tb
        .open
        .as_ref()
        .map(|o| (o.page, o.size, o.font.clone(), Some(o.color), SampleTarget::OpenTextBox(o.tab)))
        .or_else(|| {
            let (page, a) = picked_annot(s)?;
            let m = a.markup?;
            let Shape::FreeText { size, font, .. } = m.shape else { return None };
            Some((page, size, font, Some(m.color), SampleTarget::Picked(tab_id, page, a.annot)))
        });
    let (rows, fonts, target) = match active {
        Some((page, size, font, custom, target)) => {
            let (rows, fonts) = text_rows(s, Some(page), size, &font, current_color(s), custom);
            (rows, fonts, target)
        }
        None => {
            let (rows, fonts) = text_rows(s, s.tab().map(|t| t.view.current_page(s.viewport)), s.edit.mk.size, &s.edit.mk.font, s.edit.mk.ink, s.edit.mk.sampled_color);
            (rows, fonts, SampleTarget::NewTextBox)
        }
    };
    crate::own_menu::open(s, t::markup_text_box(), rows.done(), At::Under("text-box-arrow".into()), move |s, picked, _| pick_text_option(s, picked, &fonts, target));
}

/// The colour a strip shows: the box being typed in's or the picked annotation's (as near as the
/// six go), else the last used.
fn current_color(s: &App) -> usize {
    strip_color(s, false).0
}

fn strip_color(s: &App, ink: bool) -> (usize, bool) {
    if ink {
        return (s.edit.mk.ink, false);
    }
    let (now, light) = match (super::text_box::style(s), picked_annot(s).and_then(|(_, a)| a.markup)) {
        (Some((_, c, _)), _) => (c, false),
        (None, Some(m)) => (m.color, matches!(m.shape, Shape::Highlight(_) | Shape::Note(_))),
        (None, None) => return (s.edit.mk.color, true),
    };
    (nearest_color(now, light), light)
}

/// A right-click on the pages at view point (`x`, `y`): the annotation there (not a stamp,
/// which has its own) is picked and its menu opens at `at`. False when there's none.
pub fn context_menu(s: &mut App, x: f32, y: f32, at: crate::own_menu::At) -> bool {
    let Some(tab) = s.tab() else { return false };
    if tab.doc.is_none() || tab.view.layout.is_empty() || tab.view.layout.arrange.grid() || s.edit.mk.tool != Tool::Select {
        return false;
    }
    let (page, p) = tab.view.layout.to_page(reader_core::Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y));
    let Some(r) = pick(s, page, [p.x as f64, p.y as f64]) else { return false };
    close_note(s);
    s.edit.pi.picked = None;
    (s.edit.mk.handling, s.edit.mk.stretch) = (None, None);
    if !in_group(s, page, r) {
        select(s, page, vec![r]);
    }
    open_menu(s, at);
    true
}

/// The note bubble and the Notes list remove the entire annotation too.
fn removal_label(subtype: &str) -> &'static str {
    match subtype {
        "Highlight" => t::markup_remove_highlight(),
        "Underline" => t::markup_remove_underline(),
        "StrikeOut" => t::markup_remove_strike(),
        "Squiggly" => t::markup_remove_squiggly(),
        "Text" => t::markup_delete_note(),
        "Ink" => t::markup_delete_drawing(),
        "Square" | "Circle" | "Line" | "Polygon" | "PolyLine" => t::markup_delete_shape(),
        "FreeText" => t::markup_delete_text_box(),
        "Stamp" => t::mobile_stamps_delete(),
        "Redact" => t::markup_remove_redaction(),
        _ => t::markup_delete_annotation(),
    }
}

pub(super) fn picked_removal_label(s: &App, a: &annots::PageAnnot) -> &'static str {
    if a.markup.as_ref().is_some_and(|m| m.measure.is_some()) {
        return t::markup_delete_measurement();
    }
    if let Some(ed) = s.tab().and_then(|t| t.edit.editor.as_ref()) {
        if a.is_signature(&ed.doc) {
            return t::sign_delete();
        }
        if a.subtype == "FreeText" && annots::is_callout(&ed.doc, a.annot) {
            return t::markup_delete_callout();
        }
    }
    removal_label(&a.subtype)
}

/// The picked annotation's menu, from a right-click on it or its marker, or the menu keys.
pub fn open_menu(s: &mut App, at: crate::own_menu::At) {
    use crate::own_menu::{Item, Rows};
    if grouped(s) {
        return open_group_menu(s, at);
    }
    let Some((page, a)) = picked_annot(s) else { return };
    let label = picked_removal_label(s, &a);
    let remove = Item::new("delete", label).icon(&ic::TRASH).shortcut_of("delete-selected").danger();
    let Some(m) = a.markup else {
        crate::own_menu::open(s, label, Rows::new().item(remove).done(), at, |s, _, _| delete_picked(s));
        return;
    };
    let light = matches!(m.shape, Shape::Highlight(_) | Shape::Note(_));
    let words = matches!(m.shape, Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Note(_));
    let now = current_color(s);
    let tab_id = s.tab().map(|t| t.id).unwrap_or(0);
    let target = SampleTarget::Picked(tab_id, page, a.annot);
    let (mut rows, fonts) = if let Shape::FreeText { size, ref font, .. } = m.shape { text_rows(s, Some(page), size, font, now, Some(m.color)) } else { (Rows::new(), Vec::new()) };
    if words {
        let label = if m.contents.is_some() || matches!(m.shape, Shape::Note(_)) { t::markup_edit_note() } else { t::add_note() };
        rows = rows.item(Item::new("words", label).icon(&super::text_edit::ICON)).group();
    }
    if !matches!(m.shape, Shape::FreeText { .. }) {
        rows = rows.item(colour_item(Some(now), None, light));
    }
    if filled(&m.shape) {
        rows = rows.item(fill_item(Some(fill_of(&m))));
    }
    if draws_lines(&m.shape) {
        rows = rows.item(Item::new("widths", t::markup_line_width()).submenu(width_rows(m.width)));
    }
    if matches!(m.shape, Shape::FreeText { .. }) {
        // To paste here or into another document (`text_box::copy`).
        rows = rows.group().item(Item::new("copy", t::copy()).icon(&ic::COPY).shortcut_of("copy-text-box"));
    }
    let rows = rows.group().item(remove).done();
    crate::own_menu::open(s, t::colour(), rows, at, move |s, picked, tx| match picked {
        "words" => open_note(s),
        "copy" => super::text_box::copy(s, tx),
        "delete" => delete_picked(s),
        c if c.starts_with("fill-") || c.starts_with("width-") => pick_style(s, c),
        _ => pick_text_option(s, picked, &fonts, target),
    });
}

/// The box takes its new style as it's typed, with the keys going back to it.
pub fn typing_menu(s: &mut App, at: crate::own_menu::At) {
    use crate::own_menu::Item;
    let Some(o) = &s.edit.tb.open else { return };
    let tab_id = o.tab;
    let (rows, fonts) = text_rows(s, Some(o.page), o.size, &o.font, current_color(s), Some(o.color));
    let callout = o.annot.zip(s.tab().and_then(|t| t.edit.editor.as_ref())).is_some_and(|(r, ed)| annots::is_callout(&ed.doc, r));
    let label = if callout { t::markup_delete_callout() } else { t::markup_delete_text_box() };
    let rows = rows.group().item(Item::new("delete", label).icon(&ic::TRASH).danger()).done();
    crate::own_menu::open(s, t::markup_text_box(), rows, at, move |s, picked, _| {
        if picked == "delete" {
            super::text_box::discard(s);
        } else {
            pick_text_option(s, picked, &fonts, SampleTarget::OpenTextBox(tab_id));
        }
    });
}

/// The typed-in box's menu from the keyboard (Shift+F10, the Menu key, the palette): under it.
pub fn typing_menu_from_keys(s: &mut App) {
    if let Some((x, y)) = super::text_box::menu_point(s) {
        typing_menu(s, crate::own_menu::At::Point(x, y));
    }
}

/// The picked annotation's menu from the keyboard (Shift+F10, the Menu key): under its marker
/// when it has one (a note, a comment on words), else under it; a stamp's own.
pub fn menu_from_keys(s: &mut App) {
    if super::elements::menu_from_keys(s) {
        return;
    }
    let Some((page, a)) = group(s).and_then(|(p, l)| Some((p, l.into_iter().next_back()?))).or_else(|| picked_annot(s)) else { return };
    let Some(tab) = s.tab() else { return };
    let (l, scroll, canvas) = (&tab.view.layout, tab.view.scroll, s.canvas_at);
    if page >= l.len() {
        return;
    }
    let (z, r) = (l.zoom, l.page_rect(page));
    let (x, y) = match super::notes::picked_marker(s, z) {
        Some((mx, my, side)) => (mx, my + side),
        None if a.subtype == "Text" => (a.rect[0] as f32 * z, a.rect[1] as f32 * z + super::notes::MARKER),
        None => (a.rect[0] as f32 * z, a.rect[3] as f32 * z),
    };
    let at = crate::own_menu::At::Point(canvas[0] + r.x0 + x - scroll[0], canvas[1] + r.y0 + y - scroll[1] + 4.0);
    if super::stamping::picked_stamp(s) {
        super::stamping::open_menu_at(s, at);
    } else {
        open_menu(s, at);
    }
}

/// Drawing's, Format painter's, style eyedropper's or redaction's pill at the foot of the pages.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let mk = &s.edit.mk;
    let ck = crate::chrome::capsule_kit(k.dark);
    let tool_b = |t_: Tool, glyph: &'static Icon, label: &'static str| {
        strip_button(ck, Some(glyph), label, false).pressed(mk.tool == t_).on_press(move |s: &mut App| set_tool(s, t_)).build(ck).key(format!("pill-{label}")).preserve_focus_on_press(true)
    };
    let done = Button::new(t::done()).variant(ButtonVariant::Submit).control_size(ControlSize::Large).on_press(|s: &mut App| set_tool(s, Tool::Select)).build(ck).key("pill-done").preserve_focus_on_press(true);
    let items = if mk.tool == Tool::SampleStyle {
        let info = match mk.sample_hover.as_ref().filter(|(tab_id, _, _)| s.tab().is_some_and(|t| t.id == *tab_id)) {
            Some((_, _, span)) => {
                let lead = match span.style.color {
                    Some(c) => swatch(srgb_color(c), 14.0, k),
                    None => rune::icon(&EYEDROPPER, 16.0).color(k.c.icon_base),
                };
                row()
                    .key("pill-sample-info")
                    .px(8.0)
                    .gap(8.0)
                    .center_y()
                    .child(lead)
                    .child(text(style_summary(&span.style)).font(k.ty.ui.features(crate::chrome::TNUM)).color(k.c.text_base))
            }
            None => row()
                .key("pill-sample-info")
                .px(8.0)
                .gap(8.0)
                .center_y()
                .child(rune::icon(&EYEDROPPER, 16.0).color(k.c.icon_base))
                .child(text(t::markup_sample_prompt()).font(k.ty.ui).color(k.c.text_muted)),
        };
        let finish = Button::new(t::done()).variant(ButtonVariant::Submit).control_size(ControlSize::Large).on_press(cancel_sample).build(ck).key("pill-done").preserve_focus_on_press(true);
        vec![info, el().w(4.0), finish]
    } else if mk.tool == Tool::FormatPainter {
        let finish = Button::new(t::done()).variant(ButtonVariant::Submit).control_size(ControlSize::Large).on_press(|s: &mut App| set_tool(s, Tool::Select)).build(ck).key("pill-done").preserve_focus_on_press(true);
        match &mk.painter {
            Some(style) => {
                let lead = match style.color {
                    Some(c) => swatch(srgb_color(c), 14.0, k),
                    None => rune::icon(&FORMAT_PAINTER, 16.0).color(k.c.icon_base),
                };
                let mut items = vec![
                    row()
                        .key("pill-painter-info")
                        .px(8.0)
                        .gaps(8.0, 2.0)
                        .center_y()
                        .flex_wrap()
                        .shrink()
                        .min_w(0.0)
                        .child(lead)
                        .child(text(style_summary(style)).font(k.ty.ui.features(crate::chrome::TNUM)).color(k.c.text_base).truncate().shrink().min_w(0.0))
                        .child(text(t::markup_painter_apply_prompt()).font(k.ty.ui).color(k.c.text_muted).wrap().shrink().min_w(0.0)),
                    strip_rule(k),
                    strip_button(ck, Some(&EYEDROPPER), t::markup_painter_pick_another(), false)
                        .on_press(|s: &mut App| {
                            s.edit.mk.painter = None;
                            s.edit.mk.painter_error = None;
                            s.edit.mk.sample_hover = None;
                        })
                        .build(ck)
                        .key("pill-pick-style")
                        .preserve_focus_on_press(true),
                ];
                if super::can_undo(s) {
                    items.push(strip_button(ck, Some(&UNDO), t::undo(), false).shortcut(crate::keymap::label("undo")).on_press(super::undo).build(ck).key("pill-undo").preserve_focus_on_press(true));
                }
                items.extend([el().w(4.0), finish]);
                items
            }
            None => {
                let info = match mk.sample_hover.as_ref().filter(|(tab_id, _, _)| s.tab().is_some_and(|t| t.id == *tab_id)) {
                    Some((_, _, span)) => {
                        let lead = match span.style.color {
                            Some(c) => swatch(srgb_color(c), 14.0, k),
                            None => rune::icon(&FORMAT_PAINTER, 16.0).color(k.c.icon_base),
                        };
                        row()
                            .key("pill-painter-info")
                            .px(8.0)
                            .gap(8.0)
                            .center_y()
                            .shrink()
                            .min_w(0.0)
                            .child(lead)
                            .child(text(style_summary(&span.style)).font(k.ty.ui.features(crate::chrome::TNUM)).color(k.c.text_base).truncate().shrink().min_w(0.0))
                    }
                    None => row()
                        .key("pill-painter-info")
                        .px(8.0)
                        .gap(8.0)
                        .center_y()
                        .shrink()
                        .min_w(0.0)
                        .child(rune::icon(&FORMAT_PAINTER, 16.0).color(k.c.icon_base))
                        .child(text(t::markup_painter_pick_prompt()).font(k.ty.ui).color(k.c.text_muted).wrap().shrink().min_w(0.0)),
                };
                vec![info, el().w(4.0), finish]
            }
        }
    } else if mk.tool.draws() {
        let mut items = vec![
            tool_b(Tool::Ink, &INK, t::pen()),
            tool_b(Tool::Rect, &RECT, t::markup_rectangle()),
            tool_b(Tool::Ellipse, &ELLIPSE, t::markup_ellipse()),
            tool_b(Tool::Arrow, &ic::ARROW_UP_RIGHT, t::markup_arrow()),
            tool_b(Tool::Line, &LINE, t::markup_line()),
            strip_rule(k),
            colours(s, ck, true).build(k, &mut Vec::new()),
        ];
        // Only rectangles and ellipses are filled: Fill shows with them.
        if matches!(mk.tool, Tool::Rect | Tool::Ellipse) {
            items.push(fills(s, ck).build(k, &mut Vec::new()));
        }
        items.extend([
            strip_rule(k),
            strip_button(ck, Some(&UNDO), t::undo(), false).shortcut(crate::keymap::label("undo")).on_press(super::undo).build(ck).key("pill-undo").preserve_focus_on_press(true),
            el().w(4.0),
            done,
        ]);
        items
    } else {
        let redact = mk.tool == Tool::Redact;
        let controls = super::redact::controls(s, ck, redact)?;
        vec![controls].into_iter().chain(redact.then_some(done)).collect()
    };
    Some(row().key("pill-bar").pin(Some(crate::chrome::INSET), None, Some(crate::chrome::INSET), Some(20.0)).justify_center().child(strip("markup-pill", k, items).min_h(44.0).radius(22.0).padding(8.0)))
}

/// Format painter's last failure (a blocked or uneditable target), in a dismissible error pill so
/// it stays visible even when the sidebar is closed (`DESIGN.md`: errors).
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.mk.painter_error.clone()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed { key: "format-painter-error", title, about: None, fix: None, details: None, close: |s: &mut App| s.edit.mk.painter_error = None },
        k,
    ))
}

pub fn swatch(c: Color, size: f32, k: &Kit) -> El {
    el().size(size, size).radius(size / 2.0).fill(c).border(1.0, k.c.border_base)
}

/// Fill `f`'s swatch; none's is an empty one struck through (White's is empty too).
pub fn fill_swatch(f: Option<usize>, size: f32, k: &Kit) -> El {
    match f {
        Some(i) => swatch(fill(i), size, k),
        None => {
            let (a, b) = (size * 0.22, size * 0.78);
            let slash = Drawn::new().line([a, b], [b, a], 1.25, LineCap::Round, k.c.text_faint);
            swatch(Color::TRANSPARENT, size, k).child(canvas(slash).absolute(0.0, 0.0).size(size, size))
        }
    }
}

/// The colours, the note editor and the forms' and signatures' layers, in the window's layer.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    super::measure::layers(s, k, layer);
    super::forms::layers(s, k, layer);
    super::sign::layers(s, k, layer);
    super::stamping::layers(s, k, layer);
    let mk = &s.edit.mk;
    for ink in [false, true] {
        if !(if ink { mk.ink_open } else { mk.color_open }) {
            continue;
        }
        let (at, light) = strip_color(s, ink);
        // A roving group: Left and Right between the swatches, Tab and the popover's first focus on
        // the current one; Space or Return picks.
        let swatches = row().gap(6.0).focus_group().children((0..COLORS.len()).map(|i| {
            let ring = if i == at { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
            let e = el().key(format!("color-{i}")).role("button").label(COLORS[i].0.text()).help(COLORS[i].0.text()).checked(i == at).focusable(true).press_on_return().focus_selected(i == at);
            if i == at { e.autofocus() } else { e }.padding(2.0).radius(12.0).border(2.0, ring).child(swatch(color(i, light), 18.0, k)).on_press(move |s: &mut App| {
                if ink {
                    set_ink(s, i);
                    s.edit.mk.ink_open = false;
                } else {
                    pick_color(s, i);
                }
            })
        }));
        let _ = colours(s, k, ink).padding(8.0).child(swatches).build(k, layer);
    }
    if mk.fill_open {
        let at = mk.fill;
        // As the colours: a roving group, the current one focused first.
        let swatches = row().gap(6.0).focus_group().children(std::iter::once(None).chain((0..FILLS).map(Some)).map(|f| {
            let (name, on) = (f.map_or(t::markup_fill_none(), fill_name), f == at);
            let ring = if on { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
            let e = el().key(f.map_or("fill-none".to_string(), |i| format!("fill-{i}"))).role("button").label(name).help(name).checked(on).focusable(true).press_on_return().focus_selected(on);
            if on { e.autofocus() } else { e }.padding(2.0).radius(12.0).border(2.0, ring).child(fill_swatch(f, 18.0, k)).on_press(move |s: &mut App| pick_fill(s, f))
        }));
        let _ = fills(s, k).padding(8.0).child(swatches).build(k, layer);
    }
    if mk.note_open {
        let picked = picked_annot(s);
        let end_pad = ScrollBarStyle::from_kit(k).strip();
        let input = text_input(&mk.note, k.ty.ui)
            .key("note-text")
            .placeholder(t::markup_note().to_string(), k.c.text_faint)
            .w_full()
            .min_w(0.0)
            .min_h(72.0)
            .pl(8.0)
            .pr(end_pad)
            .py(6.0)
            .wrap_anywhere()
            .color(k.c.text_base)
            .caret(k.c.text_base, k.selection())
            .on_edit(|s: &mut App| &mut s.edit.mk.note)
            // Esc closes it as Done does (its text kept; a text box left empty goes): the popover's
            // own, through `on_close` (`keymap.rs`'s Popup layer).
            ;
        let scroll_key = picked.as_ref().map_or_else(
            || "note-text-scroll".to_string(),
            |(p, a)| format!("note-text-scroll-{p}-{}-{}-{}", a.annot.src, a.annot.num, a.annot.gn),
        );
        let scroll = rune::col()
            .key(scroll_key)
            .w_full()
            .shrink()
            .min_w(0.0)
            .min_h(72.0)
            .max_h(12.0 * k.ty.ui.line_px() + 12.0)
            .scroll(rune::ScrollSpec::default())
            .scroll_edge_fade(12.0)
            .scroll_margin(6.0)
            .child(input);
        // The bubble's width while there is room for it, and the bubble's own when Rune narrows
        // it to fit the window (in its row, below): it kept this width then, and stood out past
        // the bubble's edge.
        let field = rune::col()
            .key("note-field")
            .role("textbox")
            .w(NOTE_W)
            .shrink()
            .min_w(0.0)
            .min_h(0.0)
            .radius(k.radius.md)
            .fill(k.c.bg_base)
            .border(1.0, k.c.border_base)
            .clip_rounded(k.radius.md)
            .child(scroll.scroll_bar(k));
        // A note's or a highlight's: who wrote it and when, the colour it was given, its replies
        // (other apps'), and its colours. A text box's bubble is its words alone.
        let texty_box = picked.as_ref().and_then(|(_, a)| a.markup.as_ref()).is_some_and(|m| matches!(m.shape, Shape::FreeText { .. }));
        let note = (!texty_box).then(|| super::notes::picked(s).and_then(|(p, i)| super::notes::note(s, p, i))).flatten();
        let c = &k.c;
        let head = note.as_ref().map(|n| (super::notes::byline(&n.annot), n.annot.color)).filter(|(by, _)| !by.is_empty()).map(|(by, colour)| {
            row().key("note-head").w_full().pb(6.0).gap(6.0).center_y().children(super::notes::dot(colour, k)).child(text(by).font(k.ty.small).color(c.text_faint).wrap_anywhere().shrink().min_w(0.0))
        });
        let replies = note.iter().flat_map(|n| n.replies.iter()).map(|r| {
            rune::col()
                .w_full()
                .min_w(0.0)
                .pt(8.0)
                .gap(2.0)
                .child(text(super::notes::byline(r)).font(k.ty.small).color(c.text_faint).w_full().min_w(0.0).wrap_anywhere())
                .child(text(r.contents.clone().unwrap_or_default()).font(k.ty.ui).color(c.text_base).w_full().min_w(0.0).wrap_anywhere())
        });
        let current = current_color(s);
        let swatches = (!texty_box).then(|| {
            row().key("note-colours").gap(4.0).focus_group().children((0..COLORS.len()).map(|i| {
                let ring = if i == current { c.border_focus } else { Color { a: 0.0, ..c.border_focus } };
                el().key(format!("note-colour-{i}")).role("button").label(COLORS[i].0.text()).help(COLORS[i].0.text()).checked(i == current).focusable(true).press_on_return().focus_selected(i == current).padding(2.0).radius(10.0).border(2.0, ring).child(swatch(color(i, true), 14.0, k)).on_press(move |s: &mut App| pick_color(s, i))
            }))
        });
        let remove = picked.as_ref().map_or_else(t::markup_delete_annotation, |(_, a)| picked_removal_label(s, a));
        let actions = row()
            .w_full()
            .pt(8.0)
            .gap(4.0)
            .center_y()
            .children(swatches)
            .child(el().grow(1.0))
            .child(IconButton::new(&ic::TRASH).variant(IconButtonVariant::GhostMuted).help(remove).on_press(delete_picked).build(k).key("note-delete"))
            .child(Button::new(t::done()).variant(ButtonVariant::Submit).control_size(ControlSize::Regular).on_press(close_note).build(k).key("note-done"));
        // A comment's bubble opens under its line, so its words stay in sight; a note's beside it.
        let on_words = picked.as_ref().and_then(|(_, a)| a.markup.as_ref()).is_some_and(|m| matches!(m.shape, Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_)));
        // The bubble's body is the field's width and its padding.
        let placement = match bubble_anchor_span(s) {
            _ if on_words => Placement::BottomStart,
            Some(span) => crate::chrome::beside_or_under(s, span, NOTE_W + 20.0, Placement::RightStart),
            None => Placement::RightStart,
        };
        let _ = Popover::new("markup-note").label(t::markup_note()).trigger(el()).open(true).placement(placement).on_close_tx(close_from).padding(10.0).child(rune::col().key("note-bubble").shrink().min_h(0.0).max_w(NOTE_W).children(head).child(row().w_full().shrink().min_h(0.0).child(field)).children(replies).child(actions)).build(k, layer);
    }
}

/// The note bubble's body across: its field's width, and the most its other rows take (a long
/// author or reply wraps in it).
const NOTE_W: f32 = 260.0;

/// The left and right edges, in the window, of what the bubble is anchored to (`overlay`'s
/// `markup-note-trigger`): the picked note's marker, else the picked annotation's outline.
fn bubble_anchor_span(s: &App) -> Option<[f32; 2]> {
    if let Some(span) = super::notes::picked_marker_span(s) {
        return Some(span);
    }
    let (page, r) = picked_annot(s).map(|(page, a)| (page, a.rect))?;
    let z = s.tab()?.view.layout.zoom;
    let (x, _) = super::notes::window_point(s, page, r[0] as f32 * z - 2.0, r[1] as f32 * z)?;
    Some([x, x + (r[2] - r[0]) as f32 * z + 4.0])
}

/// What markup draws on page `i` (at zoom `z`): the shape being drawn, the picked annotation's
/// outline (where it would go while it's dragged), and the strips for the selection or it.
pub fn overlay(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    let paper = crate::chrome::kit(s.dark_pages());
    let ink = super::elements::accent(s);
    e = super::forms::overlay(s, i, z, paper, e);
    e = super::elements::under_frames(s, i, z, e);
    e = super::picture::page(s, i, z, k, e);
    e = super::text_edit::linger(s, i, z, e);
    let Some(tab) = s.tab() else { return e };
    let Some(sz) = tab.view.layout.sizes.get(i) else { return e };
    let (w, h) = (sz.w * z, sz.h * z);
    let mk = &s.edit.mk;
    e = super::redact::overlay(s, i, z, paper, e);
    if let Some((p, pts)) = &mk.drawing
        && *p == i
    {
        let c = as_written(color(mk.ink, false), tab.view.page_theme);
        let zp = |q: &[f64; 2]| [q[0] as f32 * z, q[1] as f32 * z];
        let lw = mk.width as f32 * z;
        let (a, b) = (zp(&pts[0]), zp(pts.last().unwrap_or(&pts[0])));
        let shape = match mk.tool {
            Tool::Ink => Drawn::new().stroke(pts.iter().map(zp).collect::<Vec<_>>(), lw, c),
            Tool::Rect | Tool::Ellipse => {
                let (p, q) = (pts[0], *pts.last().unwrap_or(&pts[0]));
                let r = [p[0].min(q[0]), p[1].min(q[1]), p[0].max(q[0]), p[1].max(q[1])];
                let m = markup(s, if mk.tool == Tool::Rect { Shape::Square(r) } else { Shape::Circle(r) });
                preview(&m, &m.shape, z, tab.view.page_theme)
            }
            Tool::Redact => Drawn::new().stroke(vec![a, [b[0], a[1]], b, [a[0], b[1]], a], 1.5, paper.c.border_strong),
            Tool::Line => Drawn::new().line(a, b, lw, LineCap::Round, c),
            _ => arrow(a, b, lw, (mk.width as f32 * 4.0).max(8.0) * z, c),
        };
        e = e.child(canvas(shape).key("markup-drawing").absolute(0.0, 0.0).size(w, h));
    }
    // The text box being drawn: the box letting go makes, as the drag goes (`text_box::dragged`).
    if let Some((p, from, to)) = mk.boxing
        && p == i
        && let Some((r, _)) = super::text_box::dragged(from, to, mk.size, z)
    {
        let [x0, y0, x1, y1] = r.map(|v| v as f32 * z);
        e = e.child(el().key("text-box-drawing").absolute(x0 - 2.0, y0 - 2.0).size(x1 - x0 + 4.0, y1 - y0 + 4.0).radius(2.0).border(1.5, ink));
    }
    e = super::sign::overlay(s, i, z, e);
    e = super::stamping::overlay(s, i, z, k, e);
    e = super::text_edit::overlay(s, i, z, k, e);
    e = super::elements::overlay(s, i, z, k, e);
    e = super::text_box::overlay(s, i, z, k, e);
    if let Some(l) = mk.linger.as_ref()
        && l.page == i
        && l.z == z
        && l.tab == tab.id
        && l.theme == tab.view.page_theme
        && tab.doc.as_ref().is_some_and(|d| d.id() == l.doc && d.layer_generation() == l.layers)
        && !crate::tiles::page_current(s, i)
    {
        if let Some(u) = &l.under {
            e = super::text_box::draw_under(e, "markup-linger-under", u);
        }
        for m in &l.drawn {
            e = e.child(canvas(preview(m, &m.shape, z, l.theme)).absolute(0.0, 0.0).size(w, h));
        }
    }
    // A handle being dragged: the drawing as it would be, over the page drawn without it.
    if let Some(Handling { handle: held, shape, going: true, .. }) = &mk.handling
        && let Some((p, a)) = picked_annot(s)
        && p == i
        && let Some(m) = a.markup.as_ref()
    {
        if let Some(u) = super::text_box::under(s, i, &[a.annot], a.rect, z) {
            e = super::text_box::draw_under(e, "markup-handled-under", &u);
        }
        e = e.child(canvas(preview(m, shape, z, tab.view.page_theme)).key("markup-handled").absolute(0.0, 0.0).size(w, h));
        // Its outline goes with it as it's stretched.
        if let Handle::Size(_) = held {
            let [x0, y0, x1, y1] = annots::bounds(&Markup { shape: shape.clone(), ..m.clone() }).map(|v| v as f32 * z);
            e = e.child(el().key("markup-sizing").absolute(x0 - 2.0, y0 - 2.0).size(x1 - x0 + 4.0, y1 - y0 + 4.0).radius(2.0).border(1.5, ink));
        }
    } else if let Some((p, a)) = picked_annot(s)
        && p == i
        && !super::sign::frames(&a.subtype)
        && !super::text_box::typing(s)
    {
        let off = mk.moving.map_or([0.0, 0.0], |(_, o)| o);
        let hs = handles(s, i);
        // What a drag or handle stretch will need, begun now.
        if let Some(m) = a.markup.as_ref() {
            let rect = if let Shape::FreeText { rect, .. } = m.shape { Some(rect) } else { (previewable(m) || !hs.is_empty()).then_some(a.rect) };
            rect.and_then(|r| super::text_box::under(s, i, &[a.annot], r, z));
        }
        // A drawing being dragged goes with its frame, over the page drawn without it.
        if off != [0.0, 0.0]
            && let Some(m) = a.markup.as_ref().filter(|m| previewable(m))
            && let Some(shape) = m.shape.shifted(off)
        {
            if let Some(u) = super::text_box::under(s, i, &[a.annot], a.rect, z) {
                e = super::text_box::draw_under(e, "markup-handled-under", &u);
            }
            e = e.child(canvas(preview(m, &shape, z, tab.view.page_theme)).key("markup-handled").absolute(0.0, 0.0).size(w, h));
        }
        let mut r = [a.rect[0] + off[0], a.rect[1] + off[1], a.rect[2] + off[0], a.rect[3] + off[1]];
        // A text box: its text goes with its frame as it's dragged or made wider, over the page
        // drawn without it where it was; and its width's handles, at its left and right.
        let text_box = a.markup.as_ref().and_then(|m| if let Shape::FreeText { rect, size, fit, ref font, .. } = m.shape { Some((m, rect, size, fit, font)) } else { None });
        if let Some((m, rect, size, fit, font)) = text_box {
            r = mk.sizing.map_or([rect[0] + off[0], rect[1] + off[1], rect[2] + off[0], rect[3] + off[1]], |(_, r)| r);
            if r != rect
                && let Some(d) = super::text_box::shown(s, m.contents.as_deref().unwrap_or(""), r, size, fit, font.as_ref(), m.color, z)
            {
                // One whose text fits it keeps the height it's given.
                if !fit {
                    r[3] = r[1] + d.preview.height;
                }
                let under = super::text_box::under(s, i, &[a.annot], rect, z);
                e = super::text_box::draw(e, "text-box-moved", &d, under.as_deref());
            }
        }
        // A text mark, with nothing armed: its start's and end's handles, and its lines as they'd
        // be while one is dragged.
        let stretching = mk.stretch.as_ref().filter(|st| st.annot == (p, a.annot) && !st.lines.is_empty()).map(|st| &st.lines);
        let lines = a.markup.as_ref().and_then(mark_lines).filter(|_| can_stretch(s)).map(|rs| stretching.unwrap_or(rs));
        if let Some(ls) = lines {
            r = ls.iter().fold([f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY], |b, l| [b[0].min(l[0]), b[1].min(l[1]), b[2].max(l[2]), b[3].max(l[3])]);
        }
        let (x0, y0) = (r[0] as f32 * z - 2.0, r[1] as f32 * z - 2.0);
        let (rw, rh) = ((r[2] - r[0]) as f32 * z + 4.0, (r[3] - r[1]) as f32 * z + 4.0);
        // A note is its marker, of one size at any zoom, ringed there (`notes::layer`), its
        // bubble beside it; so is a comment on words, its words outlined here, each line.
        let mut marker = a.subtype == "Text";
        if !marker
            && let Some(rs) = a.markup.as_ref().filter(|m| m.contents.is_some()).and_then(mark_lines)
            && super::notes::picked_marker(s, z).is_some()
        {
            for l in lines.unwrap_or(rs) {
                e = e.child(el().absolute(l[0] as f32 * z - 2.0, l[1] as f32 * z - 1.0).size((l[2] - l[0]) as f32 * z + 4.0, (l[3] - l[1]) as f32 * z + 2.0).radius(2.0).border(1.5, ink));
            }
            marker = true;
        }
        // Keyed as rune-kit keys a popover's trigger: the note editor's anchor, and where the
        // menu keys open its menu.
        if !marker {
            e = e.child(el().key("markup-note-trigger").absolute(x0, y0).size(rw, rh).radius(2.0).border(1.5, ink));
        }
        // A drawing's handles (`handles`): a line's ends; the turn handle on a stalk over the outline,
        // and the outline's corners and sides.
        // One vector drawing at the points themselves: boxes snapped the 1.5-point stalk to a
        // pixel, a point or two beside its dot's middle.
        if off == [0.0, 0.0] && !hs.is_empty() {
            let below = turn_below(a.rect, z);
            let ring = |x: f32, y: f32, r: f32| (0..=32).map(|n| (n as f32 * std::f32::consts::TAU / 32.0).sin_cos()).map(|(sn, cs)| [x + r * cs, y + r * sn]).collect::<Vec<_>>();
            let d = hs.iter().fold(Drawn::new(), |d, (hd, q)| {
                let (x, y) = (q[0] as f32 * z, q[1] as f32 * z);
                let d = if *hd == Handle::Turn {
                    let dir = if below { -1.0 } else { 1.0 };
                    d.line([x, y + dir * HANDLE], [x, y + dir * TURN_GAP], 1.5, LineCap::Butt, ink)
                } else {
                    d
                };
                d.fill(ring(x, y, HANDLE), paper.c.bg_base).stroke(ring(x, y, HANDLE - 0.75), 1.5, ink)
            });
            e = e.child(canvas(d).key("markup-handles").absolute(0.0, 0.0).size(w, h));
        }
        if let Some(ls) = lines {
            if stretching.is_some() {
                for l in ls {
                    e = e.child(el().absolute(l[0] as f32 * z, l[1] as f32 * z).size((l[2] - l[0]) as f32 * z, (l[3] - l[1]) as f32 * z).fill(Color { a: 0.25, ..ink }));
                }
            }
            let (first, last) = (ls[0], ls[ls.len() - 1]);
            e = mark_handles(e, first, last, mark_sides(s, i, first, last), z, paper, ink);
        }
        if let Some((.., fit, _)) = text_box {
            let foot = fit.then_some(("foot", x0 + rw / 2.0, y0 + rh));
            for (side, x, y) in [("left", x0, y0 + rh / 2.0), ("right", x0 + rw, y0 + rh / 2.0)].into_iter().chain(foot) {
                e = e.child(el().key(format!("text-box-{side}")).absolute(x - 3.5, y - 3.5).size(7.0, 7.0).radius(3.5).fill(paper.c.bg_base).border(1.5, ink));
            }
        }
    }
    // Several picked: each one's outline, and, while they're dragged, the drawings where they'd go.
    if let Some((_, list)) = group(s).filter(|(p, _)| *p == i) {
        let off = mk.moving.map_or([0.0, 0.0], |(_, o)| o);
        // Asked for now, so it's there by the time they're dragged.
        if let Some(u) = group_under(s, i, &list, z).filter(|_| off != [0.0, 0.0]) {
            e = super::text_box::draw_under(e, "markup-handled-under", &u);
        }
        for a in list.iter().filter(|a| a.subtype != "Text") {
            if off != [0.0, 0.0]
                && let Some(m) = a.markup.as_ref().filter(|m| previewable(m))
                && let Some(shape) = m.shape.shifted(off)
            {
                e = e.child(canvas(preview(m, &shape, z, tab.view.page_theme)).absolute(0.0, 0.0).size(w, h));
            }
            let r = annots::outline(a);
            // Clear of the drawing's own line, half of which is outside its points.
            let pad = 3.0 + a.markup.as_ref().filter(|m| draws_lines(&m.shape)).map_or(0.0, |m| m.width as f32 * z / 2.0);
            let (x, y) = ((r[0] + off[0]) as f32 * z - pad, (r[1] + off[1]) as f32 * z - pad);
            e = e.child(el().absolute(x, y).size((r[2] - r[0]) as f32 * z + 2.0 * pad, (r[3] - r[1]) as f32 * z + 2.0 * pad).radius(2.0).border(1.5, ink));
        }
    }
    // The text area under the pointer while Format painter or the style eyedropper is active.
    if matches!(mk.tool, Tool::FormatPainter | Tool::SampleStyle)
        && let Some((tab_id, page, span)) = &mk.sample_hover
        && *tab_id == tab.id
        && *page == i
    {
        let [x0, y0, x1, y1] = span.rect.map(|v| v as f32 * z);
        e = e.child(
            el().key("sample-style-hover")
                .absolute(x0 - 2.0, y0 - 1.0)
                .size((x1 - x0).max(4.0) + 4.0, (y1 - y0).max(4.0) + 2.0)
                .radius(2.0)
                .fill(Color { a: 0.14, ..ink })
                .border(1.5, ink),
        );
    }
    // What an agent is working on, over everything on the page but the strips.
    e = crate::agents::view::pointers(s, i, z, paper, e);
    e = crate::reading::view::page_mark(s, i, z, k, e);
    e.children(super::placement::overlay(s, i))
}

/// An arrow from `a` to `b` (view space): its line and its open head, `head` long (as the file's,
/// `annots::head_len`, 30° each side).
fn arrow(a: [f32; 2], b: [f32; 2], lw: f32, head: f32, c: Color) -> Drawn {
    let (dx, dy) = (a[0] - b[0], a[1] - b[1]);
    let len = (dx * dx + dy * dy).sqrt().max(1e-3);
    let (ux, uy) = (dx / len, dy / len);
    let (cs, sn) = (0.866f32, 0.5f32);
    let w1 = [b[0] + head * (ux * cs - uy * sn), b[1] + head * (ux * sn + uy * cs)];
    let w2 = [b[0] + head * (ux * cs + uy * sn), b[1] + head * (-ux * sn + uy * cs)];
    Drawn::new().line(a, b, lw, LineCap::Round, c).stroke(vec![w1, b, w2], lw, c)
}

/// `shape` drawn in `m`'s colours and width at zoom `z`: a picked drawing as its handle turns it
/// or moves a line's end, before the edit is written.
fn preview(m: &Markup, shape: &Shape, z: f32, theme: reader_core::PageTheme) -> Drawn {
    let paint = |c: [f64; 3]| as_written(Color { r: c[0] as f32, g: c[1] as f32, b: c[2] as f32, a: 1.0 }, theme);
    let (c, lw) = (paint(m.color), m.width as f32 * z);
    let zp = |q: &[f64; 2]| [q[0] as f32 * z, q[1] as f32 * z];
    let closed = |pts: Vec<[f32; 2]>| {
        let d = match m.fill_color {
            Some(f) => Drawn::new().fill(pts.clone(), paint(f)),
            None => Drawn::new(),
        };
        d.stroke(pts.iter().chain(pts.first()).copied().collect::<Vec<_>>(), lw, c)
    };
    match shape {
        Shape::Ink(st) => st.iter().fold(Drawn::new(), |d, s| d.stroke(s.iter().map(zp).collect::<Vec<_>>(), lw, c)),
        Shape::PressureInk(st) => st.iter().fold(Drawn::new(), |d, s| d.stroke(s.iter().map(|q| zp(&[q[0], q[1]])).collect::<Vec<_>>(), lw, c)),
        Shape::Square(r) => closed(vec![zp(&[r[0], r[1]]), zp(&[r[2], r[1]]), zp(&[r[2], r[3]]), zp(&[r[0], r[3]])]),
        // 64 sides: smooth at any zoom a drawing is made at.
        Shape::Circle(r) => {
            let (c, h) = ([(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0], [(r[2] - r[0]) / 2.0, (r[3] - r[1]) / 2.0]);
            closed((0..64).map(|i| (i as f64 * std::f64::consts::TAU / 64.0).sin_cos()).map(|(sn, cs)| zp(&[c[0] + h[0] * cs, c[1] + h[1] * sn])).collect())
        }
        Shape::Polygon(pts) => closed(pts.iter().map(zp).collect()),
        Shape::Arrow(a, b) => arrow(zp(a), zp(b), lw, (m.width as f32 * 4.0).max(8.0) * z, c),
        Shape::Line { from, to, .. } => Drawn::new().line(zp(from), zp(to), lw, LineCap::Round, c),
        _ => Drawn::new(),
    }
}

/// What `preview` draws as the file will: solid lines, opaque, uniform width, a line with no endings.
fn previewable(m: &Markup) -> bool {
    let shape = match &m.shape {
        Shape::Line { start_end, end_end, .. } => *start_end == annots::LineEnding::None && *end_end == annots::LineEnding::None,
        s => matches!(s, Shape::Ink(_) | Shape::Square(_) | Shape::Circle(_) | Shape::Polygon(_) | Shape::Arrow(..)),
    };
    shape && m.dash.is_empty() && m.opacity >= 1.0
}

/// `to` written over drawing `a` on `page`, and shown as it now is until the page is drawn anew
/// (`Linger`).
fn apply_drawn(s: &mut App, page: usize, a: &annots::PageAnnot, to: Markup) {
    let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
    let under = super::text_box::under(s, page, &[a.annot], a.rect, z);
    apply_lingering(s, page, Op::EditMarkup { page, annot: a.annot, markup: to.clone(), date: annots::stamp().1 }, vec![to], under);
}

/// Apply `op`, which leaves `drawn` on `page`, shown so until the page is drawn anew (`Linger`).
fn apply_lingering(s: &mut App, page: usize, op: Op, drawn: Vec<Markup>, under: Option<std::rc::Rc<super::text_box::Under>>) {
    let before = s.tab().and_then(|t| t.doc.as_ref().map(|d| d.id()));
    if super::apply(s, op).is_some() && s.tab().and_then(|t| t.doc.as_ref().map(|d| d.id())) != before {
        linger(s, page, drawn, under);
    }
}

/// The edit just made shows `drawn` on `page` until the page is drawn anew, over `under` (`Linger`).
fn linger(s: &mut App, page: usize, mut drawn: Vec<Markup>, under: Option<std::rc::Rc<super::text_box::Under>>) {
    drawn.retain(previewable);
    s.edit.mk.linger = s.tab().filter(|_| !drawn.is_empty()).and_then(|t| {
        let doc = t.doc.as_ref()?;
        Some(Linger { tab: t.id, page, doc: doc.id(), layers: doc.layer_generation(), z: t.view.layout.zoom, theme: t.view.page_theme, drawn, under })
    });
}

/// A text mark's handles: a bar down its first line's start edge with a knob on top, and down its
/// last line's end edge with a knob below, each dragged to move that end.
fn mark_handles(mut e: El, first: [f64; 4], last: [f64; 4], (start_right, end_right): (bool, bool), z: f32, paper: &Kit, ink: Color) -> El {
    const KNOB: f32 = 10.0;
    let sx = if start_right { first[2] } else { first[0] };
    let ex = if end_right { last[2] } else { last[0] };
    for (key, r, x, top) in [("mark-start", first, sx, true), ("mark-end", last, ex, false)] {
        let (x, y0, y1) = (x as f32 * z, r[1] as f32 * z, r[3] as f32 * z);
        let ky = if top { y0 - KNOB + 1.0 } else { y1 - 1.0 };
        e = e.child(el().key(format!("{key}-bar")).absolute(x - 1.0, y0).size(2.0, (y1 - y0).max(0.0)).fill(ink));
        e = e.child(el().key(key).absolute(x - KNOB / 2.0, ky).size(KNOB, KNOB).radius(KNOB / 2.0).fill(paper.c.bg_base).border(1.5, ink));
    }
    e
}

/// Scrolls the selection's last line into view, as a form field's is, and gives the window point
/// under its start: where the selection's menu opens from the keyboard (`chrome::selection_menu`).
pub fn reveal_selection(s: &mut App) -> Option<(f32, f32)> {
    let (p, r) = selection_rects(s).pop().and_then(|(p, rects)| rects.last().map(|r| (p, *r)))?;
    let (viewport, scale, canvas) = (s.viewport, s.scale, s.canvas_at);
    let tab = s.tab_mut()?;
    let l = &tab.view.layout;
    if p >= l.len() {
        return None;
    }
    let z = l.zoom;
    let (top, bottom) = (l.tops[p] + r[1] as f32 * z, l.tops[p] + r[3] as f32 * z);
    if top < tab.view.scroll[1] || bottom > tab.view.scroll[1] + viewport[1] {
        tab.view.scroll[1] = top - viewport[1] * 0.35;
    }
    let x0 = l.lefts[p] + r[0] as f32 * z;
    if x0 < tab.view.scroll[0] || x0 > tab.view.scroll[0] + viewport[0] {
        tab.view.scroll[0] = x0 - viewport[0] * 0.1;
    }
    tab.view.apply_scroll(viewport, scale);
    let (page, scroll) = (tab.view.layout.page_rect(p), tab.view.scroll);
    let at = (canvas[0] + page.x0 + r[0] as f32 * z - scroll[0], canvas[1] + page.y0 + r[3] as f32 * z - scroll[1] + 4.0);
    crate::tiles::sync(s);
    Some(at)
}

/// Whether the toolbar shows tool `id` as on.
pub fn pressed(s: &App, id: &str) -> bool {
    let t = s.edit.mk.tool;
    match id {
        "highlight" => t == Tool::Highlight,
        "underline" => t == Tool::Underline,
        "strike-through" => t == Tool::StrikeOut,
        "note" => t == Tool::Note,
        "text-box" => t == Tool::TextBox || (t == Tool::SampleStyle && s.edit.mk.sample_target == SampleTarget::NewTextBox),
        "format-painter" => t == Tool::FormatPainter,
        "draw" => t.draws(),
        "redact" => t == Tool::Redact,
        "edit-text" => t == Tool::Text,
        "sign" => super::sign::placing(s),
        "stamps" => super::stamping::placing(s),
        _ => false,
    }
}

#[cfg(test)]
#[cfg(feature = "fs")]
mod tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods, Runtime};

    fn page_pdf(rotate: i32) -> Vec<u8> {
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /Rotate {rotate} /Contents 4 0 R >>"),
            "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        ];
        let mut out = String::from("%PDF-1.7\n");
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let x = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|o| out += &format!("{o:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
        out.into_bytes()
    }

    struct Bench {
        rt: Runtime<App>,
        dir: std::path::PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Bench {
        fn new(name: &str, rotate: i32) -> Self {
            crate::init_headless_process();
            let dir = std::env::temp_dir().join(format!("reader-markup-resize-{name}-{rotate}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("page.pdf");
            std::fs::write(&path, page_pdf(rotate)).unwrap();
            let mut rt = crate::build_headless_app((1180.0, 1000.0)).headless_runtime((1180.0, 1000.0), rune::Env::new(false, 1.0));
            rt.update(|s, _| {
                s.bench = true;
                s.tabs.clear();
                s.open_path(path);
                set_tool(s, Tool::Select);
            });
            let mut b = Self { rt, dir };
            b.settle();
            b
        }

        fn settle(&mut self) {
            self.rt.invalidate();
            (0..3).for_each(|_| { self.rt.frame(1.0 / 60.0); });
        }

        fn window(&self, page: usize, pt: [f64; 2]) -> (f32, f32) {
            let s = &self.rt.state;
            let v = &s.tab().unwrap().view;
            let p = v.layout.to_view(page, Point::new(pt[0] as f32, pt[1] as f32));
            (s.canvas_at[0] + p.x - v.scroll[0], s.canvas_at[1] + p.y - v.scroll[1])
        }

        fn hold(&mut self, page: usize, from: [f64; 2], to: [f64; 2]) {
            let ((x0, y0), (x1, y1)) = (self.window(page, from), self.window(page, to));
            self.rt.pointer_down(x0, y0);
            self.rt.frame(1.0 / 60.0);
            self.rt.pointer_move((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            self.rt.pointer_move(x1, y1);
            self.rt.frame(1.0 / 60.0);
        }

        fn drag(&mut self, page: usize, from: [f64; 2], to: [f64; 2]) {
            self.hold(page, from, to);
            let (x, y) = self.window(page, to);
            self.rt.pointer_up(x, y);
            self.settle();
        }

        fn add_and_pick(&mut self, markup: Markup) -> Ref {
            let (id, date) = annots::stamp();
            self.rt.update(|s, _| {
                let _ = crate::edit::apply(s, Op::AddMarkup { page: 0, markup, id, date });
                let r = {
                    let ed = s.tab().unwrap().edit.editor.as_ref().unwrap();
                    annots::list(&ed.doc, 0).unwrap().pop().unwrap().annot
                };
                s.edit.mk.picked = Some((0, r));
            });
            self.settle();
            self.rt.state.edit.mk.picked.unwrap().1
        }

        fn extent(&self, r: Ref) -> [f64; 4] {
            let ed = self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap();
            annots::list(&ed.doc, 0).unwrap().into_iter().find(|a| a.annot == r).unwrap().markup.unwrap().shape.extent().unwrap()
        }

        fn undos(&self) -> usize {
            self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc.history().len()
        }
    }

    fn near(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
        a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
    }

    fn fake_annot(shape: Shape, width: f64) -> annots::PageAnnot {
        let m = Markup { shape, width, ..Markup::default() };
        annots::PageAnnot { annot: Ref { src: 0, num: 1, gn: 0 }, subtype: "Square".into(), rect: annots::bounds(&m), markup: Some(m) }
    }

    #[test]
    fn close_duplicated_tab_clears_picked_and_eyedropper() {
        let mut b = Bench::new("close-dup-picked", 0);
        // Save a highlight into the file on disk so both tabs share the same annotation object
        // and closing the duplicate does not pause on an unsaved-changes prompt.
        let rect = [100.0, 200.0, 260.0, 224.0];
        let _ = b.add_and_pick(Markup { shape: Shape::Highlight(vec![rect]), ..Markup::default() });
        let saved = b.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc.to_bytes(&reader_ops::edit::SaveOptions::default()).unwrap();
        let path = b.dir.join("highlighted.pdf");
        std::fs::write(&path, saved).unwrap();

        b.rt.update(|s, _| {
            s.tabs.clear();
            s.active = 0;
            s.edit.mk.picked = None;
            s.open_path(path.clone());
            set_tool(s, Tool::Select);
        });
        let wait_doc = |b: &mut Bench, idx: usize| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while b.rt.state.tabs.get(idx).is_some_and(|t| t.doc.is_none()) {
                assert!(std::time::Instant::now() < deadline, "timed out opening tab {idx}");
                b.rt.frame(1.0 / 60.0);
                std::thread::yield_now();
            }
            b.settle();
        };
        wait_doc(&mut b, 0);
        let orig_id = b.rt.state.tabs[0].id;

        // Duplicate the tab, click the highlight in the copy, then close the copy.
        b.rt.update(|s, _| s.duplicate_tab(orig_id));
        wait_doc(&mut b, 1);
        assert_eq!(b.rt.state.active, 1);
        let (cx, cy) = b.window(0, [180.0, 212.0]);
        b.rt.pointer_down(cx, cy);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(cx, cy);
        b.settle();
        let picked = b.rt.state.edit.mk.picked.expect("highlight picked in duplicate tab");

        b.rt.update(|s, _| s.close_tab(1));
        b.settle();
        assert_eq!(b.rt.state.tabs.len(), 1);
        assert!(b.rt.state.edit.mk.picked.is_none(), "closing active tab must clear mk.picked");
        assert!(!sampling(&b.rt.state), "eyedropper must not remain armed");

        // Also disarm an open-text-box style eyedropper when closing the copy.
        b.rt.update(|s, _| s.duplicate_tab(orig_id));
        wait_doc(&mut b, 1);
        let copy_id = b.rt.state.tabs[1].id;
        b.rt.update(|s, _| {
            s.edit.mk.picked = Some(picked);
            start_sample_style(s, SampleTarget::OpenTextBox(copy_id));
        });
        assert!(sampling(&b.rt.state));
        b.rt.update(|s, _| s.close_tab(1));
        b.settle();
        assert_eq!(b.rt.state.tabs.len(), 1);
        assert!(b.rt.state.edit.mk.picked.is_none());
        assert!(!sampling(&b.rt.state), "open-text-box eyedropper must disarm on tab close");
    }

    #[test]
    fn dragging_includes_active_handle_resize() {
        let mut b = Bench::new("dragging-handle", 0);
        let _ = b.add_and_pick(Markup { shape: Shape::Square([100.0, 100.0, 200.0, 200.0]), width: 2.0, ..Markup::default() });
        assert!(!dragging(&b.rt.state));
        b.hold(0, [200.0, 200.0], [230.0, 230.0]);
        assert!(b.rt.state.edit.mk.handling.is_some(), "corner drag should start handling");
        assert!(dragging(&b.rt.state), "dragging() must report an active handle resize");
        let (x, y) = b.window(0, [230.0, 230.0]);
        b.rt.pointer_up(x, y);
        b.settle();
        assert!(!dragging(&b.rt.state));
    }

    #[test]
    fn handle_resize_math_covers_all_eight_shift_min_side_and_nan() {
        let base = [100.0, 100.0, 200.0, 150.0];
        let a = fake_annot(Shape::Square(base), 4.0);
        let shape = a.markup.as_ref().unwrap().shape.clone();
        let press = [10.0, 20.0];
        let moved = |dx: f64, dy: f64| [press[0] + dx, press[1] + dy];

        // All 8 handles move only their own side(s) by pointer travel, keeping the opposite anchored.
        let cases = [
            ([-1, -1], moved(-20.0, -10.0), [80.0, 90.0, 200.0, 150.0]),
            ([0, -1], moved(50.0, -15.0), [100.0, 85.0, 200.0, 150.0]),
            ([1, -1], moved(30.0, -10.0), [100.0, 90.0, 230.0, 150.0]),
            ([1, 0], moved(25.0, 999.0), [100.0, 100.0, 225.0, 150.0]),
            ([1, 1], moved(40.0, 20.0), [100.0, 100.0, 240.0, 170.0]),
            ([0, 1], moved(-50.0, 30.0), [100.0, 100.0, 200.0, 180.0]),
            ([-1, 1], moved(-10.0, 15.0), [90.0, 100.0, 200.0, 165.0]),
            ([-1, 0], moved(-20.0, -50.0), [80.0, 100.0, 200.0, 150.0]),
        ];
        for (d, pt, want) in cases {
            let got = handled(&a, &shape, Handle::Size(d), press, pt, false, false).unwrap().extent().unwrap();
            assert!(near(got, want, 1e-6), "d={d:?}: got {got:?}, want {want:?}");
        }

        // Dragging past the opposite side clamps to MIN_SIDE without inverting.
        let clamped = handled(&a, &shape, Handle::Size([1, 1]), press, moved(-500.0, -500.0), false, false).unwrap().extent().unwrap();
        assert!(near(clamped, [100.0, 100.0, 100.0 + MIN_SIDE, 100.0 + MIN_SIDE], 1e-6), "{clamped:?}");
        let clamped_tl = handled(&a, &shape, Handle::Size([-1, -1]), press, moved(900.0, 900.0), false, false).unwrap().extent().unwrap();
        assert!(near(clamped_tl, [200.0 - MIN_SIDE, 150.0 - MIN_SIDE, 200.0, 150.0], 1e-6), "{clamped_tl:?}");

        // Shift on a corner keeps the 2:1 aspect ratio, both growing and clamped at MIN_SIDE.
        let grown = handled(&a, &shape, Handle::Size([1, 1]), press, moved(100.0, 10.0), true, false).unwrap().extent().unwrap();
        assert!(near(grown, [100.0, 100.0, 300.0, 200.0], 1e-6), "{grown:?}");
        let shrunk = handled(&a, &shape, Handle::Size([1, 1]), press, moved(-200.0, -200.0), true, false).unwrap().extent().unwrap();
        assert!(near(shrunk, [100.0, 100.0, 100.0 + MIN_SIDE * 2.0, 100.0 + MIN_SIDE], 1e-6), "{shrunk:?}");

        // A side already shorter than MIN_SIDE does not jump larger (or double the other axis under Shift).
        let thin = fake_annot(Shape::Square([100.0, 100.0, 102.0, 200.0]), 1.0);
        let thin_shape = thin.markup.as_ref().unwrap().shape.clone();
        let kept = handled(&thin, &thin_shape, Handle::Size([1, 1]), press, moved(-2.0, -50.0), true, false).unwrap().extent().unwrap();
        assert!(near(kept, [100.0, 100.0, 102.0, 200.0], 1e-6), "{kept:?}");

        // Non-finite pointer is ignored cleanly.
        assert!(handled(&a, &shape, Handle::Size([1, 1]), press, [f64::NAN, 120.0], false, false).is_none());
        assert!(handled(&a, &shape, Handle::Size([1, 0]), press, [f64::INFINITY, 120.0], false, false).is_none());
        assert!(handled(&a, &shape, Handle::Size([1, 0]), [f64::NAN, 0.0], press, false, false).is_none());
    }

    #[test]
    fn drawing_handles_visibility_and_drag_cancel_undo_redo_on_upright_and_rotated_pages() {
        for rotate in [0, 90] {
            let mut b = Bench::new("drag", rotate);
            let rect = [120.0, 120.0, 240.0, 200.0];
            let r = b.add_and_pick(Markup { shape: Shape::Square(rect), color: [0.0, 0.2, 0.8], width: 2.0, ..Markup::default() });
            let hs = handles(&b.rt.state, 0);
            assert_eq!(hs.iter().filter(|(h, _)| matches!(h, Handle::Size(_))).count(), 8, "rot={rotate}");
            assert!(hs.iter().any(|(h, _)| *h == Handle::Turn), "rot={rotate}");
            let base_undos = b.undos();

            // A 1 px jitter on a handle (even grabbed off-centre) records no edit and does not jump.
            let z = b.rt.state.tab().unwrap().view.layout.zoom as f64;
            let br = hs.iter().find(|(h, _)| *h == Handle::Size([1, 1])).unwrap().1;
            let off = [br[0] - 4.0 / z, br[1] - 4.0 / z];
            b.drag(0, off, [off[0] - 1.0 / z, off[1] - 1.0 / z]);
            assert_eq!(b.undos(), base_undos, "rot={rotate}: jitter must not commit");
            assert!(near(b.extent(r), rect, 0.05), "rot={rotate}: {:?}", b.extent(r));

            // Esc during a corner drag cancels it without mutating the drawing or adding an undo step.
            b.hold(0, br, [br[0] + 40.0, br[1] + 40.0]);
            assert!(b.rt.find("markup-sizing").is_some(), "rot={rotate}: live sizing outline");
            b.rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
            b.settle();
            let (ux, uy) = b.window(0, [br[0] + 40.0, br[1] + 40.0]);
            b.rt.pointer_up(ux, uy);
            b.settle();
            assert_eq!(b.undos(), base_undos, "rot={rotate}: Esc must not commit");
            assert!(near(b.extent(r), rect, 0.05), "rot={rotate}: {:?}", b.extent(r));

            // Re-pick and drag the bottom-right corner, then the left edge.
            b.rt.update(|s, _| s.edit.mk.picked = Some((0, r)));
            b.settle();
            let br = handles(&b.rt.state, 0).into_iter().find(|(h, _)| *h == Handle::Size([1, 1])).unwrap().1;
            b.drag(0, br, [br[0] + 40.0, br[1] + 30.0]);
            assert_eq!(b.undos(), base_undos + 1, "rot={rotate}");
            let after_corner = b.extent(r);
            assert!(near(after_corner, [120.0, 120.0, 280.0, 230.0], 0.5), "rot={rotate}: {after_corner:?}");

            let left = handles(&b.rt.state, 0).into_iter().find(|(h, _)| *h == Handle::Size([-1, 0])).unwrap().1;
            b.drag(0, left, [left[0] - 20.0, left[1]]);
            assert_eq!(b.undos(), base_undos + 2, "rot={rotate}");
            let after_edge = b.extent(r);
            assert!(near(after_edge, [100.0, 120.0, 280.0, 230.0], 0.5), "rot={rotate}: {after_edge:?}");

            // Single-step undo/redo.
            b.rt.update(|s, _| crate::edit::undo(s));
            b.settle();
            assert!(near(b.extent(r), after_corner, 0.05), "rot={rotate}");
            b.rt.update(|s, _| crate::edit::undo(s));
            b.settle();
            assert!(near(b.extent(r), rect, 0.05), "rot={rotate}");
            b.rt.update(|s, _| crate::edit::redo(s));
            b.settle();
            assert!(near(b.extent(r), after_corner, 0.05), "rot={rotate}");
        }

        // Flat horizontal ink stroke gets only left/right size handles; small box (16..36 px) gets
        // only corners; tiny box (< 16 px) gets no size handles so it stays draggable; a count
        // measurement badge gets no handles.
        let mut b = Bench::new("kinds", 0);
        let z = b.rt.state.tab().unwrap().view.layout.zoom as f64;
        b.add_and_pick(Markup { shape: Shape::Ink(vec![vec![[100.0, 300.0], [220.0, 300.0]]]), width: 2.0, ..Markup::default() });
        let flat: Vec<_> = handles(&b.rt.state, 0).into_iter().filter_map(|(h, _)| if let Handle::Size(d) = h { Some(d) } else { None }).collect();
        assert_eq!(flat, vec![[1, 0], [-1, 0]]);

        let side = 22.0 / z;
        b.add_and_pick(Markup { shape: Shape::Circle([100.0, 340.0, 100.0 + side, 340.0 + side]), width: 1.0, ..Markup::default() });
        let small: Vec<_> = handles(&b.rt.state, 0).into_iter().filter_map(|(h, _)| if let Handle::Size(d) = h { Some(d) } else { None }).collect();
        assert_eq!(small.len(), 4);
        assert!(small.iter().all(|d| d[0] != 0 && d[1] != 0));

        let tiny_side = 6.0 / z;
        b.add_and_pick(Markup { shape: Shape::Square([150.0, 340.0, 150.0 + tiny_side, 340.0 + tiny_side]), width: 1.0, ..Markup::default() });
        let tiny = handles(&b.rt.state, 0);
        assert!(tiny.iter().all(|(h, _)| !matches!(h, Handle::Size(_))), "tiny={tiny:?}");
        assert!(tiny.iter().any(|(h, _)| *h == Handle::Turn));

        let count_md = reader_core::measure::MeasureData { kind: reader_core::measure::MeasureKind::Count, scale: None, unit: reader_core::measure::Unit::Pt, depth: None, label: None, count_index: Some(1) };
        b.add_and_pick(Markup { shape: Shape::Circle([200.0, 340.0, 220.0, 360.0]), width: 1.0, measure: Some(count_md), ..Markup::default() });
        assert!(handles(&b.rt.state, 0).is_empty());

        // Resizing an Area measurement refreshes auto-generated /Contents, while keeping a custom comment.
        let area_md = reader_core::measure::MeasureData { kind: reader_core::measure::MeasureKind::Area, scale: None, unit: reader_core::measure::Unit::Pt, depth: None, label: None, count_index: None };
        let poly = Shape::Polygon(vec![[380.0, 120.0], [440.0, 120.0], [440.0, 180.0], [380.0, 180.0]]);
        let old_text = reader_ops::edit::measure::label_lines(&poly, &area_md, None, true).join("\n");
        let area_ref = b.add_and_pick(Markup { shape: poly.clone(), width: 2.0, contents: Some(old_text.clone()), measure: Some(area_md.clone()), ..Markup::default() });
        let br = handles(&b.rt.state, 0).into_iter().find(|(h, _)| *h == Handle::Size([1, 1])).unwrap().1;
        b.drag(0, br, [br[0] + 60.0, br[1] + 60.0]);
        let after_area = {
            let ed = b.rt.state.tab().unwrap().edit.editor.as_ref().unwrap();
            annots::list(&ed.doc, 0).unwrap().into_iter().find(|a| a.annot == area_ref).unwrap().markup.unwrap()
        };
        let want_text = reader_ops::edit::measure::label_lines(&after_area.shape, &area_md, None, true).join("\n");
        assert_ne!(want_text, old_text);
        assert_eq!(after_area.contents.as_deref(), Some(want_text.as_str()));

        let custom_ref = b.add_and_pick(Markup { shape: Shape::Polygon(vec![[380.0, 280.0], [440.0, 280.0], [440.0, 340.0], [380.0, 340.0]]), width: 2.0, contents: Some("Keep this note".into()), measure: Some(area_md), ..Markup::default() });
        let br = handles(&b.rt.state, 0).into_iter().find(|(h, _)| *h == Handle::Size([1, 1])).unwrap().1;
        b.drag(0, br, [br[0] + 30.0, br[1] + 30.0]);
        let after_custom = {
            let ed = b.rt.state.tab().unwrap().edit.editor.as_ref().unwrap();
            annots::list(&ed.doc, 0).unwrap().into_iter().find(|a| a.annot == custom_ref).unwrap().markup.unwrap()
        };
        assert_eq!(after_custom.contents.as_deref(), Some("Keep this note"));

        // An added image beneath a picked drawing must not steal a press on its resize handle.
        let png: Vec<u8> = vec![
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
            0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53,
            0xde, 0x00, 0x00, 0x00, 0x0c, 0x49, 0x44, 0x41, 0x54, 0x08, 0xd7, 0x63, 0xf8, 0xcf, 0xc0, 0x00,
            0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xdd, 0x8d, 0xb0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e,
            0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        b.rt.update(|s, _| {
            let image = reader_ops::edit::picture::ImageData { name: "bg.png".into(), bytes: std::sync::Arc::new(png) };
            assert!(crate::edit::apply(s, Op::AddImage { page: 0, rect: [50.0, 80.0, 340.0, 260.0], image, id: "bg-1".into(), opts: Default::default() }).is_some());
        });
        let over = b.add_and_pick(Markup { shape: Shape::Square([100.0, 120.0, 200.0, 200.0]), width: 2.0, ..Markup::default() });
        let right = handles(&b.rt.state, 0).into_iter().find(|(h, _)| *h == Handle::Size([1, 0])).unwrap().1;
        b.drag(0, right, [right[0] + 40.0, right[1]]);
        assert!(near(b.extent(over), [100.0, 120.0, 240.0, 200.0], 0.5), "got {:?}, win={:?}, pi={:?}", b.extent(over), b.window(0, right), b.rt.state.edit.pi.picked);
        assert!(b.rt.state.edit.pi.picked.is_none(), "image beneath must not be picked");
    }
}

#[cfg(test)]
mod recolor_tests {
    use super::*;
    use reader_core::{Granularity, Selection};

    fn text_pdf() -> Vec<u8> {
        let content = b"BT /F1 14 Tf 40 700 Td (Hello world) Tj ET\n";
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
        push(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R >> endobj\n");
        push(b"4 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> endobj\n");
        let stream = format!("5 0 obj << /Length {} >>\nstream\n{}endstream\nendobj\n", content.len(), std::str::from_utf8(content).unwrap());
        push(stream.as_bytes());
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    fn test_app() -> App {
        let doc = reader_core::Document::from_bytes(text_pdf(), None).expect("open text pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init();
        app.viewport = [1200.0, 760.0];
        app.canvas = [1200.0, 800.0];
        app.scale = 1.0;
        let mut tab = Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn toolbar_view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = crate::chrome::kit(false);
        let mut layer = Vec::new();
        let base = rune::col().w_full().h_full().child(crate::chrome::toolbar(s, k).w(s.canvas[0]));
        crate::tools::layers(s, k, &mut layer);
        crate::own_menu::layer(s, k, None, Some(s.canvas[0]), &mut layer);
        rune_kit::root(base, layer)
    }

    fn press(rt: &mut rune::Runtime<App>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing element {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(1.0 / 60.0);
    }

    fn pick_toolbar_color(rt: &mut rune::Runtime<App>, id: &str, idx: usize) {
        press(rt, &format!("{id}-arrow"));
        assert_eq!(rt.state.custom.menu, Some(id));
        // Just the Colour heading and six choices. Each choice must be reachable.
        for n in 1..=COLORS.len() {
            assert!(rt.find(&format!("{id}-options-item{n}")).is_some());
        }
        assert!(rt.find(&format!("{id}-options-item{}", COLORS.len() + 1)).is_none());
        press(rt, &format!("{id}-options-item{}", 1 + idx));
        assert_eq!(rt.state.custom.menu, None);
    }

    fn page_annots(s: &App) -> Vec<annots::PageAnnot> {
        let ed = s.tab().unwrap().edit.editor.as_ref().expect("editor open");
        annots::list(&ed.doc, 0).expect("list annots")
    }

    fn annot_color(s: &App, r: Ref) -> [f64; 3] {
        page_annots(s).into_iter().find(|a| a.annot == r).and_then(|a| a.markup).expect("markup annot").color
    }

    fn history_len(s: &App) -> usize {
        s.tab().unwrap().edit.editor.as_ref().unwrap().doc.history().len()
    }

    fn select_chars(s: &mut App, start: usize, end: usize) {
        let tp = s.tab().unwrap().doc.as_ref().unwrap().text_page(0).expect("text page");
        let mut sel = Selection::start(&tp, start, Granularity::Char);
        sel.extend(&tp, end);
        s.tab_mut().unwrap().view.selection = Some(sel);
    }

    #[test]
    fn text_tools_keep_their_colours_and_only_recolour_their_own_marks() {
        let mut rt = rune::Runtime::new(test_app(), toolbar_view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let tools = [("highlight", Tool::Highlight, 1), ("underline", Tool::Underline, 4), ("strike-through", Tool::StrikeOut, 2)];
        for (id, tool, i) in tools {
            pick_toolbar_color(&mut rt, id, i);
            assert_eq!(rt.state.edit.mk.tool, tool);
            for (other, _, _) in tools {
                assert_eq!(pressed(&rt.state, other), other == id);
            }
        }
        for (id, tool, i) in tools {
            rt.update(|s, _| select_chars(s, 0, 4));
            press(&mut rt, &format!("tool-{id}"));
            let a = page_annots(&rt.state).pop().unwrap();
            let r = a.annot;
            assert_eq!(text_tool(&a.markup.unwrap().shape), Some(tool));
            let light = tool == Tool::Highlight;
            assert!(same_color(annot_color(&rt.state, r), rgb(color(i, light))));
            let count = page_annots(&rt.state).len();

            rt.update(|s, _| select_chars(s, 1, 3));
            pick_toolbar_color(&mut rt, id, 3);
            assert_eq!(page_annots(&rt.state).len(), count);
            assert!(same_color(annot_color(&rt.state, r), rgb(color(3, light))));

            rt.update(|s, _| {
                set_tool(s, Tool::Select);
                s.edit.mk.picked = Some((0, r));
            });
            pick_toolbar_color(&mut rt, id, 0);
            assert_eq!(rt.state.edit.mk.picked, Some((0, r)));
            assert!(same_color(annot_color(&rt.state, r), rgb(color(0, light))));
            rt.update(|s, _| {
                open_menu(s, crate::own_menu::At::Point(100.0, 100.0));
                crate::own_menu::show_sub(s, "colours");
            });
            rt.frame(1.0 / 60.0);
            press(&mut rt, &format!("own-menu-colour-{i}"));
            assert!(same_color(annot_color(&rt.state, r), rgb(color(i, light))));
            assert_eq!(page_annots(&rt.state).len(), count);

            if tool != Tool::Highlight {
                pick_toolbar_color(&mut rt, "highlight", 1);
                assert!(same_color(annot_color(&rt.state, r), rgb(color(i, light))));
            }
            rt.update(|s, _| set_tool(s, Tool::Select));
            for (_, kind, expected) in tools {
                assert_eq!(mark_color(&rt.state, kind), expected);
            }
        }
        assert_eq!(page_annots(&rt.state).len(), 3);
    }

    #[test]
    fn toolbar_highlight_dropdown_recolors_picked_highlight_and_undoes() {
        let mut rt = rune::Runtime::new(test_app(), toolbar_view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);

        let rect = [40.0, 80.0, 140.0, 100.0];
        let mut hl = None;
        rt.update(|s, _| {
            hl = add(s, 0, mark(Shape::Highlight(vec![rect]), 0));
            crate::edit::settle_clean(s, 0);
            s.edit.mk.color = 2;
        });
        let hl = hl.expect("added highlight");
        let yellow = rgb(color(0, true));
        let green = rgb(color(1, true));
        let before_len = history_len(&rt.state);
        let before_doc = rt.state.tab().unwrap().doc.as_ref().unwrap().id();

        // Clicking the highlight picks it and shows its own colour in the dropdown.
        rt.update(|s, _| assert!(click(s, 0, [90.0, 90.0])));
        assert_eq!(rt.state.edit.mk.picked, Some((0, hl)));
        assert_eq!(mark_color(&rt.state, Tool::Highlight), 0);

        // Picking the highlight's existing colour is a no-op (no undo step, stays clean).
        pick_toolbar_color(&mut rt, "highlight", 0);
        assert_eq!(history_len(&rt.state), before_len);
        assert!(!rt.state.tab().unwrap().edit.dirty());
        assert!(same_color(annot_color(&rt.state, hl), yellow));

        // Picking a new colour updates the highlight in place, keeps it picked, and leaves Select active.
        pick_toolbar_color(&mut rt, "highlight", 1);
        assert_eq!(page_annots(&rt.state).len(), 1);
        assert!(same_color(annot_color(&rt.state, hl), green));
        assert_eq!(history_len(&rt.state), before_len + 1);
        assert!(rt.state.tab().unwrap().edit.dirty());
        assert_ne!(rt.state.tab().unwrap().doc.as_ref().unwrap().id(), before_doc);
        assert_eq!(rt.state.edit.mk.picked, Some((0, hl)));
        assert_eq!(rt.state.edit.mk.tool, Tool::Select);
        assert_eq!(rt.state.edit.mk.color, 1);

        // Undo restores the original colour and clean state; redo reapplies the new colour.
        rt.update(|s, _| crate::edit::undo(s));
        assert!(same_color(annot_color(&rt.state, hl), yellow));
        assert!(!rt.state.tab().unwrap().edit.dirty());
        rt.update(|s, _| crate::edit::redo(s));
        assert!(same_color(annot_color(&rt.state, hl), green));
        assert!(rt.state.tab().unwrap().edit.dirty());
    }

    #[test]
    fn toolbar_highlight_dropdown_without_selection_only_sets_default() {
        let mut rt = rune::Runtime::new(test_app(), toolbar_view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);

        let (mut hl, mut sq) = (None, None);
        rt.update(|s, _| {
            hl = add(s, 0, mark(Shape::Highlight(vec![[40.0, 80.0, 140.0, 100.0]]), 0));
            sq = add(s, 0, mark(Shape::Square([200.0, 200.0, 260.0, 260.0]), BLACK));
            crate::edit::settle_clean(s, 0);
        });
        let (hl, sq) = (hl.unwrap(), sq.unwrap());
        let yellow = rgb(color(0, true));
        let purple = rgb(color(3, true));
        let sq_before = annot_color(&rt.state, sq);
        let before_len = history_len(&rt.state);

        // Nothing selected: picking Blue sets the default and arms Highlight without mutating existing marks.
        pick_toolbar_color(&mut rt, "highlight", 2);
        assert_eq!(rt.state.edit.mk.color, 2);
        assert_eq!(rt.state.edit.mk.tool, Tool::Highlight);
        assert_eq!(history_len(&rt.state), before_len);
        assert!(!rt.state.tab().unwrap().edit.dirty());
        assert!(same_color(annot_color(&rt.state, hl), yellow));

        // While Highlight is armed, clicking an existing highlight picks it for recolouring without disarming.
        rt.update(|s, _| assert!(click(s, 0, [90.0, 90.0])));
        assert_eq!(rt.state.edit.mk.picked, Some((0, hl)));
        pick_toolbar_color(&mut rt, "highlight", 3);
        assert!(same_color(annot_color(&rt.state, hl), purple));
        assert_eq!(rt.state.edit.mk.tool, Tool::Highlight);
        assert_eq!(rt.state.edit.mk.picked, Some((0, hl)));

        // A non-text-mark annotation is not picked while Highlight is armed and is not recoloured by Highlight's menu.
        rt.update(|s, _| {
            assert!(!click(s, 0, [200.0, 230.0]));
            set_tool(s, Tool::Select);
            s.edit.mk.picked = Some((0, sq));
        });
        pick_toolbar_color(&mut rt, "highlight", 4);
        assert!(same_color(annot_color(&rt.state, sq), sq_before));
        assert_eq!(rt.state.edit.mk.color, 4);
        assert_eq!(rt.state.edit.mk.tool, Tool::Highlight);
    }

    #[test]
    fn toolbar_highlight_dropdown_recolors_matching_text_selection_in_place() {
        let mut rt = rune::Runtime::new(test_app(), toolbar_view, (1200.0, 800.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);

        let yellow = rgb(color(0, true));
        let green = rgb(color(1, true));
        let blue = rgb(color(2, true));

        // Highlight "Hello" in Yellow via the toolbar dropdown.
        rt.update(|s, _| select_chars(s, 0, 5));
        pick_toolbar_color(&mut rt, "highlight", 0);
        let first = page_annots(&rt.state);
        assert_eq!(first.len(), 1);
        let hl = first[0].annot;
        assert!(same_color(annot_color(&rt.state, hl), yellow));
        assert!(rt.state.tab().unwrap().view.selection.is_none());

        // Re-selecting the exact same text and picking Blue recolours the existing highlight in place.
        rt.update(|s, _| {
            s.edit.mk.color = 4;
            select_chars(s, 0, 5);
        });
        assert_eq!(mark_color(&rt.state, Tool::Highlight), 0);
        pick_toolbar_color(&mut rt, "highlight", 2);
        assert_eq!(page_annots(&rt.state).len(), 1);
        assert!(same_color(annot_color(&rt.state, hl), blue));
        assert!(rt.state.tab().unwrap().view.selection.is_none());

        rt.update(|s, _| crate::edit::undo(s));
        assert!(same_color(annot_color(&rt.state, hl), yellow));
        rt.update(|s, _| crate::edit::redo(s));
        assert!(same_color(annot_color(&rt.state, hl), blue));

        // Selecting only part of an existing highlight ("Hell" inside "Hello") also recolours it in place.
        let purple = rgb(color(3, true));
        rt.update(|s, _| {
            s.edit.mk.color = 0;
            select_chars(s, 0, 4);
        });
        assert_eq!(mark_color(&rt.state, Tool::Highlight), 2);
        pick_toolbar_color(&mut rt, "highlight", 3);
        assert_eq!(page_annots(&rt.state).len(), 1);
        assert!(same_color(annot_color(&rt.state, hl), purple));

        // Selecting a range that extends past the highlight (via Select All while picked) marks the
        // selection instead of only recolouring the picked highlight.
        rt.update(|s, _| {
            s.edit.mk.picked = Some((0, hl));
            s.select_all();
        });
        assert_eq!(rt.state.edit.mk.picked, None);
        pick_toolbar_color(&mut rt, "highlight", 1);
        let all = page_annots(&rt.state);
        assert_eq!(all.len(), 2);
        assert!(same_color(annot_color(&rt.state, hl), purple));
        let second = all.iter().find(|a| a.annot != hl).unwrap().annot;
        assert!(same_color(annot_color(&rt.state, second), green));

        // Switching tabs drops the outgoing tab's pick so a matching Ref in another tab is untouched.
        let mut other = test_app().tabs.pop().unwrap();
        other.id = 2;
        rt.update(|s, _| {
            s.tabs.push(other);
            s.activate(1);
            let other_hl = add(s, 0, mark(Shape::Highlight(vec![[40.0, 80.0, 140.0, 100.0]]), 0)).unwrap();
            assert_eq!(other_hl, hl);
            crate::edit::settle_clean(s, 1);
            s.activate(0);
            s.edit.mk.picked = Some((0, hl));
            s.activate(1);
        });
        assert_eq!(rt.state.edit.mk.picked, None);
        pick_toolbar_color(&mut rt, "highlight", 4);
        assert!(same_color(annot_color(&rt.state, hl), yellow));
        assert!(!rt.state.tab().unwrap().edit.dirty());
    }

    fn note_pdf() -> Vec<u8> {
        let quote = "https://www.tandfonline.com/doi/full/10.1080/07352166.2020.1741785#quote-unbroken-0123456789";
        let body = format!("BT /F1 10 Tf 1 0 0 1 24 668 Tm ({quote}) Tj ET\n");
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 700] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        ];
        let mut out = String::from("%PDF-1.7\n");
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let x = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|o| out += &format!("{o:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
        out.into_bytes()
    }

    fn note_elem(rt: &rune::Runtime<App>, key: &str) -> rune::ElementInfo {
        rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| panic!("missing element {key:?}"))
    }

    fn note_is_glyph(inst: &rune::render::Instance) -> bool {
        inst.kind() == Some(rune::render::Kind::Glyph)
    }

    fn note_visible(rt: &rune::Runtime<App>, inst: &rune::render::Instance) -> Option<[f32; 4]> {
        let [x, y, w, h] = inst.rect;
        let mut c = inst.clip;
        if let Some(node) = rt.spatial_nodes().get(inst.spatial_id() as usize) {
            c = [c[0].max(node.clip[0]), c[1].max(node.clip[1]), c[2].min(node.clip[2]), c[3].min(node.clip[3])];
        }
        let (x0, y0) = (x.max(c[0]), y.max(c[1]));
        let (x1, y1) = ((x + w).min(c[2]), (y + h).min(c[3]));
        (x1 > x0 + 0.05 && y1 > y0 + 0.05).then_some([x0, y0, x1 - x0, y1 - y0])
    }

    fn note_frame(rt: &mut rune::Runtime<App>) {
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            let _ = crate::app::poll(s, 0.0, tx);
        });
        rt.frame(1.0 / 60.0);
    }

    fn note_settle(rt: &mut rune::Runtime<App>) {
        for _ in 0..2 {
            note_frame(rt);
        }
    }

    fn note_glyphs(rt: &rune::Runtime<App>, y0: f32, y1: f32, x_min: f32) -> Vec<&rune::render::Instance> {
        rt.instances()
            .iter()
            .filter(|i| {
                note_is_glyph(i)
                    && (i.rect[1] + i.rect[3] * 0.5) >= y0 - 0.5
                    && (i.rect[1] + i.rect[3] * 0.5) <= y1 + 0.5
                    && (i.rect[0] + i.rect[2] * 0.5) >= x_min - 0.5
            })
            .collect()
    }

    fn note_visible_glyphs(rt: &rune::Runtime<App>, rect: [f32; 4], x_min: f32) -> Vec<&rune::render::Instance> {
        let (right, bottom) = (rect[0] + rect[2], rect[1] + rect[3]);
        rt.instances()
            .iter()
            .filter(|i| {
                note_is_glyph(i)
                    && (i.rect[0] + i.rect[2] * 0.5) >= x_min - 0.5
                    && note_visible(rt, i).is_some_and(|v| v[0] < right && v[0] + v[2] > rect[0] && v[1] < bottom && v[1] + v[3] > rect[1])
            })
            .collect()
    }

    fn note_sel_rects(rt: &rune::Runtime<App>) -> Vec<&rune::render::Instance> {
        rt.core().paint.selection_rect_indices.iter().filter_map(|&i| rt.instances().get(i)).collect()
    }

    fn note_assert_glyphs_within(glyphs: &[&rune::render::Instance], left: f32, right: f32, label: &str) {
        const LEFT_EPS: f32 = 2.0;
        const RIGHT_EPS: f32 = 0.5;
        if let Some(bad) = glyphs.iter().find(|g| g.rect[0] < left - LEFT_EPS || g.rect[0] + g.rect[2] > right + RIGHT_EPS) {
            let max_right = glyphs.iter().map(|g| g.rect[0] + g.rect[2]).fold(f32::MIN, f32::max);
            panic!("{label}: glyph overflows horizontal bounds [{left:.1}, {right:.1}]: max_right={max_right:.1}, rect={:?}", bad.rect);
        }
    }

    fn note_assert_visible_within(rt: &rune::Runtime<App>, glyphs: &[&rune::render::Instance], rect: [f32; 4], label: &str) {
        const EPS: f32 = 0.5;
        let (left, top, right, bottom) = (rect[0], rect[1], rect[0] + rect[2], rect[1] + rect[3]);
        for g in glyphs {
            if let Some(v) = note_visible(rt, g) {
                assert!(
                    v[0] >= left - EPS && v[1] >= top - EPS && v[0] + v[2] <= right + EPS && v[1] + v[3] <= bottom + EPS,
                    "{label}: visible glyph {v:?} (clip {:?}, spatial {}) escapes box {rect:?}",
                    g.clip,
                    g.spatial_id()
                );
            }
        }
    }

    fn note_scroll_key(rt: &rune::Runtime<App>, prefix: &str) -> String {
        rt.elements()
            .into_iter()
            .find_map(|e| e.key.filter(|k| k.starts_with(prefix) && !k.ends_with("-scroll-area")))
            .unwrap_or_else(|| panic!("missing scroll viewport keyed with prefix {prefix:?}"))
    }

    fn note_thumb(rt: &rune::Runtime<App>, scroll_key: &str) -> rune::ElementInfo {
        let area = format!("{scroll_key}-scroll-area");
        rt.elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("thumb") && e.path.split('/').any(|s| s == area))
            .unwrap_or_else(|| panic!("missing scroll bar thumb for {scroll_key:?}"))
    }

    fn note_drag_thumb(rt: &mut rune::Runtime<App>, scroll_key: &str, dy: f32) {
        let thumb = note_thumb(rt, scroll_key);
        assert!(thumb.rect[2] > 0.0 && thumb.rect[3] > 0.0, "scroll bar thumb must be drawn: {:?}", thumb.rect);
        let x = thumb.rect[0] + thumb.rect[2] * 0.5;
        let y0 = thumb.rect[1] + thumb.rect[3] * 0.5;
        rt.pointer_move(x, y0);
        rt.pointer_down(x, y0);
        for step in [0.34, 0.67, 1.0] {
            rt.pointer_move(x, y0 + dy * step);
            rt.frame(1.0 / 60.0);
        }
        rt.pointer_up(x, y0 + dy);
        note_frame(rt);
    }

    fn note_assert_scrollbar_clearance(glyphs: &[&rune::render::Instance], field: [f32; 4], strip: f32, label: &str) {
        let limit = field[0] + field[2] - strip + 0.5;
        let max_right = glyphs.iter().map(|g| g.rect[0] + g.rect[2]).fold(f32::MIN, f32::max);
        assert!(
            max_right <= limit,
            "{label}: glyphs reach {max_right:.2}, overlapping the scroll bar strip (limit {limit:.2}, field right {:.2}, strip {strip:.2})",
            field[0] + field[2]
        );
    }

    fn note_assert_field_clips_below(rt: &rune::Runtime<App>, field: [f32; 4], label: &str) {
        let (left, top, right, bottom) = (field[0], field[1], field[0] + field[2], field[1] + field[3]);
        let mut clipped_below = 0usize;
        for g in rt.instances().iter().filter(|i| note_is_glyph(i)) {
            let Some(node) = rt.spatial_nodes().get(g.spatial_id() as usize) else { continue };
            let c = node.clip;
            let owned = c[0] >= left - 1.0 && c[1] >= top - 1.0 && c[0] < right && c[2] <= right + 1.0 && c[2] > left && c[3] <= bottom + 1.0;
            if !owned {
                continue;
            }
            let rect_bottom = g.rect[1] + g.rect[3];
            if g.rect[1] > bottom + 0.5 {
                clipped_below += 1;
            }
            let visible_bottom = rect_bottom.min(c[3]);
            assert!(
                visible_bottom <= bottom + 0.5,
                "{label}: field glyph has visible bottom {visible_bottom:.2} below field bottom {bottom:.2} (rect {:?}, clip {:?})",
                g.rect,
                c
            );
            if let Some(v) = note_visible(rt, g) {
                assert!(
                    v[1] + v[3] <= bottom + 0.5,
                    "{label}: visible field glyph {v:?} lies below field bottom {bottom:.2}"
                );
            }
        }
        assert!(
            clipped_below > 0,
            "{label}: expected tall note glyphs laid out below the field bottom to exercise clipping"
        );
    }

    fn note_line_count(glyphs: &[&rune::render::Instance], line_h: f32) -> usize {
        let mut ys: Vec<f32> = glyphs.iter().map(|g| g.rect[1] + g.rect[3] * 0.5).collect();
        ys.sort_by(|a, b| a.total_cmp(b));
        let mut lines = 0;
        let mut last = f32::NEG_INFINITY;
        for y in ys {
            if y - last > line_h * 0.6 {
                lines += 1;
                last = y;
            }
        }
        lines
    }

    #[test]
    fn note_text_wraps_and_clips_inside_popovers_and_sidebar() {
        crate::init_headless_process();
        let long_note = format!(
            "Long link:\nhttps://www.tandfonline.com/doi/full/10.1080/07352166.2020.1741785#d1e344\nTest:\n{}",
            "asdf".repeat(25)
        );
        let reply_url = "https://www.tandfonline.com/doi/full/10.1080/07352166.2020.1741785#reply-long-unbroken-segment-0123456789".to_string();
        let tall_note = (0..25)
            .map(|i| format!("line {i:02} https://www.tandfonline.com/doi/full/10.1080/07352166.2020.1741785#d1e344-{}", "asdf".repeat(8)))
            .collect::<Vec<_>>()
            .join("\n");

        let doc = reader_core::Document::from_bytes(note_pdf(), None).expect("open notes pdf");
        let tp = doc.text_page(0).expect("notes pdf text page");
        let quote_rect = line_rects(&tp, 0..tp.chars.len())[0];
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init_headless();
        app.viewport = [1180.0, 900.0];
        app.canvas = [1180.0, 900.0];
        app.scale = 1.0;
        let mut tab = Tab::new(1, std::path::PathBuf::from("notes.pdf"));
        tab.doc = Some(doc.clone());
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, app.viewport, app.scale);
        tab.view.placed = true;
        tab.view.viewport = app.viewport;
        tab.view.vis = crate::tiles::vis_key(&tab.view, app.viewport, app.scale);
        app.tabs = vec![tab];
        app.active = 0;
        let mut rt = rune::Runtime::new(app, crate::view, (1180.0, 900.0), rune::Env::new(false, 1.0));
        let k = crate::chrome::kit(false);
        let line_h = k.ty.ui.line_px();
        let strip = ScrollBarStyle::from_kit(k).strip();
        note_settle(&mut rt);

        // Surface A: a highlight's note popover with a long URL and a long unbroken token,
        // with the token selected (the issue's screenshot).
        rt.update(|s, _| {
            let shape = Shape::Highlight(vec![quote_rect]);
            let r = add(s, 0, Markup { shape: shape.clone(), contents: Some(long_note.clone()), ..mark(shape, 0) }).unwrap();
            s.edit.mk.picked = Some((0, r));
            open_picked_bubble(s);
        });
        note_settle(&mut rt);
        rt.update(|s, _| {
            let start = s.edit.mk.note.text.find("asdf").unwrap();
            let end = start + "asdf".repeat(25).len();
            s.edit.mk.note.set_selection(start, end);
        });
        note_settle(&mut rt);

        let bubble = note_elem(&rt, "note-bubble");
        let field = note_elem(&rt, "note-text");
        let field_rect = field.rect;
        let glyphs = note_glyphs(&rt, field_rect[1], field_rect[1] + field_rect[3], bubble.rect[0]);
        let lines = note_line_count(&glyphs, line_h);
        let max_right = glyphs.iter().map(|g| g.rect[0] + g.rect[2]).fold(f32::MIN, f32::max);
        assert!(
            lines >= 7,
            "note-text must wrap the long URL and long token onto multiple lines: {} lines (glyphs={}, max_right={max_right:.1}, field_right={:.1})",
            lines,
            glyphs.len(),
            field_rect[0] + field_rect[2]
        );
        note_assert_glyphs_within(&glyphs, field_rect[0], field_rect[0] + field_rect[2], "highlight note field glyphs");
        let sel = note_sel_rects(&rt);
        assert!(!sel.is_empty(), "selected token must paint selection rects");
        note_assert_glyphs_within(&sel, field_rect[0], field_rect[0] + field_rect[2], "highlight note selection");
        note_assert_visible_within(&rt, &sel, field_rect, "highlight note selection visible");

        // Clicking the field's padding keeps it open and focused, not closing the bubble.
        let before_note = rt.state.edit.mk.note.text.clone();
        let (click_x, click_y) = (field_rect[0] + 3.0, field_rect[1] + field_rect[3] - 3.0);
        rt.pointer_down(click_x, click_y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(click_x, click_y);
        note_settle(&mut rt);
        assert!(bubble_open(&rt.state), "clicking the note field padding keeps the bubble open");
        assert!(note_elem(&rt, "note-text").focused, "clicking the note field padding focuses note-text");
        assert_eq!(rt.state.edit.mk.note.text, before_note, "clicking the note field padding must not change its text");

        // The same popover with 25 long lines is bounded to 12 lines and scrolls, with scroll
        // bars always shown too.
        rt.set_system_scroll_bars(rune::ScrollBars::Always);
        rt.update(|s, _| {
            s.edit.mk.note.text = tall_note.clone();
            let end = s.edit.mk.note.text.find('\n').unwrap_or(s.edit.mk.note.text.len());
            s.edit.mk.note.set_selection(0, end);
        });
        note_settle(&mut rt);
        let bubble = note_elem(&rt, "note-bubble");
        let field = note_elem(&rt, "note-text");
        let field_box = note_elem(&rt, "note-field");
        assert_eq!(field_box.role, "textbox", "note-field keeps textbox focus on its scrollbar and border");
        let scroll_key = note_scroll_key(&rt, "note-text-scroll-");
        let first_scroll_key = scroll_key.clone();
        let scroll = note_elem(&rt, &scroll_key);
        let max_h = 12.5 * line_h + 16.0;
        assert!(field_box.rect[3] <= max_h, "note field height must stay bounded: {} <= {max_h}", field_box.rect[3]);
        assert!(scroll.rect[3] <= max_h, "note scroll viewport height must stay bounded: {} <= {max_h}", scroll.rect[3]);
        assert!(
            field.rect[3] > scroll.rect[3] + line_h,
            "tall note text must be taller than and scroll inside its viewport: field={:?} scroll={:?}",
            field.rect, scroll.rect
        );
        let visible_glyphs = note_visible_glyphs(&rt, field_box.rect, bubble.rect[0]);
        let tall_raw = note_glyphs(&rt, field_box.rect[1], field_box.rect[1] + field_box.rect[3], bubble.rect[0]);
        assert!(!visible_glyphs.is_empty(), "visible note text glyphs must render inside the bounded field");
        note_assert_glyphs_within(&tall_raw, field_box.rect[0], field_box.rect[0] + field_box.rect[2], "tall note glyphs");
        note_assert_scrollbar_clearance(&tall_raw, field_box.rect, strip, "tall note glyphs");
        note_assert_field_clips_below(&rt, field_box.rect, "tall note field");
        note_assert_visible_within(&rt, &visible_glyphs, field_box.rect, "tall note visible glyphs");
        let sel = note_sel_rects(&rt);
        assert!(!sel.is_empty(), "tall note selection must paint selection rects");
        note_assert_glyphs_within(&sel, field_box.rect[0], field_box.rect[0] + field_box.rect[2], "tall note selection");
        note_assert_scrollbar_clearance(&sel, field_box.rect, strip, "tall note selection");
        note_assert_visible_within(&rt, &sel, field_box.rect, "tall note selection visible");

        // Dragging the always-shown scrollbar thumb scrolls the popover's note while keeping
        // note-text focused (the role="textbox" field owns the strip and the border press).
        rt.update(|_, tx| tx.focus("note-text", false));
        note_settle(&mut rt);
        assert!(note_elem(&rt, "note-text").focused, "note-text focused before popover scrollbar drag");
        let before_drag_scroll = rt.scroll_offset_f64(&scroll_key).expect("note text scroll offset").1;
        let before_drag_text = rt.state.edit.mk.note.text.clone();
        assert!(note_thumb(&rt, &scroll_key).opacity > 0.9, "always-shown popover scroll bar thumb must be visible");
        note_drag_thumb(&mut rt, &scroll_key, 32.0);
        note_settle(&mut rt);
        let after_drag_scroll = rt.scroll_offset_f64(&scroll_key).expect("note text scroll offset").1;
        assert!(
            after_drag_scroll > before_drag_scroll + 1.0,
            "dragging note scrollbar thumb scrolls note-text: {before_drag_scroll} -> {after_drag_scroll}"
        );
        assert!(note_elem(&rt, "note-text").focused, "dragging note popover scrollbar thumb keeps note-text focused");
        assert!(bubble_open(&rt.state), "dragging note popover scrollbar thumb keeps the bubble open");
        assert_eq!(rt.state.edit.mk.note.text, before_drag_text, "dragging note scrollbar thumb must not edit text");

        // Surface B: switch in one update from the scrolled highlight bubble to a tall sticky
        // note's popover with its own text and a reply holding a long URL. Its per-annotation
        // scroll viewport starts at the top instead of keeping Note A's scroll offset.
        rt.update(|s, _| {
            let shape = Shape::Note([360.0, 300.0]);
            let r = add(s, 0, Markup { shape: shape.clone(), contents: Some(tall_note.clone()), ..mark(shape.clone(), 0) }).unwrap();
            let _reply = add(s, 0, Markup { shape, contents: Some(reply_url.clone()), in_reply_to: Some(r), ..mark(Shape::Note([360.0, 300.0]), 1) }).unwrap();
            s.edit.mk.picked = Some((0, r));
            open_picked_bubble(s);
        });
        note_settle(&mut rt);
        let sticky_scroll_key = note_scroll_key(&rt, "note-text-scroll-");
        assert_ne!(sticky_scroll_key, first_scroll_key, "each picked annotation must have its own note scroll key");
        let sticky_scroll_max = rt.scroll_max_f64(&sticky_scroll_key).expect("sticky note scroll max").1;
        assert!(sticky_scroll_max > 0.0, "the switched-to sticky note must be tall enough to scroll: max={sticky_scroll_max}");
        let sticky_scroll_offset = rt.scroll_offset_f64(&sticky_scroll_key).expect("sticky note scroll offset").1;
        assert!(
            sticky_scroll_offset.abs() < 0.01,
            "switching directly between scrolled note bubbles must reset Note B to the top: offset={sticky_scroll_offset}, max={sticky_scroll_max}"
        );
        let doc_list = rt.state.tab().unwrap().doc.as_ref().unwrap().annots(0);
        let sticky_idx = doc_list
            .iter()
            .find(|a| a.subtype == "Text" && a.contents.as_deref() == Some(tall_note.as_str()))
            .expect("sticky note listed")
            .index;
        assert!(
            doc_list.iter().any(|a| a.subtype == "Text" && a.contents.as_deref() == Some(reply_url.as_str()) && a.reply_to == Some(sticky_idx)),
            "reply annotation exists and replies to the sticky note"
        );
        let sticky_note = crate::edit::notes::note(&rt.state, 0, sticky_idx).expect("sticky note note()");
        assert_eq!(sticky_note.replies.len(), 1, "reply must list under the sticky note");

        let bubble = note_elem(&rt, "note-bubble");
        let field_box = note_elem(&rt, "note-field");
        let done = note_elem(&rt, "note-done");
        let bubble_glyphs: Vec<_> = rt
            .instances()
            .iter()
            .filter(|i| {
                note_is_glyph(i)
                    && (i.rect[1] + i.rect[3] * 0.5) >= bubble.rect[1] - 0.5
                    && (i.rect[1] + i.rect[3] * 0.5) <= bubble.rect[1] + bubble.rect[3] + 0.5
                    && (i.rect[0] + i.rect[2] * 0.5) >= bubble.rect[0] - 0.5
            })
            .collect();
        let field_bottom = field_box.rect[1] + field_box.rect[3];
        let reply_glyphs: Vec<_> = bubble_glyphs
            .iter()
            .copied()
            .filter(|g| {
                let cy = g.rect[1] + g.rect[3] * 0.5;
                cy > field_bottom && cy < done.rect[1]
            })
            .collect();
        assert!(!reply_glyphs.is_empty(), "reply text glyphs must render between the field and actions");
        note_assert_glyphs_within(&bubble_glyphs, bubble.rect[0], bubble.rect[0] + bubble.rect[2], "sticky note bubble glyphs");

        // Surface C: the notes sidebar's displayed note body and long highlight quote, then inline editing.
        rt.update(|s, _| close_bubble(s));
        note_settle(&mut rt);
        rt.update(|s, _| {
            s.edit.mk.picked = None;
            s.edit.nt.hover = None;
            crate::edit::notes::toggle(s);
        });
        note_settle(&mut rt);
        let sidebar = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("notes") && e.role == "complementary")
            .expect("notes sidebar shown");
        let hl_idx = rt.state.tab().unwrap().doc.as_ref().unwrap().annots(0).iter().find(|a| a.subtype == "Highlight" && a.contents.as_deref() == Some(long_note.as_str())).expect("highlight listed").index;
        let quote = crate::edit::notes::note(&rt.state, 0, hl_idx).and_then(|n| n.quote).unwrap_or_default();
        assert!(quote.contains("tandfonline"), "highlight note must carry the long quote; got {quote:?}");
        let side_glyphs = note_glyphs(&rt, sidebar.rect[1], sidebar.rect[1] + sidebar.rect[3], sidebar.rect[0] + 4.0);
        assert!(!side_glyphs.is_empty(), "sidebar must show note glyphs");
        note_assert_glyphs_within(&side_glyphs, sidebar.rect[0], sidebar.rect[0] + sidebar.rect[2], "notes sidebar glyphs");

        rt.update(|s, _| {
            s.edit.nt.editing = Some((0, hl_idx));
            s.edit.nt.text = TextEdit::new(long_note.clone());
        });
        note_settle(&mut rt);
        rt.update(|s, _| {
            let start = s.edit.nt.text.text.find("asdf").unwrap();
            let end = start + "asdf".repeat(25).len();
            s.edit.nt.text.set_selection(start, end);
        });
        rt.update(|_, tx| tx.focus("note-row-text", false));
        note_settle(&mut rt);
        let row_box = note_elem(&rt, "note-row-field");
        let row_field = note_elem(&rt, "note-row-text");
        let row_scroll = note_elem(&rt, "note-row-scroll");
        assert!(row_scroll.rect[3] <= max_h, "inline note scroll viewport height must stay bounded: {} <= {max_h}", row_scroll.rect[3]);
        let row_glyphs = note_glyphs(&rt, row_field.rect[1], row_field.rect[1] + row_field.rect[3], row_box.rect[0]);
        let row_lines = note_line_count(&row_glyphs, line_h);
        assert!(row_lines >= 7, "inline note editor must wrap long URL and token: {} lines", row_lines);
        note_assert_glyphs_within(&row_glyphs, row_box.rect[0], row_box.rect[0] + row_box.rect[2], "inline note editor glyphs");
        let sel = note_sel_rects(&rt);
        assert!(!sel.is_empty(), "inline note selection must paint selection rects");
        note_assert_glyphs_within(&sel, row_box.rect[0], row_box.rect[0] + row_box.rect[2], "inline note selection");
        note_assert_visible_within(&rt, &sel, row_box.rect, "inline note selection visible");

        // Clicking the inline field's padding keeps editing and does not commit.
        let before_text = rt.state.edit.nt.text.text.clone();
        let (click_x, click_y) = (row_box.rect[0] + 3.0, row_box.rect[1] + row_box.rect[3] - 3.0);
        rt.pointer_down(click_x, click_y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(click_x, click_y);
        note_settle(&mut rt);
        assert_eq!(rt.state.edit.nt.editing, Some((0, hl_idx)), "clicking the inline editor padding must not blur or commit it");
        assert_eq!(rt.state.edit.nt.text.text, before_text, "clicking the inline editor padding must not change its text");

        // The same sidebar inline editor with 25 long lines is bounded to 12 lines and scrolls.
        rt.update(|s, _| {
            s.edit.nt.text.text = tall_note.clone();
            let end = s.edit.nt.text.text.find('\n').unwrap_or(s.edit.nt.text.text.len());
            s.edit.nt.text.set_selection(0, end);
        });
        rt.update(|_, tx| tx.focus("note-row-text", false));
        note_settle(&mut rt);
        let row_box = note_elem(&rt, "note-row-field");
        assert_eq!(row_box.role, "textbox", "note-row-field keeps textbox focus on its scrollbar and border");
        let row_field = note_elem(&rt, "note-row-text");
        let row_scroll = note_elem(&rt, "note-row-scroll");
        assert!(row_box.rect[3] <= max_h, "inline note field height must stay bounded: {} <= {max_h}", row_box.rect[3]);
        assert!(row_scroll.rect[3] <= max_h, "inline note scroll viewport height must stay bounded: {} <= {max_h}", row_scroll.rect[3]);
        assert!(
            row_field.rect[3] > row_scroll.rect[3] + line_h,
            "tall inline note text must be taller than and scroll inside its viewport: field={:?} scroll={:?}",
            row_field.rect, row_scroll.rect
        );
        let visible = note_visible_glyphs(&rt, row_box.rect, row_box.rect[0]);
        let raw = note_glyphs(&rt, row_box.rect[1], row_box.rect[1] + row_box.rect[3], row_box.rect[0]);
        assert!(!visible.is_empty(), "inline note editor must render visible glyphs");
        note_assert_glyphs_within(&raw, row_box.rect[0], row_box.rect[0] + row_box.rect[2], "tall inline note glyphs");
        note_assert_scrollbar_clearance(&raw, row_box.rect, strip, "tall inline note glyphs");
        note_assert_field_clips_below(&rt, row_box.rect, "tall inline note field");
        note_assert_visible_within(&rt, &visible, row_box.rect, "tall inline note visible glyphs");
        let sel = note_sel_rects(&rt);
        assert!(!sel.is_empty(), "tall inline note selection must paint selection rects");
        note_assert_glyphs_within(&sel, row_box.rect[0], row_box.rect[0] + row_box.rect[2], "tall inline note selection");
        note_assert_scrollbar_clearance(&sel, row_box.rect, strip, "tall inline note selection");
        note_assert_visible_within(&rt, &sel, row_box.rect, "tall inline note selection visible");

        // Dragging the sidebar editor's scrollbar thumb scrolls it without blurring the field or
        // committing/closing the inline editor.
        let before_edit_scroll = rt.scroll_offset_f64("note-row-scroll").expect("inline note scroll offset").1;
        let before_edit_text = rt.state.edit.nt.text.text.clone();
        let before_annot = rt
            .state
            .tab()
            .unwrap()
            .doc
            .as_ref()
            .unwrap()
            .annots(0)
            .iter()
            .find(|a| a.index == hl_idx)
            .and_then(|a| a.contents.clone());
        assert!(note_thumb(&rt, "note-row-scroll").opacity > 0.9, "always-shown sidebar scroll bar thumb must be visible");
        note_drag_thumb(&mut rt, "note-row-scroll", 28.0);
        note_settle(&mut rt);
        let after_edit_scroll = rt.scroll_offset_f64("note-row-scroll").expect("inline note scroll offset").1;
        assert!(
            after_edit_scroll > before_edit_scroll + 1.0,
            "dragging sidebar scrollbar thumb scrolls inline note: {before_edit_scroll} -> {after_edit_scroll}"
        );
        assert_eq!(rt.state.edit.nt.editing, Some((0, hl_idx)), "dragging sidebar scrollbar thumb must not blur/commit the inline editor");
        assert_eq!(rt.state.edit.nt.text.text, before_edit_text, "dragging sidebar scrollbar thumb must not modify the note text");
        let after_annot = rt
            .state
            .tab()
            .unwrap()
            .doc
            .as_ref()
            .unwrap()
            .annots(0)
            .iter()
            .find(|a| a.index == hl_idx)
            .and_then(|a| a.contents.clone());
        assert_eq!(after_annot, before_annot, "dragging sidebar scrollbar thumb must not commit the note annotation");

        // A press 0.2 pt inside the inline field's 1 pt border keeps the editor open and focused.
        let row_box = note_elem(&rt, "note-row-field");
        let border_x = row_box.rect[0] + 0.2;
        let border_y = row_box.rect[1] + row_box.rect[3] * 0.5;
        rt.pointer_down(border_x, border_y);
        rt.frame(1.0 / 60.0);
        rt.pointer_up(border_x, border_y);
        note_settle(&mut rt);
        assert_eq!(
            rt.state.edit.nt.editing,
            Some((0, hl_idx)),
            "clicking 0.2 pt inside note-row-field's border must not blur or close the inline editor"
        );
        assert!(note_elem(&rt, "note-row-text").focused, "note-row-text remains focused after border press");
        assert_eq!(rt.state.edit.nt.text.text, before_edit_text, "border press must not change the inline note text");

        // Surface D: the hover preview card over the page.
        rt.update(|s, _| {
            s.edit.nt.editing = None;
            if crate::edit::notes::shown(s) {
                crate::edit::notes::toggle(s);
            }
            s.edit.nt.hover = Some((0, sticky_idx));
        });
        note_settle(&mut rt);
        let preview = note_elem(&rt, "note-preview");
        let preview_glyphs = note_glyphs(&rt, preview.rect[1], preview.rect[1] + preview.rect[3], preview.rect[0]);
        assert!(!preview_glyphs.is_empty(), "hover preview must draw the note text");
        note_assert_glyphs_within(&preview_glyphs, preview.rect[0], preview.rect[0] + preview.rect[2], "hover preview glyphs");

        // A height-clamped popover (mid-page highlight at y = 350 in H = 700, and the same
        // spot in a small H = 360 window) shrinks the field and keeps note-done inside the
        // popover content instead of pinning the field at its 12-line maximum and pushing the
        // actions past markup-note-content's bottom.
        let natural_field_max = 12.0 * line_h + 12.0;
        rt.update(|s, _| {
            s.edit.nt.hover = None;
            if bubble_open(s) {
                close_bubble(s);
            }
        });
        note_settle(&mut rt);
        for (h, target_y) in [(700.0_f32, 350.0_f32), (360.0, 350.0)] {
            rt.set_viewport((1180.0, h), 1.0);
            rt.invalidate();
            note_frame(&mut rt);
            let py = {
                let t = rt.state.tab().unwrap();
                let r = t.view.layout.page_rect(0);
                (target_y - rt.state.canvas_at[1] - r.y0 + t.view.scroll[1]) / t.view.layout.zoom
            } as f64;
            rt.update(|s, _| {
                let hl = Shape::Highlight(vec![[120.0, py, 200.0, py + 14.0]]);
                let r = add(s, 0, Markup { shape: hl.clone(), contents: Some(tall_note.clone()), ..mark(hl, 0) }).unwrap();
                let _ = add(s, 0, Markup { shape: Shape::Note([360.0, py]), contents: Some(reply_url.clone()), in_reply_to: Some(r), ..mark(Shape::Note([360.0, py]), 1) }).unwrap();
                s.edit.mk.picked = Some((0, r));
                open_picked_bubble(s);
            });
            note_settle(&mut rt);
            let content = note_elem(&rt, "markup-note-content");
            let bubble = note_elem(&rt, "note-bubble");
            let field = note_elem(&rt, "note-field");
            let done = note_elem(&rt, "note-done");
            let scroll_key = note_scroll_key(&rt, "note-text-scroll-");
            let scroll = note_elem(&rt, &scroll_key);
            let content_bottom = content.rect[1] + content.rect[3];
            let done_bottom = done.rect[1] + done.rect[3];
            let window_bottom = h - 8.0;
            assert!(
                field.rect[3] < natural_field_max - 1.0,
                "H={h}: constrained popover field must shrink below its 12-line maximum {natural_field_max:.1}: field={:?} content={:?}",
                field.rect,
                content.rect
            );
            assert!(
                field.rect[3] >= 72.0 - 0.5 && (field.rect[3] - scroll.rect[3]).abs() <= 1.0,
                "H={h}: clamped field must track its scroll viewport down to its 72 pt floor: field={:?} scroll={:?}",
                field.rect,
                scroll.rect
            );
            assert!(
                done_bottom <= content_bottom + 0.5,
                "H={h}: note-done bottom {done_bottom:.2} must stay inside markup-note-content bottom {content_bottom:.2} (content={:?}, bubble={:?}, field={:?}, done={:?})",
                content.rect,
                bubble.rect,
                field.rect,
                done.rect
            );
            assert!(
                content_bottom <= window_bottom + 0.5,
                "H={h}: clamped popover content bottom {content_bottom:.2} must stay inside the window ({window_bottom:.2})"
            );
        }
    }
}

#[cfg(all(test, feature = "fs"))]
mod text_mark_tests {
    use super::*;
    use reader_ops::edit::{EditDoc, SaveOptions};
    use rune::{Key, KeyEvent, Mods, Runtime};

    /// A one-page PDF with three lines of text drawn upright as displayed at `/Rotate rotate`.
    fn text_pdf(rotate: u16) -> Vec<u8> {
        let tm = match rotate {
            90 => "0 1 -1 0 100 72",
            180 => "-1 0 0 -1 540 100",
            270 => "0 -1 1 0 512 720",
            _ => "1 0 0 1 72 692",
        };
        let body = format!(
            "BT /F1 12 Tf {tm} Tm (Alpha bravo charlie delta echo foxtrot) Tj 0 -18 Td (Golf hotel india juliet kilo lima) Tj 0 -18 Td (Mike november oscar papa) Tj ET\n"
        );
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {rotate} /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>"),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        ];
        let mut out = String::from("%PDF-1.7\n");
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let x = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|o| out += &format!("{o:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
        out.into_bytes()
    }

    struct Bench {
        rt: Runtime<App>,
        dir: std::path::PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn build_pdf(objs: &[String]) -> Vec<u8> {
        let mut out = String::from("%PDF-1.7\n");
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let x = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|o| out += &format!("{o:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
        out.into_bytes()
    }

    fn tight_pdf() -> Vec<u8> {
        let body = "BT /F1 12 Tf 1 0 0 1 72 692 Tm (Alpha bravo charlie delta echo foxtrot) Tj 0 -14.4 Td (Golf hotel india juliet kilo lima) Tj 0 -14.4 Td (Mike november oscar papa quebec) Tj ET\n";
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ])
    }

    /// Two lines of Hebrew text via `/ToUnicode` so both `TextLine`s have `rtl == true`.
    fn rtl_pdf() -> Vec<u8> {
        let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Hebrew-Test def /CMapType 2 def\n1 begincodespacerange <00> <FF> endcodespacerange\n6 beginbfchar\n<41> <05D0>\n<42> <05D1>\n<43> <05D2>\n<44> <05D3>\n<45> <05D4>\n<46> <05D5>\nendbfchar\nendcmap CMapName currentdict /CMap defineresource pop end end";
        let body = "BT /F1 12 Tf 1 0 0 1 72 692 Tm (ABCDEF ABCDEF ABCDEF) Tj 0 -18 Td (FEDCBA FEDCBA FEDCBA) Tj ET\n";
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 6 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
        ])
    }

    impl Bench {
        fn new(name: &str, rotate: u16) -> Self {
            Self::of(&format!("{name}-{rotate}"), text_pdf(rotate))
        }

        fn of(name: &str, pdf: Vec<u8>) -> Self {
            crate::init_headless_process();
            let dir = std::env::temp_dir().join(format!("reader-markup-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("page.pdf");
            std::fs::write(&path, pdf).unwrap();
            let mut rt = crate::build_headless_app((1180.0, 1000.0)).headless_runtime((1180.0, 1000.0), rune::Env::new(false, 1.0));
            rt.update(|s, _| {
                s.bench = true;
                s.tabs.clear();
                s.open_path(path);
                set_tool(s, Tool::Select);
            });
            let mut b = Self { rt, dir };
            b.settle();
            b
        }

        fn settle(&mut self) {
            self.rt.invalidate();
            (0..3).for_each(|_| {
                self.rt.frame(1.0 / 60.0);
            });
        }

        fn tp(&self) -> std::sync::Arc<reader_core::TextPage> {
            self.rt.state.tab().unwrap().doc.as_ref().unwrap().text_page(0).unwrap()
        }

        /// Caret range of the first word matching `word`.
        fn word_range(&self, word: &str) -> std::ops::Range<usize> {
            let tp = self.tp();
            tp.words
                .iter()
                .find(|w| tp.chars[w.chars.clone()].iter().map(|c| c.c).collect::<String>() == word)
                .unwrap_or_else(|| panic!("missing word {word:?}"))
                .chars
                .clone()
        }

        fn word_rect(&self, word: &str) -> [f64; 4] {
            let tp = self.tp();
            line_rects(&tp, self.word_range(word))[0]
        }

        fn add_picked(&mut self, m: Markup) -> Ref {
            let mut out = None;
            self.rt.update(|s, _| {
                let r = add(s, 0, m).unwrap();
                s.edit.mk.picked = Some((0, r));
                out = Some(r);
            });
            self.settle();
            out.unwrap()
        }

        fn window(&self, pt: [f64; 2]) -> (f32, f32) {
            let s = &self.rt.state;
            let v = &s.tab().unwrap().view;
            let p = v.layout.to_view(0, Point::new(pt[0] as f32, pt[1] as f32));
            (s.canvas_at[0] + p.x - v.scroll[0], s.canvas_at[1] + p.y - v.scroll[1])
        }

        fn hold(&mut self, from: [f64; 2], to: [f64; 2]) {
            let ((x0, y0), (x1, y1)) = (self.window(from), self.window(to));
            self.rt.pointer_down(x0, y0);
            self.rt.frame(1.0 / 60.0);
            self.rt.pointer_move((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            self.rt.pointer_move(x1, y1);
            self.rt.frame(1.0 / 60.0);
        }

        fn drag(&mut self, from: [f64; 2], to: [f64; 2]) {
            self.hold(from, to);
            let (x, y) = self.window(to);
            self.rt.pointer_up(x, y);
            self.settle();
        }

        fn doc(&self) -> &EditDoc {
            &self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc
        }

        fn undos(&self) -> usize {
            self.doc().history().len()
        }

        fn markup_of(&self, r: Ref) -> Markup {
            annots::list(self.doc(), 0).unwrap().into_iter().find(|a| a.annot == r).unwrap().markup.unwrap()
        }

        fn raw_nums(&self, r: Ref, key: &[u8]) -> Vec<f64> {
            let d = self.doc().get_dict(r).unwrap();
            d.get(key).unwrap().as_array().unwrap().iter().map(|o| o.as_f64().unwrap()).collect()
        }

        fn ap_ref(&self, r: Ref) -> Ref {
            let d = self.doc().get_dict(r).unwrap();
            d.get(b"AP").unwrap().as_dict().unwrap().get(b"N").unwrap().as_ref().unwrap()
        }
    }

    fn mid_y(r: [f64; 4]) -> f64 {
        (r[1] + r[3]) / 2.0
    }

    fn left(r: [f64; 4]) -> [f64; 2] {
        [r[0], mid_y(r)]
    }

    fn right(r: [f64; 4]) -> [f64; 2] {
        [r[2], mid_y(r)]
    }

    #[test]
    fn text_mark_handles_drag_start_end_cross_and_undo_redo() {
        let mut b = Bench::new("handles", 0);
        let tp = b.tp();
        let bravo = b.word_range("bravo");
        let delta = b.word_range("delta");
        let init = line_rects(&tp, bravo.start..delta.end);
        let color = [0.2, 0.7, 0.4];
        let r = b.add_picked(Markup {
            shape: Shape::Highlight(init.clone()),
            color,
            opacity: 0.45,
            contents: Some("keep me".into()),
            ..Markup::default()
        });
        assert!(b.rt.find("mark-start").is_some() && b.rt.find("mark-end").is_some());
        let orig_quads = b.raw_nums(r, b"QuadPoints");
        let orig_rect = b.raw_nums(r, b"Rect");
        let orig_ap = b.ap_ref(r);
        let base_undos = b.undos();

        // Drag end handle onto the second line ("india"): one undo step, 2 lines, metadata kept, AP rebuilt.
        let india = b.word_range("india");
        let india_r = b.word_rect("india");
        let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
        b.drag(right(cur[0]), right(india_r));
        assert_eq!(b.undos(), base_undos + 1);
        let after_end = b.markup_of(r);
        let want_end = line_rects(&tp, bravo.start..india.end);
        assert_eq!(want_end.len(), 2);
        assert!(same_lines(mark_lines(&after_end).unwrap(), &want_end), "got {:?}, want {want_end:?}", mark_lines(&after_end));
        assert_eq!(after_end.contents.as_deref(), Some("keep me"));
        assert!((after_end.opacity - 0.45).abs() < 0.002);
        assert!(after_end.color.iter().zip(color).all(|(a, c)| (a - c).abs() < 0.002));
        assert_eq!(b.raw_nums(r, b"QuadPoints").len(), 16);
        assert_ne!(b.ap_ref(r), orig_ap);
        let end_quads = b.raw_nums(r, b"QuadPoints");

        // Undo restores exact original /QuadPoints and /Rect; redo restores the stretched ones.
        b.rt.update(|s, _| crate::edit::undo(s));
        b.settle();
        assert_eq!(b.raw_nums(r, b"QuadPoints"), orig_quads);
        assert_eq!(b.raw_nums(r, b"Rect"), orig_rect);
        b.rt.update(|s, _| crate::edit::redo(s));
        b.settle();
        assert_eq!(b.raw_nums(r, b"QuadPoints"), end_quads);

        // Drag start handle inward to "charlie".
        let charlie = b.word_range("charlie");
        let charlie_r = b.word_rect("charlie");
        let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
        b.drag(left(cur[0]), left(charlie_r));
        assert_eq!(b.undos(), base_undos + 2);
        let want_start = line_rects(&tp, charlie.start..india.end);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want_start));

        // Cross start handle past the end handle onto line 3 ("oscar"): anchor stays at india.end.
        let oscar = b.word_range("oscar");
        let oscar_r = b.word_rect("oscar");
        let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
        b.drag(left(cur[0]), right(oscar_r));
        assert_eq!(b.undos(), base_undos + 3);
        let want_cross = line_rects(&tp, india.end..oscar.end);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want_cross), "got {:?}, want {want_cross:?}", mark_lines(&b.markup_of(r)));
    }

    #[test]
    fn text_mark_handle_cancel_and_return_to_start_leave_annot_untouched() {
        let mut b = Bench::new("cancel", 0);
        let tp = b.tp();
        let bravo = b.word_range("bravo");
        let charlie = b.word_range("charlie");
        let init = line_rects(&tp, bravo.start..charlie.end);
        let r = b.add_picked(Markup { shape: Shape::Highlight(init), ..Markup::default() });
        let orig_quads = b.raw_nums(r, b"QuadPoints");
        let orig_ap = b.ap_ref(r);
        let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
        let echo_r = b.word_rect("echo");

        // A second mark on line 2 checks that releasing a cancelled drag over it does not click it.
        let golf = b.word_range("Golf");
        let golf_r = b.word_rect("Golf");
        let r2 = b.add_picked(Markup { shape: Shape::Highlight(line_rects(&tp, golf)), ..Markup::default() });
        b.rt.update(|s, _| s.edit.mk.picked = Some((0, r)));
        b.settle();
        let base_undos = b.undos();

        // Esc mid-drag cancels via Rune's drag cancel: keeps `r` picked, leaves it untouched, and
        // releasing over `r2` does not pick `r2`.
        b.hold(right(cur[0]), right(echo_r));
        assert!(dragging(&b.rt.state));
        b.rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        b.settle();
        assert!(!dragging(&b.rt.state));
        assert_eq!(b.rt.state.edit.mk.picked, Some((0, r)));
        let (x, y) = b.window([(golf_r[0] + golf_r[2]) / 2.0, mid_y(golf_r)]);
        b.rt.pointer_up(x, y);
        b.settle();
        assert_eq!(b.rt.state.edit.mk.picked, Some((0, r)), "release after Esc must not click r2");
        assert_eq!(b.undos(), base_undos);
        assert_eq!(b.raw_nums(r, b"QuadPoints"), orig_quads);
        assert_eq!(b.ap_ref(r), orig_ap);

        // Delete mid-drag removes `r2`, clears dragging, and swallows the release over `r`.
        b.rt.update(|s, _| s.edit.mk.picked = Some((0, r2)));
        b.settle();
        let r2_cur = mark_lines(&b.markup_of(r2)).unwrap().clone();
        b.hold(right(r2_cur[0]), right(echo_r));
        assert!(dragging(&b.rt.state));
        b.rt.key(KeyEvent { key: Key::Delete, mods: Mods::default() });
        b.settle();
        assert!(!dragging(&b.rt.state));
        let (x, y) = b.window([(cur[0][0] + cur[0][2]) / 2.0, mid_y(cur[0])]);
        b.rt.pointer_up(x, y);
        b.settle();
        assert_eq!(b.rt.state.edit.mk.picked, None, "release after Delete mid-drag must not pick r");
        let base_undos = b.undos();

        // Dragging away and returning to the starting caret commits nothing (no rounding churn).
        b.rt.update(|s, _| s.edit.mk.picked = Some((0, r)));
        b.settle();
        let (x0, y0) = b.window(right(cur[0]));
        let (x1, y1) = b.window(right(echo_r));
        b.rt.pointer_down(x0, y0);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(x1, y1);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(x0, y0);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(x0, y0);
        b.settle();
        assert_eq!(b.undos(), base_undos);
        assert_eq!(b.raw_nums(r, b"QuadPoints"), orig_quads);
    }

    #[test]
    fn text_mark_handles_keep_underline_strikeout_squiggly_and_pick_nearer_on_short_mark() {
        let mut b = Bench::new("kinds", 0);
        let tp = b.tp();
        let bravo = b.word_range("bravo");
        let hotel = b.word_range("hotel");
        let hotel_r = b.word_rect("hotel");
        let init = line_rects(&tp, bravo.clone());
        let want = line_rects(&tp, bravo.start..hotel.end);

        for make in [Shape::Underline, Shape::StrikeOut, Shape::Squiggly] {
            let r = b.add_picked(Markup { shape: make(init.clone()), ..Markup::default() });
            let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
            b.drag(right(cur[0]), right(hotel_r));
            let got = b.markup_of(r);
            assert_eq!(std::mem::discriminant(&got.shape), std::mem::discriminant(&make(Vec::new())));
            assert!(same_lines(mark_lines(&got).unwrap(), &want));
        }

        // Single-character mark: clicking its start handle grabs start, not end.
        let one = line_rects(&tp, bravo.start..bravo.start + 1);
        let r = b.add_picked(Markup { shape: Shape::Highlight(one), ..Markup::default() });
        let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
        let alpha = b.word_range("Alpha");
        let alpha_r = b.word_rect("Alpha");
        b.drag(left(cur[0]), left(alpha_r));
        let want_left = line_rects(&tp, alpha.start..bravo.start + 1);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want_left));
    }

    #[test]
    fn text_mark_handles_work_on_rotated_pages() {
        for rotate in [90, 180, 270] {
            let mut b = Bench::new("rot", rotate);
            let tp = b.tp();
            let bravo = b.word_range("bravo");
            let charlie = b.word_range("charlie");
            let hotel = b.word_range("hotel");
            let hotel_r = b.word_rect("hotel");
            let init = line_rects(&tp, bravo.start..charlie.end);
            let r = b.add_picked(Markup { shape: Shape::Highlight(init), ..Markup::default() });
            let orig_quads = b.raw_nums(r, b"QuadPoints");
            let orig_ap = b.ap_ref(r);

            let cur = mark_lines(&b.markup_of(r)).unwrap().clone();
            b.drag(right(cur[0]), right(hotel_r));
            let want = line_rects(&tp, bravo.start..hotel.end);
            assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want), "rotate={rotate}: got {:?}, want {want:?}", mark_lines(&b.markup_of(r)));
            assert_eq!(b.raw_nums(r, b"QuadPoints").len(), 16, "rotate={rotate}");
            assert_ne!(b.ap_ref(r), orig_ap, "rotate={rotate}");

            // Round-trip through save and reopen keeps the rotated page's user-space /QuadPoints.
            let bytes = b.doc().to_bytes(&SaveOptions { new_file: true, ..Default::default() }).unwrap();
            let reopened = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).unwrap();
            let saved = annots::list(&reopened, 0).unwrap().pop().unwrap().markup.unwrap();
            assert!(same_lines(mark_lines(&saved).unwrap(), &want), "rotate={rotate} after save");

            // Undo restores exact original /QuadPoints.
            b.rt.update(|s, _| crate::edit::undo(s));
            b.settle();
            assert_eq!(b.raw_nums(r, b"QuadPoints"), orig_quads, "rotate={rotate} undo");
        }
    }

    #[test]
    fn text_mark_knob_drag_stays_on_line_and_ignores_jitter() {
        let mut b = Bench::of("knob", tight_pdf());
        let tp = b.tp();
        let golf = b.word_range("Golf");
        let hotel = b.word_range("hotel");
        let india = b.word_range("india");
        let kilo = b.word_range("kilo");
        let r = b.add_picked(Markup { shape: Shape::Highlight(line_rects(&tp, hotel.start..india.end)), ..Markup::default() });
        let base_undos = b.undos();

        // 1 px jitter on the end knob (which sits inside line 3 at 14.4 pt leading) does nothing.
        let (kx, ky) = b.rt.find("mark-end").expect("mark-end knob");
        b.rt.pointer_down(kx, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(kx + 1.0, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(kx + 1.0, ky);
        b.settle();
        assert_eq!(b.undos(), base_undos);

        // Dragging the end knob horizontally to "kilo" stays on line 2 instead of jumping to line 3.
        let (kx, ky) = b.rt.find("mark-end").expect("mark-end knob");
        let (tx, _) = b.window(right(b.word_rect("kilo")));
        b.rt.pointer_down(kx, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(tx, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(tx, ky);
        b.settle();
        assert_eq!(b.undos(), base_undos + 1);
        let want_end = line_rects(&tp, hotel.start..kilo.end);
        assert_eq!(want_end.len(), 1);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want_end), "got {:?}", mark_lines(&b.markup_of(r)));

        // Dragging the start knob horizontally to "Golf" stays on line 2 instead of jumping to line 1.
        let (sx, sy) = b.rt.find("mark-start").expect("mark-start knob");
        let (gx, _) = b.window(left(b.word_rect("Golf")));
        b.rt.pointer_down(sx, sy);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(gx, sy);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(gx, sy);
        b.settle();
        assert_eq!(b.undos(), base_undos + 2);
        let want_start = line_rects(&tp, golf.start..kilo.end);
        assert_eq!(want_start.len(), 1);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want_start), "got {:?}", mark_lines(&b.markup_of(r)));

        // Dragging the end knob away and returning to the exact press point commits nothing.
        let (kx, ky) = b.rt.find("mark-end").expect("mark-end knob");
        b.rt.pointer_down(kx, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(kx - 40.0, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(kx, ky);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(kx, ky);
        b.settle();
        assert_eq!(b.undos(), base_undos + 2);
    }

    #[test]
    fn text_mark_handles_preserve_multiline_rtl() {
        let mut b = Bench::of("rtl", rtl_pdf());
        let tp = b.tp();
        assert_eq!(tp.lines.len(), 2);
        assert!(tp.lines[0].rtl && tp.lines[1].rtl, "expected two RTL lines");
        let (l0, l1) = (tp.lines[0].chars.clone(), tp.lines[1].chars.clone());
        let start = l0.start + 3;
        let end = l1.start + 6;
        let init = line_rects(&tp, start..end);
        assert_eq!(init.len(), 2);
        let r = b.add_picked(Markup { shape: Shape::Highlight(init.clone()), ..Markup::default() });

        // Start handle sits on the first line's right edge; end handle on the last line's left edge.
        let (sx, _) = b.rt.find("mark-start").expect("mark-start");
        let (ex, ey) = b.rt.find("mark-end").expect("mark-end");
        assert!((sx - b.window(right(init[0])).0).abs() < 2.0, "RTL start handle should be on right");
        assert!((ex - b.window(left(init[1])).0).abs() < 2.0, "RTL end handle should be on left");

        // Dragging the end handle further left along line 2 extends the mark and keeps line 1.
        let target = l1.start + 12;
        let target_r = line_rects(&tp, target - 1..target)[0];
        let (tx, _) = b.window(left(target_r));
        b.rt.pointer_down(ex, ey);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_move(tx, ey);
        b.rt.frame(1.0 / 60.0);
        b.rt.pointer_up(tx, ey);
        b.settle();
        let want = line_rects(&tp, start..target);
        assert_eq!(want.len(), 2);
        assert!(same_lines(mark_lines(&b.markup_of(r)).unwrap(), &want), "got {:?}, want {want:?}", mark_lines(&b.markup_of(r)));
    }

    #[test]
    fn floating_pills_have_concentric_capsule_corners() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn check_concentric(rt: &rune::Runtime<App>, pill_key: &str, button_keys: &[String], edge_keys: Option<(&str, &str)>, label: &str) {
            let els = rt.elements();
            let pill = els
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some(pill_key))
                .unwrap_or_else(|| panic!("{label}: missing container {pill_key:?}"));
            let outer_h = pill.rect[3];
            assert!(
                (pill.radius - outer_h / 2.0).abs() <= 0.5,
                "{label}: {pill_key} outer radius {} must be half its height {outer_h} (rect={:?})",
                pill.radius,
                pill.rect,
            );
            for key in button_keys {
                let btn = els
                    .iter()
                    .find(|e| !e.exiting && e.key.as_deref() == Some(key.as_str()))
                    .unwrap_or_else(|| panic!("{label}: missing button {key:?} inside {pill_key:?}"));
                let inner_h = btn.rect[3];
                let expected_r = inner_h / 2.0;
                let top_inset = btn.rect[1] - pill.rect[1];
                let bottom_inset = (pill.rect[1] + pill.rect[3]) - (btn.rect[1] + btn.rect[3]);
                let want_inset = pill.radius - btn.radius;
                assert!(
                    btn.radius >= expected_r - 0.5
                        && (top_inset - want_inset).abs() <= 0.5
                        && (bottom_inset - want_inset).abs() <= 0.5,
                    "{label}: button {key:?} (h={inner_h}, r={}, rect={:?}) not concentric with {pill_key:?} (h={outer_h}, r={}, rect={:?}, T={top_inset}, B={bottom_inset}, want={want_inset})",
                    btn.radius,
                    btn.rect,
                    pill.radius,
                    pill.rect,
                );
            }
            if let Some((first_key, last_key)) = edge_keys {
                let first = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(first_key)).unwrap();
                let last = els.iter().find(|e| !e.exiting && e.key.as_deref() == Some(last_key)).unwrap();
                let left_inset = first.rect[0] - pill.rect[0];
                let right_inset = (pill.rect[0] + pill.rect[2]) - (last.rect[0] + last.rect[2]);
                let want_left = pill.radius - first.radius;
                let want_right = pill.radius - last.radius;
                assert!(
                    (left_inset - want_left).abs() <= 0.5 && (right_inset - want_right).abs() <= 0.5,
                    "{label}: {pill_key:?} edge insets (L={left_inset}, R={right_inset}) must match R_outer - R_inner (want L={want_left}, R={want_right})",
                );
            }
        }

        crate::init_headless_process();
        crate::config::with_test("version = 1\n", || {
            for &(dark, theme_idx) in &[(false, 0usize), (true, 0usize), (true, 1usize)] {
                crate::theme_color::with_test(theme_idx, || {
                    let dir = TempDir(std::env::temp_dir().join(format!("reader-markup-pill-radii-{dark}-{theme_idx}-{}", std::process::id())));
                    std::fs::create_dir_all(&dir.0).unwrap();
                    let path = dir.0.join("page.pdf");
                    std::fs::write(&path, text_pdf(0)).unwrap();
                    let mut rt = crate::build_headless_app((1180.0, 1000.0)).headless_runtime((1180.0, 1000.0), rune::Env::new(dark, 1.0));
                    rt.update(|s, _| {
                        s.bench = true;
                        s.tabs.clear();
                        s.open_path(path);
                        set_tool(s, Tool::Select);
                    });
                    let settle = |rt: &mut rune::Runtime<App>| {
                        rt.invalidate();
                        for _ in 0..3 {
                            rt.frame(1.0 / 60.0);
                        }
                    };
                    settle(&mut rt);
                    let tag = format!("dark={dark} theme={theme_idx}");

                    // Draw mode (Pen active): every tool button, colour trigger, undo, and Done.
                    rt.update(|s, _| set_tool(s, Tool::Ink));
                    settle(&mut rt);
                    let draw_keys = vec![
                        format!("pill-{}", t::pen()),
                        format!("pill-{}", t::markup_rectangle()),
                        format!("pill-{}", t::markup_ellipse()),
                        format!("pill-{}", t::markup_arrow()),
                        format!("pill-{}", t::markup_line()),
                        "pill-colours-button".into(),
                        "pill-undo".into(),
                        "pill-done".into(),
                    ];
                    check_concentric(&rt, "markup-pill", &draw_keys, Some((draw_keys[0].as_str(), "pill-done")), &format!("{tag} Draw(Ink)"));

                    // Shape mode (Rectangle active): adds Fill trigger.
                    rt.update(|s, _| set_tool(s, Tool::Rect));
                    settle(&mut rt);
                    let mut rect_keys = draw_keys.clone();
                    rect_keys.push("pill-fills-button".into());
                    check_concentric(&rt, "markup-pill", &rect_keys, Some((draw_keys[0].as_str(), "pill-done")), &format!("{tag} Draw(Rect)"));

                    // Redact mode with a mark + search hits: wait deterministically for search hits
                    // so redact-hit and redact-all are always checked, then close search cleanly.
                    rt.update(|s, _| {
                        set_tool(s, Tool::Redact);
                        crate::edit::redact::add(s, 0, [72.0, 72.0, 180.0, 100.0]);
                        s.start_search("Alpha".into());
                    });
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                    loop {
                        rt.update(|s, tx| {
                            let _ = crate::app::poll(s, 0.0, tx);
                        });
                        rt.frame(1.0 / 60.0);
                        let ready = rt.state.tab().is_some_and(|t| t.search.done && t.search.current.is_some());
                        if ready || std::time::Instant::now() >= deadline {
                            assert!(ready, "{tag}: search for 'Alpha' did not resolve within 5s");
                            break;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    settle(&mut rt);
                    let redact_keys = vec![
                        "redact-hit".into(),
                        "redact-all".into(),
                        "redact-clear".into(),
                        "redact-apply".into(),
                        "pill-done".into(),
                    ];
                    check_concentric(&rt, "markup-pill", &redact_keys, None, &format!("{tag} Redact"));
                    rt.update(|s, _| {
                        s.edit.rd = Default::default();
                        crate::commands::close_search(s);
                    });

                    // Format Painter with picked style and Sample Style.
                    rt.update(|s, _| {
                        set_tool(s, Tool::FormatPainter);
                        s.edit.mk.painter = Some(TextStyle { font: None, size: 12.0, color: Some([0.1, 0.2, 0.3]), bold: false, italic: false });
                    });
                    settle(&mut rt);
                    check_concentric(&rt, "markup-pill", &["pill-pick-style".into(), "pill-done".into()], None, &format!("{tag} FormatPainter"));

                    rt.update(|s, _| start_sample_style(s, SampleTarget::NewTextBox));
                    settle(&mut rt);
                    check_concentric(&rt, "markup-pill", &["pill-done".into()], None, &format!("{tag} SampleStyle"));

                    // Measure mode floating pill.
                    rt.update(|s, _| {
                        set_tool(s, Tool::Select);
                        crate::edit::measure::open(s);
                    });
                    settle(&mut rt);
                    check_concentric(
                        &rt,
                        "measure-pill",
                        &["measure-tool-length".into(), "measure-scale".into(), "measure-undo".into(), "measure-done".into()],
                        Some(("measure-tool-length", "measure-done")),
                        &format!("{tag} Measure"),
                    );
                    rt.update(|s, _| crate::edit::measure::close(s));

                    // Floating error pill & top notice pills (28 pt capsules) + pages selection strip (36 pt capsule).
                    rt.update(|s, _| {
                        s.edit.mk.painter_error = Some("Sample failure".into());
                        s.sidebar = true;
                        if let Some(tab) = s.tab_mut() {
                            tab.edit.signed = true;
                            tab.edit.signed_dismissed = false;
                            tab.edit.selected.insert(0);
                        }
                    });
                    settle(&mut rt);
                    check_concentric(
                        &rt,
                        "format-painter-error",
                        &["format-painter-error-close".into()],
                        None,
                        &format!("{tag} error_pill"),
                    );
                    check_concentric(
                        &rt,
                        "signed-notice",
                        &["signed-close".into()],
                        None,
                        &format!("{tag} signed_notice"),
                    );
                    check_concentric(
                        &rt,
                        "pages-strip",
                        &["pages-rotate-right".into(), "pages-more".into()],
                        None,
                        &format!("{tag} pages_strip"),
                    );
                });
            }
        });
    }
}
