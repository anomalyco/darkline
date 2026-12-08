//! Back and Forward, as in a browser. Each tab keeps the places the reader jumped from (a link,
//! an outline entry, a search hit off screen, Go to Page, a thumbnail) and goes back to them and
//! forward again, the view restored as it was, at once. Scrolling never adds a place; a jump
//! after going back drops what was ahead. A run of ⌘G through hits is one place: the one before
//! it. Nothing here runs while scrolling or drawing; a page's links are read the first time the
//! pointer is over it. A link to the web or an e-mail address opens with the system's handler
//! (`open_url`), its address shown in a pill while the pointer is over it.

use reader_i18n::t;
use crate::app::App;
use crate::layout::{Arrange, Layout};
use crate::tab::{Fit, Tab};
use reader_core::{LinkTarget, PageLink};
use rune::{PointerButton, PointerEvent, Tx};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

/// Places kept to go back to.
const KEEP: usize = 100;

/// A view: the page at its top-left corner and the point there (page space, past the page's
/// edges when the view starts beside it), the zoom and how it fits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub page: usize,
    pub at: [f32; 2],
    pub zoom: f32,
    pub fit: Fit,
    /// Pages per row and the spread's options: going back from a page opened in the grid shows
    /// the grid, its ring on the page that was opened (`current`).
    pub arrange: Arrange,
    pub current: Option<usize>,
}

impl Spot {
    /// The same view, within a point on screen.
    fn near(&self, o: &Spot) -> bool {
        self.page == o.page && self.fit == o.fit && self.arrange == o.arrange && (self.zoom - o.zoom).abs() < 1e-3 && (0..2).all(|i| ((self.at[i] - o.at[i]) * self.zoom).abs() < 1.0)
    }
}

#[derive(Default)]
pub struct History {
    back: VecDeque<Spot>,
    forward: Vec<Spot>,
    /// Where the last jump to a search hit landed: a jump to the next one from there continues
    /// the run.
    run: Option<Spot>,
}

impl History {
    /// About to jump away from `here`.
    pub fn push(&mut self, here: Spot) {
        self.forward.clear();
        self.run = None;
        if self.back.back().is_some_and(|b| b.near(&here)) {
            return;
        }
        if self.back.len() == KEEP {
            self.back.pop_front();
        }
        self.back.push_back(here);
    }

    /// Jumped from `here` to a search hit, landing at `now`: one place for a run of them.
    /// Whether `here` was kept.
    pub fn searched(&mut self, here: Spot, now: Spot) -> bool {
        let kept = !self.run.is_some_and(|r| r.near(&here));
        if kept {
            self.push(here);
        }
        self.run = Some(now);
        kept
    }

    pub fn back(&mut self, here: Spot) -> Option<Spot> {
        let to = self.back.pop_back()?;
        self.forward.push(here);
        self.run = None;
        Some(to)
    }

    pub fn forward(&mut self, here: Spot) -> Option<Spot> {
        let to = self.forward.pop()?;
        if self.back.len() == KEEP {
            self.back.pop_front();
        }
        self.back.push_back(here);
        self.run = None;
        Some(to)
    }

    /// Where Back and Forward would go now.
    pub fn ends(&self) -> impl Iterator<Item = &Spot> {
        self.back.back().into_iter().chain(self.forward.last())
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }
}

/// A tab's history, its pages' links (keyed by the document shown: an edit shows a new one) and
/// the link the pointer is over.
#[derive(Default)]
pub struct Nav {
    pub history: History,
    links: HashMap<(u64, usize), Rc<Vec<PageLink>>>,
    pub over_link: Option<LinkTarget>,
}

impl Nav {
    /// The document's layers changed: every page's links were read with the old state, so a
    /// hidden layer's links stop being clickable and a shown one's start at once.
    pub fn clear_links(&mut self) {
        self.links.clear();
        self.over_link = None;
    }

    /// How many pages' links are cached: a layer change clears them, a view that never read
    /// any has none.
    pub fn links_cached(&self) -> usize {
        self.links.len()
    }
}

