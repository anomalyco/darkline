use super::*;
use reader_core::{PageRenderer, Tile, TileKey, TileKind};
use reader_view_core::tiles::{plan_themed, preview_key, solid_color};
use rune::Pixels;
use std::collections::{HashMap, HashSet};

const BUDGET: usize = 24 << 20;
// One 512² tile is at most 1 MiB. Limit the plan, not the cache after painting:
// evicting a still-visible tile makes the next frame immediately request it again.
const MAX_JOBS: usize = 48;
struct Shown {
    px: Option<Pixels>,
    solid: Color,
    provisional: bool,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    lent: Option<Tile>,
}

pub(super) struct Paint {
    renderer: PageRenderer,
    shown: HashMap<TileKey, Shown>,
    /// The document and layer generation last synced, whose old cached tiles are dropped.
    revision: Option<(u64, u64)>,
}

impl Default for Paint {
    fn default() -> Self {
        let renderer = PageRenderer::new(1, BUDGET);
        renderer.set_spawner(|work| {
            let _ = rune::task::spawn("page-render", work);
        });
        Self { renderer, shown: HashMap::new(), revision: None }
    }
}

impl Paint {
    pub(super) fn clear(&mut self) {
        if let Some((id, _)) = self.revision.take() {
            self.renderer.want(Vec::new());
            self.renderer.forget(id);
            self.shown.clear();
        }
    }

    pub(super) fn sync(&mut self, doc: &Document, layout: &Layout, scroll: [f32; 2], viewport: [f32; 2], theme: PageTheme) -> bool {
        let rev = (doc.id(), doc.layer_generation());
        if self.revision.is_some_and(|old| old != rev) {
            self.clear();
        }
        self.revision = Some(rev);
        let mut p = plan_themed(doc, layout, scroll, viewport, layout.scale, theme, &|_| false);
        if p.jobs.len() > MAX_JOBS {
            p.jobs.truncate(MAX_JOBS);
            let wanted: HashSet<_> = p.jobs.iter().map(|job| job.key).collect();
            p.show.retain(|k| wanted.contains(k));
        }
        let scale = TileKey::quantize(layout.zoom * layout.scale);
        for (key, shown) in self.shown.extract_if(|k, _| !p.show.contains(k)) {
            if let Some(tile) = shown.lent
                && (key.kind == TileKind::Preview || key.scale_q == scale)
            {
                let data = shown.px.map_or_else(Vec::new, |px| px.replace(0, 0, Vec::new()));
                self.renderer.put(key, &tile, data);
            }
        }
        // Exact tiles are on loan to the view; don't render them a second time.
        p.jobs.retain(|job| self.shown.get(&job.key).is_none_or(|s| s.provisional));
        self.renderer.want(p.jobs);
        let changed = self.collect(&p.show);
        changed
            || p.show.iter().any(|k| match self.shown.get(k) {
                None => !self.renderer.failed(k),
                Some(s) => s.provisional && !self.renderer.failed(k),
            })
            || self.renderer.busy()
    }

    pub(super) fn page(&self, doc: &Document, layout: &Layout, i: usize, theme: PageTheme) -> El {
        let r = layout.page_rect(i);
        let paper = solid_color(Some(theme.paper()));
        let mut e = el().key(format!("page-{i}")).size(r.width(), r.height()).fill(paper).motion(rune::Spring::NONE).clip_soft(0.);
        let id = doc.id();
        let layers = doc.layer_generation();
        let rs = layout.zoom * layout.scale;
        let pk = preview_key(layout, id, i, layers).with_theme(theme);
        if let Some(s) = self.shown.get(&pk) {
            e = e.child(Self::bitmap(&pk, s, layout.zoom));
        }
        let q = TileKey::quantize(rs);
        for (key, s) in &self.shown {
            if key.doc != id || key.page as usize != i || key.layers != layers || key.theme != theme || key.scale_q != q || key.kind == TileKind::Preview {
                continue;
            }
            e = e.child(Self::bitmap(key, s, layout.zoom));
        }
        e
    }

    fn bitmap(key: &TileKey, s: &Shown, zoom: f32) -> El {
        let k = zoom / key.scale();
        let (x, y, w, h) = (s.x as f32 * k, s.y as f32 * k, s.w as f32 * k, s.h as f32 * k);
        let name = match key.kind {
            TileKind::Tile { col, row } => format!("t{}-{col}-{row}-{}-{:?}", key.scale_q, key.layers, key.theme),
            TileKind::Preview => format!("preview-{:?}", key.theme),
        };
        let e = el().key(name).absolute(x, y).size(w, h);
        match &s.px {
            Some(px) => e.pixels(px),
            None => e.fill(s.solid),
        }
    }

    fn collect(&mut self, show: &HashSet<TileKey>) -> bool {
        let mut changed = false;
        for k in show {
            let need = match self.shown.get(k) {
                None => true,
                Some(s) => s.provisional,
            };
            if !need {
                continue;
            }
            let Some(t) = self.renderer.get(k) else {
                continue;
            };
            let provisional = t.provisional();
            if provisional && self.shown.contains_key(k) {
                continue;
            }
            let (x, y, w, h) = (t.x, t.y, t.bitmap.width, t.bitmap.height);
            let solid = solid_color(t.solid);
            let uniform = t.solid.is_some();
            let (data, lent) = if provisional {
                (t.bitmap.data.clone(), None)
            } else {
                drop(t);
                let Some(mut tile) = self.renderer.take(k) else {
                    continue;
                };
                (std::mem::take(&mut tile.bitmap.data), Some(tile))
            };
            let px = (!uniform).then(|| Pixels::from_rgba(w, h, data));
            self.shown.insert(*k, Shown { px, solid, provisional, x, y, w, h, lent });
            changed = true;
        }
        changed
    }
}
