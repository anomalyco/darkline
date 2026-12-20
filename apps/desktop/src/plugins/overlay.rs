//! Declarative page-space overlays from plugins, plus pointer snapping to the page query's
//! vertices. Overlays are plain Rune shapes and text, so they draw without the GPU page
//! renderer and stay bounded to the visible page.

use crate::app::App;
use reader_core::{Point, Size};
use reader_plugins::Capability;
use rune::shape::Shape as Drawn;
use rune::{Color, El, PointerEvent, Tx, canvas, el, text};
use rune_kit::Kit;
use serde_json::Value;

/// The widest a dimension label grows before it wraps inside its card.
const LABEL_W: f32 = 220.0;
/// Pointer snap radius in screen points; divided by zoom for page-space distance.
const SNAP: f32 = 18.0;

struct Overlay {
    kind: Kind,
    rect: [f32; 4],
    text: Option<String>,
    color: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Squiggle,
    Crosshair,
    Dimension,
    Card,
}

fn finite(value: Option<&Value>) -> Option<f32> {
    value?.as_f64().filter(|v| v.is_finite()).map(|v| v as f32)
}

fn parse(value: &Value) -> Option<Overlay> {
    let object = value.as_object()?;
    let kind = match object.get("kind")?.as_str()? {
        "squiggle" => Kind::Squiggle,
        "crosshair" => Kind::Crosshair,
        "dimension" => Kind::Dimension,
        "card" => Kind::Card,
        _ => return None,
    };
    let rect = object.get("rect")?.as_array()?;
    if rect.len() != 4 {
        return None;
    }
    let rect = [
        finite(rect.first())?,
        finite(rect.get(1))?,
        finite(rect.get(2))?,
        finite(rect.get(3))?,
    ];
    if rect[2] < 0.0 || rect[3] < 0.0 {
        return None;
    }
    let text = object.get("text").and_then(Value::as_str).map(|s| {
        let mut out = String::new();
        for ch in s.chars() {
            if out.len() + ch.len_utf8() > 256 {
                break;
            }
            out.push(ch);
        }
        out
    });
    let color = object
        .get("color")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0 && *v <= 16_777_215.0)
        .map(|v| v as u32);
    Some(Overlay {
        kind,
        rect,
        text,
        color,
    })
}

fn color(overlay: &Overlay, k: &Kit) -> Color {
    match overlay.color {
        Some(rgb) => Color::srgb(rgb),
        None => match overlay.kind {
            Kind::Card => k.c.border_base,
            Kind::Crosshair => k.c.text_accent,
            Kind::Squiggle | Kind::Dimension => k.c.danger.fg,
        },
    }
}

/// The page an entry's frame belongs to (1-based in the event context), when known.
fn entry_page(entry: &super::Entry) -> Option<u64> {
    entry.context.get("page").and_then(Value::as_u64).or_else(|| {
        let (_, _, snapshot) = entry.seen.as_ref()?;
        Some(snapshot.as_ref()?.page as u64)
    })
}

fn visible(s: &App, page: usize) -> impl DoubleEndedIterator<Item = (usize, &super::Entry)> {
    s.plugins.entries.iter().enumerate().filter(move |(_, entry)| {
        entry.enabled
            && entry.fault.is_none()
            && entry.package.manifest.has(Capability::PageOverlay)
            && entry
                .frame
                .as_ref()
                .is_some_and(|frame| !frame.effects.overlays.is_empty())
            && entry_page(entry) == Some(page as u64 + 1)
    })
}

fn clamp_rect(rect: [f32; 4], size: Size) -> Option<[f32; 4]> {
    let (pw, ph) = (size.w, size.h);
    if pw <= 0.0 || ph <= 0.0 {
        return None;
    }
    let x0 = rect[0].clamp(0.0, pw);
    let y0 = rect[1].clamp(0.0, ph);
    let x1 = (rect[0] + rect[2]).clamp(0.0, pw);
    let y1 = (rect[1] + rect[3]).clamp(0.0, ph);
    if rect[2] > 0.0 && rect[3] > 0.0 && (x1 <= x0 || y1 <= y0) {
        return None;
    }
    Some([x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)])
}