impl Tab {
    /// The view now.
    pub fn spot(&self) -> Option<Spot> {
        let l = &self.view.layout;
        if l.is_empty() {
            return None;
        }
        let page = l.page_at(self.view.scroll[1]);
        Some(Spot { page, at: [(self.view.scroll[0] - l.lefts[page]) / l.zoom, (self.view.scroll[1] - l.tops[page]) / l.zoom], zoom: l.zoom, fit: self.view.fit, arrange: l.arrange, current: self.view.current.filter(|_| l.arrange.grid()) })
    }

    /// Back to view `to`: its zoom (a fit worked out again for the window now), then where it was.
    fn show(&mut self, to: Spot, viewport: [f32; 2], scale: f32) {
        if self.view.layout.is_empty() {
            return;
        }
        let page = to.page.min(self.view.layout.len() - 1);
        let zoom = match to.fit {
            Fit::None => to.zoom,
            f => crate::tab::fit_zoom_of(&self.view.layout.sizes, page, to.arrange, f, viewport).unwrap_or(to.zoom),
        };
        self.view.fit = to.fit;
        let from = self.view.layout.arrange;
        if to.arrange.grid() && !from.grid() {
            self.view.back = Some((from, self.view.layout.zoom, self.view.fit));
        }
        if (zoom - self.view.layout.zoom).abs() > 1e-4 || to.arrange != from {
            self.view.layout = Layout::arranged(self.view.layout.sizes.clone(), zoom, viewport, scale, to.arrange);
        }
        self.view.current = to.current.filter(|_| to.arrange.grid());
        let l = &self.view.layout;
        self.view.scroll = [l.lefts[page] + to.at[0] * l.zoom, l.tops[page] + to.at[1] * l.zoom];
        self.view.apply_scroll(viewport, scale);
    }

    fn links(&mut self, page: usize) -> Rc<Vec<PageLink>> {
        let Some(doc) = self.doc.as_ref() else { return Rc::default() };
        let key = (doc.id(), page);
        if let Some(l) = self.view.nav.links.get(&key) {
            return l.clone();
        }
        // Pages of the document shown, and not every page the pointer ever crossed (a flung
        // grid passes thousands).
        self.view.nav.links.retain(|k, _| k.0 == key.0);
        if self.view.nav.links.len() >= 64 {
            self.view.nav.links.clear();
        }
        let l = Rc::new(doc.links(page));
        self.view.nav.links.insert(key, l.clone());
        l
    }

    /// The link at view point (x, y), if any.
    fn link_at(&mut self, x: f32, y: f32) -> Option<PageLink> {
        if self.view.layout.is_empty() || self.view.pinch != 1.0 {
            return None;
        }
        let (page, pt) = self.view.layout.to_page(reader_core::Point::new(self.view.scroll[0] + x, self.view.scroll[1] + y));
        self.link_at_point(page, [pt.x as f64, pt.y as f64])
    }

    /// The link at page point `pt` on `page`, if any: a link annotation is over the page's
    /// drawing (an added image included), so a press on one is the link's.
    pub(crate) fn link_at_point(&mut self, page: usize, pt: [f64; 2]) -> Option<PageLink> {
        self.links(page).iter().find(|l| pt[0] >= l.rect[0] as f64 && pt[0] <= l.rect[2] as f64 && pt[1] >= l.rect[1] as f64 && pt[1] <= l.rect[3] as f64).cloned()
    }
}

fn trace(on: bool, what: &str, spot: Option<Spot>) {
    if on && let Some(p) = spot {
        eprintln!("trace: nav {what} page {} at ({:.2}, {:.2}) zoom {:.4}", p.page + 1, p.at[0], p.at[1], p.zoom);
    }
}

