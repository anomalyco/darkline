use super::*;
use reader_core::{PageRenderer, Size, Tile, TileJob, TileKey, TileKind};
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
    // One complete old frame per edited page. Never mix two versions of a highlight,
    // even when it crosses tile boundaries or another edit arrives before the first lands.
    previous: HashMap<u32, Vec<(TileKey, Shown)>>,
    /// The document and layer generation last synced, whose old cached tiles are dropped.
    revision: Option<(u64, u64)>,
}

impl Default for Paint {
    fn default() -> Self {
        let renderer = PageRenderer::new(1, BUDGET);
        #[cfg(target_arch = "wasm32")]
        reader_view_core::schedule_tiles(&renderer);
        #[cfg(not(target_arch = "wasm32"))]
        renderer.set_spawner(|work| {
            let _ = rune::task::spawn("page-render", work);
        });
        Self { renderer, shown: HashMap::new(), previous: HashMap::new(), revision: None }
    }
}

impl Paint {
    pub(super) fn replacing(&self, page: usize) -> bool {
        self.previous.contains_key(&(page as u32))
    }

    pub(super) fn clear(&mut self) {
        if let Some((id, _)) = self.revision.take() {
            self.renderer.want(Vec::new());
            self.renderer.forget(id);
            self.shown.clear();
            self.previous.clear();
        }
    }

    pub(super) fn replace(&mut self, doc: &Document, layout: &Layout, sizes: &[Size], kept: impl Fn(usize) -> bool) {
        let Some((old, layers)) = self.revision else { return };
        if layers != doc.layer_generation() {
            self.clear();
            return;
        }
        let id = doc.id();
        let pairs: Vec<_> = (0..sizes.len()).filter(|&i| kept(i)).map(|i| (i, i)).collect();
        self.renderer.replace_doc(old, id, &pairs);
        let same_box = |i: usize| sizes.get(i).is_some_and(|s| Some(s) == layout.sizes.get(i));
        self.previous.retain(|&i, _| same_box(i as usize));
        let pending: HashSet<_> = self.previous.keys().copied().collect();
        for (mut key, tile) in std::mem::take(&mut self.shown) {
            let page = key.page as usize;
            key.doc = id;
            if kept(page) {
                self.shown.insert(key, tile);
            } else if same_box(page) && !pending.contains(&key.page) {
                self.previous.entry(key.page).or_default().push((key, tile));
            }
        }
        self.revision = Some((id, layers));
    }

    pub(super) fn sync(&mut self, doc: &Document, layout: &Layout, scroll: [f32; 2], viewport: [f32; 2], theme: PageTheme, active: bool) -> bool {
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
        // On the web Rune's task queue shares the input thread. Stop its chain of
        // 512² jobs during contact and coast. Keep displaying all cached sharp tiles.
        let moving = cfg!(target_arch = "wasm32") && active;
        if cfg!(target_arch = "wasm32") {
            // Warm the runway for a full-speed flick (~3000 pt), before speculative
            // sharp work. Keep the previews on loan so cache pressure can't evict them.
            let runway = layout.range(scroll[1] - 3200., scroll[1] + viewport[1] + 3200.);
            for i in runway.take(16) {
                let key = preview_key(layout, rev.0, i, rev.1).with_theme(theme);
                if p.show.insert(key) {
                    p.jobs.push(TileJob { doc: doc.clone(), key });
                }
            }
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
        if cfg!(target_arch = "wasm32") {
            p.jobs.retain(|job| {
                let k = &job.key;
                let visible = p.vis.contains(&(k.page as usize));
                if moving {
                    visible && k.kind == TileKind::Preview && !self.previous.contains_key(&k.page)
                } else {
                    visible || k.kind == TileKind::Preview
                }
            });
            p.jobs.sort_by_key(|job| {
                let visible = p.vis.contains(&(job.key.page as usize));
                let preview = job.key.kind == TileKind::Preview;
                // Prioritise visible paper, then the next screenful, then sharp detail.
                match (visible, preview) {
                    (true, true) => 0,
                    (false, true) if (p.vis.start.saturating_sub(2)..p.vis.end + 2).contains(&(job.key.page as usize)) => 1,
                    (true, false) => 2,
                    _ => 3,
                }
            });
            // Do not let Rune chain an entire run of expensive renders between two frames.
            p.jobs.retain(|job| !self.renderer.failed(&job.key) && self.renderer.get(&job.key).is_none_or(|t| t.provisional()));
            p.jobs.truncate(1);
        }
        if !p.jobs.is_empty() || self.renderer.busy() {
            self.renderer.want(p.jobs);
        }
        let mut changed = self.collect(&p.show);
        self.previous.retain(|page, _| {
            let pending = p
                .show
                .iter()
                .filter(|k| k.page == *page)
                .any(|k| self.shown.get(k).is_none_or(|s| s.provisional) && (k.kind == TileKind::Preview || !self.renderer.failed(k)));
            changed |= !pending;
            pending
        });
        changed
            || self.renderer.busy()
            || (!moving && p.show.iter().any(|k| self.shown.get(k).is_none_or(|s| s.provisional) && !self.renderer.failed(k)))
    }

    fn visible(&self, page: usize, layout: &Layout, theme: PageTheme) -> impl Iterator<Item = (&TileKey, &Shown)> {
        let old = self.previous.get(&(page as u32));
        let scale = TileKey::quantize(layout.zoom * layout.scale);
        let current = self.shown.iter().filter(move |(k, _)| old.is_none() && k.page as usize == page);
        let previous = old.into_iter().flatten().map(|(k, s)| (k, s));
        current.chain(previous).filter(move |(k, _)| k.theme == theme && (k.kind == TileKind::Preview || k.scale_q == scale))
    }

    pub(super) fn page(&self, layout: &Layout, i: usize, zoom: f32, theme: PageTheme) -> El {
        let size = layout.sizes[i];
        let mut e = el().key(format!("page-{i}")).size(size.w * zoom, size.h * zoom).fill(solid_color(Some(theme.paper()))).motion(rune::Spring::NONE).clip_soft(0.);
        for preview in [true, false] {
            for (key, s) in self.visible(i, layout, theme).filter(|(k, _)| (k.kind == TileKind::Preview) == preview) {
                e = e.child(Self::bitmap(key, s, zoom));
            }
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

#[cfg(feature = "headless")]
impl MobileView {
    /// Identities and versions of the actual non-solid preview and tile textures a page draws.
    pub fn page_pixels(&self, page: usize) -> Vec<(u64, u64)> {
        let mut ids: Vec<_> = self.paint.visible(page, &self.layout, self.page_theme()).filter_map(|(_, s)| s.px.as_ref().map(Pixels::signature)).collect();
        ids.sort_unstable();
        ids
    }
}