fn squiggle(rect: [f32; 4], z: f32, c: Color, key: String) -> Option<El> {
    let [x0, y0, w, h] = rect;
    if w <= 0.0 {
        return None;
    }
    let base = y0 + h - (h * 0.30).clamp(1.0, 3.0);
    let amp = (h * 0.22).clamp(0.6, 2.0);
    let period = 5.0_f32;
    let steps = ((w / 1.5).ceil() as usize).clamp(2, 160);
    let points: Vec<[f32; 2]> = (0..=steps)
        .map(|i| {
            let t = i as f32 / steps as f32;
            let x = x0 + w * t;
            let y = base + amp * ((x * std::f32::consts::TAU / period).sin());
            [x * z, y * z]
        })
        .collect();
    let lw = (1.4 * z).max(1.0);
    Some(
        canvas(Drawn::new().stroke(points, lw, c))
            .key(key)
            .absolute(0.0, 0.0)
            .size((x0 + w) * z, (y0 + h) * z),
    )
}

fn crosshair(rect: [f32; 4], page: Size, z: f32, c: Color, key: String) -> Option<El> {
    let cx = if rect[2] > 0.0 {
        rect[0] + rect[2] * 0.5
    } else {
        rect[0]
    };
    let cy = if rect[3] > 0.0 {
        rect[1] + rect[3] * 0.5
    } else {
        rect[1]
    };
    let cx = cx.clamp(0.0, page.w);
    let cy = cy.clamp(0.0, page.h);
    let lw = (1.0 * z).max(1.0);
    let ink = c.alpha(0.55);
    let hline = Drawn::new().stroke(vec![[0.0, cy * z], [page.w * z, cy * z]], lw, ink);
    let vline = Drawn::new().stroke(vec![[cx * z, 0.0], [cx * z, page.h * z]], lw, ink);
    Some(
        el().key(key)
            .absolute(0.0, 0.0)
            .size(page.w * z, page.h * z)
            .child(
                canvas(hline)
                    .key("overlay-cross-h")
                    .absolute(0.0, 0.0)
                    .size(page.w * z, page.h * z),
            )
            .child(
                canvas(vline)
                    .key("overlay-cross-v")
                    .absolute(0.0, 0.0)
                    .size(page.w * z, page.h * z),
            )
            .child(
                el().key("overlay-cross-dot")
                    .absolute(cx * z - 2.0, cy * z - 2.0)
                    .size(4.0, 4.0)
                    .radius(2.0)
                    .fill(c),
            ),
    )
}

fn dimension(overlay: &Overlay, rect: [f32; 4], page: Size, z: f32, c: Color, k: &Kit, key: String) -> Option<El> {
    let [x0, y0, w, h] = rect;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let distance = (w * w + h * h).sqrt();
    let area = w * h;
    let label = match overlay.text.as_deref().filter(|t| !t.is_empty()) {
        Some(extra) => format!("{extra} · {distance:.1} pt · {area:.1} pt²"),
        None => format!("{distance:.1} pt · {area:.1} pt²"),
    };
    let lw = (1.2 * z).max(1.0);
    let ink = c.alpha(0.85);
    let tick = 4.0_f32.min(w.min(h) * 0.4);
    let mut lines = Drawn::new();
    lines = lines
        .stroke(vec![[x0 * z, y0 * z], [(x0 + w) * z, y0 * z]], lw, ink)
        .stroke(vec![[x0 * z, y0 * z], [x0 * z, (y0 + h) * z]], lw, ink)
        .stroke(vec![[x0 * z, (y0 - tick) * z], [x0 * z, (y0 + tick) * z]], lw, ink)
        .stroke(
            vec![[(x0 + w) * z, (y0 - tick) * z], [(x0 + w) * z, (y0 + tick) * z]],
            lw,
            ink,
        )
        .stroke(vec![[(x0 - tick) * z, y0 * z], [(x0 + tick) * z, y0 * z]], lw, ink)
        .stroke(
            vec![[(x0 - tick) * z, (y0 + h) * z], [(x0 + tick) * z, (y0 + h) * z]],
            lw,
            ink,
        );
    let box_el = el()
        .key(format!("{key}-box"))
        .absolute(x0 * z, y0 * z)
        .size(w * z, h * z)
        .border(1.0, c.alpha(0.35));
    let max_w = (page.w * z).clamp(0.0, LABEL_W);
    let above = y0 * z > 24.0;
    let lx = (x0 * z).clamp(0.0, (page.w * z - max_w).max(0.0));
    let ly = if above { (y0 * z - 20.0).max(0.0) } else { y0 * z + 2.0 };
    let card = el()
        .key(format!("{key}-label"))
        .absolute(lx, ly)
        .max_w(max_w)
        .radius(3.0)
        .fill(k.c.bg_base.alpha(0.94))
        .border(1.0, c.alpha(0.55))
        .padding(3.0)
        .child(
            text(label)
                .font(k.ty.small.features(crate::chrome::TNUM))
                .color(k.c.text_base)
                .single_line()
                .truncate(),
        );
    Some(
        el().key(key.clone())
            .absolute(0.0, 0.0)
            .size(page.w * z, page.h * z)
            .child(
                canvas(lines)
                    .key(format!("{key}-lines"))
                    .absolute(0.0, 0.0)
                    .size(page.w * z, page.h * z),
            )
            .child(box_el)
            .child(card),
    )
}