/// A jump (`go` moves the view): where the view was is kept to go back to, if it moved.
pub fn jump(s: &mut App, go: impl FnOnce(&mut App)) {
    let here = s.tab().and_then(Tab::spot);
    go(s);
    let on = s.trace;
    let Some(tab) = s.tab_mut() else { return };
    if let (Some(here), Some(now)) = (here, tab.spot())
        && !here.near(&now)
    {
        tab.view.nav.history.push(here);
        trace(on, "from", Some(here));
    }
}

/// After a jump to a search hit from `here`: kept unless the hit was on screen, or the view is
/// where the last hit left it (a run of ⌘G is one place).
pub fn searched(tab: &mut Tab, here: Option<Spot>, on: bool) {
    let (Some(here), Some(now)) = (here, tab.spot()) else { return };
    if !here.near(&now) && tab.view.nav.history.searched(here, now) {
        trace(on, "from", Some(here));
    }
}

fn go(s: &mut App, forward: bool) {
    s.goto_open = false;
    let (viewport, scale, on) = (s.viewport, s.scale, s.trace);
    let Some(tab) = s.tab_mut() else { return };
    let Some(here) = tab.spot() else { return };
    let to = if forward { tab.view.nav.history.forward(here) } else { tab.view.nav.history.back(here) };
    let Some(to) = to else { return };
    trace(on, "leaving", Some(here));
    tab.show(to, viewport, scale);
    trace(on, if forward { "forward to" } else { "back to" }, tab.spot());
    crate::split::moved(s);
    crate::tiles::jumped(s);
    s.mark_dirty();
}

pub fn back(s: &mut App) {
    go(s, false);
}

pub fn forward(s: &mut App) {
    go(s, true);
}

pub fn can_back(s: &App) -> bool {
    s.tab().is_some_and(|t| t.view.nav.history.can_back())
}

pub fn can_forward(s: &App) -> bool {
    s.tab().is_some_and(|t| t.view.nav.history.can_forward())
}

/// Mouse buttons 4 and 5.
pub fn on_button(s: &mut App, b: PointerButton, _tx: &mut Tx) -> bool {
    match b {
        PointerButton::Back => back(s),
        PointerButton::Forward => forward(s),
        _ => return false,
    }
    true
}

/// The pointer over the pages: the hand over a link (the view is built again only when that
/// changes).
pub fn hover(s: &mut App, p: PointerEvent, tx: &mut Tx) {
    // An annotation under it takes the move cursor (a picked text box's edges the width's); a
    // video or sound under it shows its play disc.
    let moved = !p.pressing && crate::edit::markup::hover(s, p.x, p.y);
    let moved = (!p.pressing && crate::media::hover(s, p.x, p.y)) || moved;
    // An armed markup tool and Crop take the pointer for themselves: no link under it.
    let markup = crate::edit::markup::busy(s) || s.edit.cr.on;
    let Some(tab) = s.tab_mut() else { return };
    // Not while the view scrolls under the pointer: a page's links are read the first time it's
    // under it, and an index page's hundreds of named destinations took a frame or more
    // (flinging a grid into the end of the PDF reference). The next move after it stops reads them.
    if tab.view.wheel_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(250)) {
        if !moved {
            tx.live_only();
        }
        return;
    }
    let over = (!markup && !p.pressing).then(|| tab.link_at(p.x, p.y).map(|l| l.target)).flatten();
    if over == tab.view.nav.over_link {
        if !moved {
            tx.live_only();
        }
        return;
    }
    tab.view.nav.over_link = over;
}

/// The address of the web or mail link under the pointer, for the pill over the pages.
pub fn pill(s: &App) -> Option<String> {
    if s.edit.cr.on {
        return None;
    }
    let Some(LinkTarget::Uri(u)) = &s.tab()?.view.nav.over_link else { return None };
    Some(pill_text(u))
}

/// What the pill says for link `u`: where it really goes (`open_url::display`).
fn pill_text(u: &str) -> String {
    let shown = crate::open_url::display(u);
    if crate::open_url::allowed(u) { shown } else { t::link_not_opened(shown) }
}

