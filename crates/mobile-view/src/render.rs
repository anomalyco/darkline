use super::*;
use reader_core::{PageRenderer, TileKey, TileKind};
use reader_view_core::tiles::{plan, preview_key};
use rune::Pixels;
use std::collections::{HashMap, HashSet};

const BUDGET: usize = 24 << 20;
const MAX_SHOWN: usize = 160;
struct Shown {
    px: Option<Pixels>,
    solid: Color,
    provisional: bool,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

pub(super) struct Paint {
    renderer: PageRenderer,
    shown: HashMap<TileKey, Shown>,
    scale: f32,
}

impl Default for Paint {
    fn default() -> Self {
        let renderer = PageRenderer::new(1, BUDGET);
        renderer.set_spawner(|work| {
            let _ = rune::task::spawn("page-render", work);
        });
        Self { renderer, shown: HashMap::new(), scale: 1.0 }
    }
}

impl Paint {
    pub(super) fn sync(&mut self, doc: &Document, layout: &Layout, scroll: [f32; 2], viewport: [f32; 2], scale: f32) -> bool {
        self.scale = scale.max(f32::EPSILON);
        let p = plan(doc, layout, scroll, viewport, self.scale);
        self.prune(&p.show);

        if !p.jobs.is_empty() {
            self.renderer.want(p.jobs);
        }

        let changed = self.collect(&p.show);

        changed
            || p.show.iter().any(|k| match self.shown.get(k) {
                None => !self.renderer.failed(k),
                Some(s) => s.provisional && !self.renderer.failed(k),
            })
            || self.renderer.busy()
    }

    pub(super) fn page(&self, doc: &Document, layout: &Layout, i: usize) -> El {
        let r = layout.page_rect(i);
        let id = doc.id();
        let layers = doc.layer_generation();
        let mut e = el().key(format!("page-{i}")).size(r.width(), r.height()).fill(Color::WHITE).clip_soft(0.);

        let pk = preview_key(layout, id, i, layers);
        if let Some(s) = self.shown.get(&pk) {
            e = e.child(self.bitmap(&pk, s, layout.zoom));
        }

        let rs = layout.zoom * self.scale;
        let q = TileKey::tile(id, i, rs, 0, 0).scale_q;
        for (key, s) in &self.shown {
            if key.doc != id || key.page as usize != i || key.layers != layers || key.scale_q != q || key.kind == TileKind::Preview {
                continue;
            }
            e = e.child(self.bitmap(key, s, layout.zoom));
        }
        e
    }

    fn bitmap(&self, key: &TileKey, s: &Shown, zoom: f32) -> El {
        let k = zoom / key.scale();
        let name = match key.kind {
            TileKind::Tile { col, row } => {
                format!("t{}-{col}-{row}-{}", key.scale_q, key.layers)
            }
            TileKind::Preview => "preview".into(),
        };
        let e = el().key(name).absolute(s.x as f32 * k, s.y as f32 * k).size(s.w as f32 * k, s.h as f32 * k);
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
            let px = if t.solid.is_some() {
                None
            } else {
                let px = Pixels::new();
                px.set(w, h, t.bitmap.data.clone());
                Some(px)
            };
            let s = Shown { px, solid: reader_view_core::tiles::solid_color(t.solid), provisional, x, y, w, h };
            changed = true;
            self.shown.insert(*k, s);
        }
        self.cap();
        changed
    }

    fn prune(&mut self, keep: &HashSet<TileKey>) {
        self.shown.retain(|k, _| keep.contains(k));
        self.cap();
    }

    fn cap(&mut self) {
        while self.shown.len() > MAX_SHOWN {
            let Some(k) = self.shown.keys().next().copied() else {
                break;
            };
            self.shown.remove(&k);
        }
    }
}