fn card(overlay: &Overlay, rect: [f32; 4], z: f32, c: Color, k: &Kit, key: String) -> Option<El> {
    let [x0, y0, w, h] = rect;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut card = el()
        .key(key)
        .absolute(x0 * z, y0 * z)
        .size(w * z, h * z)
        .radius(4.0)
        .fill(k.c.bg_base.alpha(0.95))
        .border(1.0, c)
        .padding(4.0)
        .clip_soft(0.0);
    if let Some(words) = overlay.text.as_deref().filter(|t| !t.is_empty()) {
        card = card.child(text(words.to_owned()).font(k.ty.small).color(k.c.text_base).wrap());
    }
    Some(card)
}

/// The plugin overlays on page `page` as it is drawn by the focused pane.
pub(crate) fn page(app: &App, v: &crate::tab::View, page: usize, k: &Kit, e: El) -> El {
    let Some(size) = v.layout.sizes.get(page).copied() else {
        return e;
    };
    let z = v.layout.zoom;
    if z <= 0.0 || !z.is_finite() {
        return e;
    }
    let mut children: Vec<El> = Vec::new();
    for (index, entry) in visible(app, page) {
        let Some(frame) = &entry.frame else { continue };
        for (n, value) in frame.effects.overlays.iter().take(32).enumerate() {
            let Some(overlay) = parse(value) else { continue };
            let key = format!("plugin-overlay-{index}-{n}");
            let c = color(&overlay, k);
            let drawn = match overlay.kind {
                Kind::Crosshair => crosshair(overlay.rect, size, z, c, key),
                _ => {
                    let Some(rect) = clamp_rect(overlay.rect, size) else {
                        continue;
                    };
                    match overlay.kind {
                        Kind::Squiggle => squiggle(rect, z, c, key),
                        Kind::Dimension => dimension(&overlay, rect, size, z, c, k, key),
                        Kind::Card => card(&overlay, rect, z, c, k, key),
                        Kind::Crosshair => unreachable!(),
                    }
                }
            };
            if let Some(drawn) = drawn {
                children.push(drawn);
            }
        }
    }
    if children.is_empty() {
        return e;
    }
    e.child(
        el().key(format!("plugin-overlays-{page}"))
            .absolute(0.0, 0.0)
            .size(size.w * z, size.h * z)
            .clip_soft(0.0)
            .children(children),
    )
}