/// A click at view point (x, y): a link followed, as a jump, or opened (a web or mail link).
/// Whether there was one. Its action runs first, then each target its `/Next` chains to, in
/// order: a layer change that then goes to a page, or a jump that then changes the layers.
pub fn follow(s: &mut App, x: f32, y: f32) -> bool {
    if crate::edit::markup::busy(s) || s.edit.cr.on {
        return false;
    }
    let Some(link) = s.tab_mut().and_then(|t| t.link_at(x, y)) else { return false };
    let page = s.tab().filter(|t| !t.view.layout.is_empty()).map_or(0, |t| t.view.layout.to_page(reader_core::Point::new(t.view.scroll[0] + x, t.view.scroll[1] + y)).0);
    let mut handled = false;
    for target in std::iter::once(&link.target).chain(link.next.iter()) {
        handled |= follow_target(s, page, target);
    }
    handled
}

/// One target of a link whose annotation is on `page`: whether it did something.
fn follow_target(s: &mut App, page: usize, target: &LinkTarget) -> bool {
    match target {
        LinkTarget::Page { page, top } => {
            if s.trace {
                eprintln!("trace: link to page {}", page + 1);
            }
            jump(s, |s| s.go_to_page(*page, *top));
            true
        }
        LinkTarget::Uri(u) => {
            crate::open_url::open(u, s.trace);
            true
        }
        // A button or link carrying a rendition, movie, sound or RichMediaExecute action: the
        // clip it names plays, pauses or stops (the click is the person's gesture).
        LinkTarget::Media(action) => crate::media::follow(s, page, action),
        LinkTarget::View3D { page, annot, view } => {
            // The annotation's page, or this one when the action doesn't resolve one (ISO
            // 32000-1: a GoTo3DView without /TA drives the annotation holding the link).
            let here = s.tab().and_then(Tab::spot).map(|spot| spot.page);
            let to_page = page.or(here).unwrap_or(0);
            let Some(annot) = s.tab_mut().and_then(|tab| crate::scene3d::resolve(tab, to_page, *annot)) else { return false };
            if here != Some(to_page) {
                jump(s, |s| s.go_to_page(to_page, None));
            }
            if s.trace {
                eprintln!("trace: link to the 3D annotation {} on page {}", annot, to_page + 1);
            }
            // The view applies at once when the model is decoded, else the instant it is.
            crate::scene3d::activate(s, to_page, annot);
            crate::scene3d::set_view(s, view.clone());
            true
        }
        // Layers: the document applies the action, and the view asks for tiles of the new
        // generation while it keeps the old ones until they land. Handled even when the layers
        // were already in that state: the link still led here, and its `/Next` still runs.
        LinkTarget::SetOcgState(action) => {
            let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return false };
            let id = doc.id();
            let before = doc.layer_generation();
            doc.apply_set_ocg_state(action);
            if doc.layer_generation() != before {
                crate::tiles::layers_changed(s, id);
            }
            true
        }
        // Remote files and named actions are wired in the desktop/web UI follow-up PR.
        LinkTarget::GoToR { .. } | LinkTarget::Named(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pill shows where a link really goes (the security audit's L-1).
    #[test]
    fn the_link_pill_shows_the_real_host() {
        // A long user name ahead of the host: the pill's cut fell before it.
        let long = format!("https://www.trusted-bank.example.com.session.{}@evil.example/login", "a".repeat(120));
        assert!(pill_text(&long).contains("evil.example"), "{}", pill_text(&long));
        // Right-to-left and invisible characters turn what's shown around.
        let flipped = "https://evil.example/\u{202E}fdp.exe";
        assert!(!pill_text(flipped).contains('\u{202E}'), "{:?}", pill_text(flipped));
        assert!(!pill_text("https://exa\u{200B}mple.org/").contains('\u{200B}'));
        // A host in look-alike letters (a Cyrillic "a") shows as what it is.
        assert!(pill_text("https://\u{430}pple.com/").contains("xn--pple-43d.com"), "{}", pill_text("https://\u{430}pple.com/"));
    }

}