fn query_vertices(entry: &super::Entry) -> Vec<[f32; 2]> {
    let Some(vertices) = entry
        .context
        .get("query")
        .and_then(|query| query.get("vertices"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    vertices
        .iter()
        .take(512)
        .filter_map(|vertex| {
            let pair = vertex.as_array()?;
            if pair.len() != 2 {
                return None;
            }
            Some([finite(pair.first())?, finite(pair.get(1))?])
        })
        .collect()
}

/// Snap `pt` to the nearest query vertex within the screen-space radius `SNAP`.
fn snapped(entry: &super::Entry, pt: Point, zoom: f32) -> Point {
    let radius = SNAP / zoom.max(0.01);
    let mut best = pt;
    let mut best_d = radius * radius;
    for [x, y] in query_vertices(entry) {
        let d = (x - pt.x).powi(2) + (y - pt.y).powi(2);
        if d <= best_d {
            best_d = d;
            best = Point::new(x, y);
        }
    }
    best
}

fn pointer_page(s: &App, p: &PointerEvent) -> Option<(usize, Point, f32)> {
    let tab = s.tab()?;
    tab.doc.as_ref()?;
    let v = &tab.view;
    if v.layout.is_empty() || v.layout.zoom <= 0.0 || v.pinch != 1.0 {
        return None;
    }
    let (page, pt) = v.layout.to_page(Point::new(v.scroll[0] + p.x, v.scroll[1] + p.y));
    let size = *v.layout.sizes.get(page)?;
    if pt.x < 0.0 || pt.y < 0.0 || pt.x > size.w || pt.y > size.h {
        return None;
    }
    Some((page, pt, v.layout.zoom))
}

/// Send the pointer (snapped to the page query's nearest vertex) to enabled overlay plugins.
/// Returns true when an overlay plugin took it.
pub(crate) fn hover(s: &mut App, p: &PointerEvent, _tx: &mut Tx) -> bool {
    let Some((page, pt, zoom)) = pointer_page(s, p) else {
        return false;
    };
    let mut updates: Vec<(usize, f32, f32)> = Vec::new();
    for (index, entry) in s.plugins.entries.iter().enumerate() {
        if !entry.enabled
            || entry.fault.is_some()
            // Static cards must remain clickable: the pointer-down motion
            // cannot put their own commit button back into a pending state.
            || !entry.frame.as_ref().is_some_and(|frame|frame.effects.overlays.iter().any(|v|v.get("kind").and_then(Value::as_str)==Some("crosshair")))
            || !entry.package.manifest.has(Capability::PageOverlay)
            || entry_page(entry).is_some_and(|p| p != page as u64 + 1)
        {
            continue;
        }
        let snap = snapped(entry, pt, zoom);
        let (x, y) = (snap.x, snap.y);
        let changed = entry
            .values
            .get("cursorX")
            .zip(entry.values.get("cursorY"))
            .is_none_or(|(px, py)| (px - x as f64).abs() > 0.01 || (py - y as f64).abs() > 0.01);
        if changed {
            updates.push((index, x, y));
        }
    }
    let took = !updates.is_empty();
    for (i, x, y) in updates {
        if let Some(entry) = s.plugins.entries.get_mut(i) {
            entry.values.insert("cursorX".into(), x as f64);
            entry.values.insert("cursorY".into(), y as f64);
        }
        super::run(s, i, "pointer");
    }
    took
}

fn hit(overlay: &Overlay, pt: Point, zoom: f32, size: Size) -> bool {
    let Some(rect) = clamp_rect(overlay.rect, size) else {
        return false;
    };
    let pad = 6.0 / zoom.max(0.01);
    let (px, py) = (pt.x, pt.y);
    let [x0, y0, w, h] = rect;
    // The crosshair follows every pointer. Treating its rectangle (or the interior
    // of a measurement) as a button would turn ordinary page clicks into edits.
    match overlay.kind {
        Kind::Crosshair | Kind::Dimension => false,
        Kind::Squiggle => px >= x0 && px <= x0 + w && (py - (y0 + h - (h * 0.30).clamp(1.0, 3.0))).abs() <= pad,
        Kind::Card => {
            overlay.text.as_ref().is_some_and(|t| !t.trim().is_empty())
                && px >= x0
                && px <= x0 + w
                && py >= y0
                && py <= y0 + h
        }
    }
}

/// A click on a plugin overlay applies that plugin's proposed effects through the host's
/// delivery gate. Returns true when the click was consumed.
pub(crate) fn click(s: &mut App, tx: &mut Tx, page: usize, pt: Point) -> bool {
    let zoom = s.tab().map_or(1.0, |t| t.view.layout.zoom);
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else {
        return false;
    };
    let mut hit_entry = None;
    for (index, entry) in visible(s, page).rev() {
        let Some(frame) = &entry.frame else { continue };
        if entry.busy()
            || (frame.effects.edits.is_empty() && frame.effects.vector.is_none())
            || frame.effects.metadata.is_some()
        {
            continue;
        }
        if frame
            .effects
            .overlays
            .iter()
            .take(32)
            .filter_map(parse)
            .any(|overlay| hit(&overlay, pt, zoom, size))
        {
            hit_entry = Some(index);
            break;
        }
    }
    let Some(i) = hit_entry else { return false };
    // Keep the clicked point in the event values for the next pointer run.
    let snap = s
        .plugins
        .entries
        .get(i)
        .map(|entry| snapped(entry, pt, zoom))
        .unwrap_or(pt);
    if let Some(entry) = s.plugins.entries.get_mut(i) {
        entry.values.insert("cursorX".into(), f64::from(snap.x));
        entry.values.insert("cursorY".into(), f64::from(snap.y));
    }
    super::delivery::apply(s, i, tx);
    true
}
