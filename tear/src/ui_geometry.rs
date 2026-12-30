//! Universal runtime UI layout-geometry invariants over Rune's laid-out and painted tree.
//!
//! Shared by `desktop-ui`, `desktop-ui-markup-ux`, `standards-desktop-ui` and `mobile-view` to
//! catch:
//! - (a) Text, selection rects, painted glyphs, or bounded children overflowing their own box,
//!   container, or viewport bounds (note popovers, dialogs, cards, sheets, pills, sidebars).
//! - (b) Overlapping visible text/label boxes inside the same bounded dialog, popover, sheet or
//!   card.
//! - (c) The thumbnail sidebar's hover `+` insert-page button (`gap-plus`) or gap hover strips
//!   (`gap-before`, `gap-after`) overlapping the scroll bar track, thumb, or resize grip.
//! - (d) A dialog's inline alert starting below its action buttons, and alert wording from a
//!   closed dialog that is still visible (stale error helper `stale_alert_violations`).

use reader_desktop::rune::{ElementInfo, Runtime, render};

/// 95-character spaceless URL (exceeds 80 chars, no whitespace break opportunities).
pub const HOSTILE_URL: &str =
    "https://example.invalid/doi/full/10.1080/07352166.2020.1741785/unbroken-segment-0123456789abcdef";

/// 40-range page list, as produced by alternating page sizes or dense annotation inventories.
pub const HOSTILE_RANGES: &str = "1-2, 4-5, 7-8, 10-11, 13-14, 16-17, 19-20, 22-23, 25-26, 28-29, \
31-32, 34-35, 37-38, 40-41, 43-44, 46-47, 49-50, 52-53, 55-56, 58-59, \
61-62, 64-65, 67-68, 70-71, 73-74, 76-77, 79-80, 82-83, 85-86, 88-89, \
91-92, 94-95, 97-98, 100-101, 103-104, 106-107, 109-110, 112-113, 115-116, 118-119";

/// Mixed RTL Arabic prose with an unbroken Arabic/ASCII token.
pub const HOSTILE_RTL: &str =
    "تقرير المراجعة النهائي للمستندات https://example.invalid/مستند/١٢٣٤٥٦٧٨٩٠/فقرة_طويلة_جدا_بدون_مسافات";

/// Continuous CJK string with no spaces.
pub const HOSTILE_CJK: &str =
    "日本語と中国語の長い連続文字列テスト文書タイトル第百二十三章第四節注釈オーバーフロー確認用データ0123456789";

pub const HOSTILE_STRINGS: [&str; 4] = [HOSTILE_URL, HOSTILE_RANGES, HOSTILE_RTL, HOSTILE_CJK];

/// Maximum number of violations collected per check so a broken frame stays readable.
const MAX_VIOLATIONS: usize = 16;

fn clip_rect(r: [f32; 4], clip: [f32; 4]) -> [f32; 4] {
    let x0 = r[0].max(clip[0]);
    let y0 = r[1].max(clip[1]);
    let x1 = (r[0] + r[2]).min(clip[0] + clip[2]);
    let y1 = (r[1] + r[3]).min(clip[1] + clip[3]);
    [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)]
}

fn preview(text: &str) -> String {
    let mut chars = text.chars();
    let head: String = chars.by_ref().take(64).collect();
    if chars.next().is_some() { format!("{head}...") } else { head }
}

fn is_live(e: &ElementInfo) -> bool {
    !e.exiting
        && !e.virtual_extent
        && e.opacity > 0.01
        && e.layer_opacity > 0.01
        && e.rect.iter().all(|v| v.is_finite())
}

fn is_alert(e: &ElementInfo) -> bool {
    is_live(e) && e.role == "alert"
}

/// Whether `e` is a bounded UI surface whose descendant text must stay inside it without
/// overflowing or overlapping siblings.
fn is_bounded_container(e: &ElementInfo) -> bool {
    if !is_live(e) || e.rect[2] <= 1.0 || e.rect[3] <= 1.0 {
        return false;
    }
    if e.role == "dialog" {
        return true;
    }
    let Some(k) = e.key.as_deref() else { return false };
    if k == "sidebar" {
        return e.role == "navigation";
    }
    if k.ends_with("-dialog") || k.ends_with("-popover") {
        return true;
    }
    matches!(
        k,
        "note-bubble"
            | "note-preview"
            | "notes"
            | "own-menu"
            | "recent-0"
            | "recent-1"
            | "recent-2"
            | "recent-3"
            | "mobile-sheet"
            | "mobile-message"
            | "mobile-ocr"
            | "mobile-dock"
            | "selection-actions"
            | "active-tool"
            | "page-scrubber"
            | "mobile-home"
    )
}

/// Whether a bounded container must itself stay inside the window viewport.
fn must_fit_viewport(e: &ElementInfo) -> bool {
    if e.moving || e.flying {
        return false;
    }
    if e.role == "dialog" {
        return true;
    }
    let Some(k) = e.key.as_deref() else { return false };
    if k.ends_with("-dialog") || k.ends_with("-popover") {
        return true;
    }
    matches!(
        k,
        "note-bubble"
            | "note-preview"
            | "mobile-sheet"
            | "mobile-message"
            | "mobile-ocr"
            | "mobile-dock"
            | "selection-actions"
            | "active-tool"
            | "page-scrubber"
    )
}

/// Whether a bounded container should also be checked for pairwise overlapping text boxes.
fn check_text_overlaps(e: &ElementInfo) -> bool {
    if e.role == "dialog" {
        return true;
    }
    let Some(k) = e.key.as_deref() else { return false };
    k.ends_with("-dialog")
        || k.ends_with("-popover")
        || matches!(
            k,
            "note-bubble"
                | "note-preview"
                | "notes"
                | "own-menu"
                | "recent-0"
                | "recent-1"
                | "recent-2"
                | "recent-3"
                | "mobile-sheet"
                | "mobile-message"
                | "mobile-ocr"
                | "mobile-dock"
                | "selection-actions"
                | "active-tool"
                | "page-scrubber"
        )
}

fn is_ancestor(elems: &[ElementInfo], mut idx: usize, target: usize) -> bool {
    let mut guard = 0usize;
    while let Some(p) = elems.get(idx).and_then(|e| e.parent) {
        if p == target {
            return true;
        }
        idx = p;
        guard += 1;
        if guard > elems.len() {
            break;
        }
    }
    false
}

/// Walk `elems` (from `Runtime::elements()`) and return any layout-geometry violations.
pub fn check_elements(elems: &[ElementInfo], viewport: (f32, f32)) -> Vec<String> {
    let mut out = Vec::new();
    let (vw, vh) = viewport;
    let push = |out: &mut Vec<String>, msg: String| {
        if out.len() < MAX_VIOLATIONS {
            out.push(msg);
        }
    };

    // Identify bounded containers and check viewport containment.
    let mut container_slot = vec![None::<usize>; elems.len()];
    let mut containers = Vec::new();
    for (i, e) in elems.iter().enumerate() {
        if is_bounded_container(e) {
            let slot = containers.len();
            container_slot[i] = Some(slot);
            containers.push(i);
            if vw > 1.0 && vh > 1.0 && must_fit_viewport(e) {
                let [x, y, w, h] = e.rect;
                // Non-centered `mobile-sheet` extends 16 pt below the viewport to tuck its 16 pt
                // bottom corner radius off-screen (with a matching 28 pt bottom spacer inside).
                let bottom_tuck = if e.key.as_deref() == Some("mobile-sheet") { 16.0 } else { 0.0 };
                if x < -1.0 || y < -1.0 || x + w > vw + 1.0 || y + h > vh + bottom_tuck + 1.0 {
                    push(
                        &mut out,
                        format!(
                            "VIEWPORT OVERFLOW key={:?} role={} rect={:?} viewport=({vw:.1}, {vh:.1})",
                            e.key, e.role, e.rect
                        ),
                    );
                }
            }
        }
    }

    // Group visible text elements by their innermost enclosing bounded container.
    type TextBox = (usize, Option<usize>, [f32; 4]);
    let mut texts_by_container: Vec<Vec<TextBox>> = vec![Vec::new(); containers.len()];

    if !containers.is_empty() {
        for (i, e) in elems.iter().enumerate() {
            if !is_live(e) || e.in_growing_row || e.moving {
                continue;
            }
            let is_text = e.role == "text" && e.text.as_deref().is_some_and(|t| !t.trim().is_empty());
            let is_input = e.role == "textbox" || e.role == "searchbox";
            if !is_text && !is_input {
                continue;
            }

            // Walk ancestors to the innermost bounded container, collecting clips and scroll axes.
            let mut cur = e.parent;
            let mut clip: Option<[f32; 4]> = None;
            let mut scroll_x = false;
            let mut raised_id = e.raised.then_some(i);
            let mut owner: Option<(usize, usize)> = None;
            let mut guard = 0usize;
            while let Some(p) = cur {
                let Some(anc) = elems.get(p) else { break };
                if anc.exiting || anc.opacity <= 0.01 || anc.layer_opacity <= 0.01 {
                    break;
                }
                if anc.scroll_axes[0] {
                    scroll_x = true;
                }
                if anc.clips {
                    clip = Some(match clip {
                        Some(c) => clip_rect(c, anc.rect),
                        None => anc.rect,
                    });
                }
                if let Some(slot) = container_slot[p] {
                    owner = Some((slot, p));
                    break;
                }
                if anc.raised && raised_id.is_none() {
                    raised_id = Some(p);
                }
                cur = anc.parent;
                guard += 1;
                if guard > elems.len() {
                    break;
                }
            }
            let Some((slot, c_idx)) = owner else { continue };
            let c_el = &elems[c_idx];
            if c_el.moving {
                continue;
            }
            let c_rect = c_el.rect;
            let clip = match clip {
                Some(c) => clip_rect(c, c_rect),
                None => c_rect,
            };
            let [rx, ry, rw, rh] = e.rect;
            let c_name = c_el.key.as_deref().unwrap_or(c_el.role);

            if is_input {
                let vis = clip_rect(e.visible, c_rect);
                if vis[2] > 0.5 && vis[3] > 0.5 && !scroll_x && (rx < c_rect[0] - 0.5 || rx + rw > c_rect[0] + c_rect[2] + 0.5) {
                    push(
                        &mut out,
                        format!(
                            "INPUT BOUNDS container={c_name} key={:?} rect={:?} container_rect={c_rect:?}",
                            e.key, e.rect
                        ),
                    );
                }
                continue;
            }

            let text = e.text.as_deref().unwrap_or("");
            let collapsed = rw <= 0.5 || rh <= 0.5;
            let anchor_inside = rx >= clip[0] - 0.5
                && rx <= clip[0] + clip[2] + 0.5
                && ry >= clip[1] - 0.5
                && ry <= clip[1] + clip[3] + 0.5;
            let in_clip = clip_rect(e.rect, clip);
            if in_clip[2] <= 0.5 || in_clip[3] <= 0.5 {
                if collapsed && anchor_inside {
                    push(
                        &mut out,
                        format!(
                            "COLLAPSED container={c_name} key={:?} text={:?} rect={:?} clip={clip:?}",
                            e.key,
                            preview(text),
                            e.rect
                        ),
                    );
                }
                continue;
            }
            if collapsed {
                push(
                    &mut out,
                    format!(
                        "COLLAPSED container={c_name} key={:?} text={:?} rect={:?} clip={clip:?}",
                        e.key,
                        preview(text),
                        e.rect
                    ),
                );
                continue;
            }
            let vis = clip_rect(e.visible, c_rect);
            if vis[2] <= 0.5 || vis[3] <= 0.5 {
                continue;
            }

            if !scroll_x && (rx < c_rect[0] - 0.5 || rx + rw > c_rect[0] + c_rect[2] + 0.5) {
                push(
                    &mut out,
                    format!(
                        "HORIZONTAL BOUNDS container={c_name} key={:?} text={:?} rect={:?} container_rect={c_rect:?}",
                        e.key,
                        preview(text),
                        e.rect
                    ),
                );
            }

            let inner_w = (rw - e.inset[0] - e.inset[2]).max(0.0);
            let inner_h = (rh - e.inset[1] - e.inset[3]).max(0.0);
            let mut paint = e.rect;
            if let Some([tw, th]) = e.text_size {
                let mut overflow_x = 0.0f32;
                let mut overflow_y = 0.0f32;
                if !e.truncate && !e.clips && tw > inner_w + 1.0 {
                    overflow_x = tw - inner_w;
                    push(
                        &mut out,
                        format!(
                            "TEXT OVERFLOW X container={c_name} key={:?} text={:?} text_size=[{tw:.2}, {th:.2}] inner_w={inner_w:.2} rect={:?} wrap={} truncate={}",
                            e.key,
                            preview(text),
                            e.rect,
                            e.wrap,
                            e.truncate
                        ),
                    );
                }
                // `truncate` also covers `max_lines` clamping when `wrap` is set; single-line
                // truncation only clips horizontally so vertical overflow is still reported.
                if !e.clips && !(e.truncate && e.wrap) && th > inner_h + 1.0 {
                    overflow_y = th - inner_h;
                    push(
                        &mut out,
                        format!(
                            "TEXT OVERFLOW Y container={c_name} key={:?} text={:?} text_size=[{tw:.2}, {th:.2}] inner_h={inner_h:.2} rect={:?} wrap={} truncate={}",
                            e.key,
                            preview(text),
                            e.rect,
                            e.wrap,
                            e.truncate
                        ),
                    );
                }
                if overflow_x > 0.0 {
                    paint[0] = rx - overflow_x;
                    paint[2] = rw + 2.0 * overflow_x;
                }
                if overflow_y > 0.0 {
                    paint[3] = (ry + e.inset[1] + th - ry).max(paint[3]);
                }
            }

            if check_text_overlaps(c_el) {
                let h_clip = if scroll_x { [e.visible[0], e.visible[1], e.visible[2], e.visible[3]] } else { [c_rect[0], e.visible[1], c_rect[2], e.visible[3]] };
                let clipped = clip_rect(paint, h_clip);
                if clipped[2] > 0.5 && clipped[3] > 0.5 {
                    texts_by_container[slot].push((i, raised_id, clipped));
                }
            }
        }

        // Pairwise text overlap within each bounded container (same raised layer, non-ancestors).
        for (slot, texts) in texts_by_container.iter().enumerate() {
            if texts.len() < 2 || out.len() >= MAX_VIOLATIONS {
                continue;
            }
            let c_el = &elems[containers[slot]];
            let c_name = c_el.key.as_deref().unwrap_or(c_el.role);
            for a in 0..texts.len() {
                for b in (a + 1)..texts.len() {
                    let (ia, ra_layer, ra) = texts[a];
                    let (ib, rb_layer, rb) = texts[b];
                    if ra_layer != rb_layer {
                        continue;
                    }
                    let ox = (ra[0] + ra[2]).min(rb[0] + rb[2]) - ra[0].max(rb[0]);
                    let oy = (ra[1] + ra[3]).min(rb[1] + rb[3]) - ra[1].max(rb[1]);
                    if ox <= 0.5 || oy <= 0.5 {
                        continue;
                    }
                    if is_ancestor(elems, ia, ib) || is_ancestor(elems, ib, ia) {
                        continue;
                    }
                    let ea = &elems[ia];
                    let eb = &elems[ib];
                    push(
                        &mut out,
                        format!(
                            "TEXT OVERLAP container={c_name}: key={:?} {:?} {ra:?} <-> key={:?} {:?} {rb:?} overlap={ox:.2}x{oy:.2}",
                            ea.key,
                            preview(ea.text.as_deref().unwrap_or("")),
                            eb.key,
                            preview(eb.text.as_deref().unwrap_or("")),
                        ),
                    );
                    if out.len() >= MAX_VIOLATIONS {
                        break;
                    }
                }
            }
        }
    }

    // (b2) An inline error in a dialog belongs above the dialog's actions, never under them.
    check_dialog_error_order(elems, &mut out);

    // (c) Sidebar hover `+` insert-page button and gap hover strips vs scroll bar & resize grip.
    check_sidebar_gap(elems, &mut out);
    out
}

/// The body can scroll behind the footer. Compare the order in the tree and the clipped
/// painted extent: off-screen content in a scroller has a larger *layout* rect by design.
fn check_dialog_error_order(elems: &[ElementInfo], out: &mut Vec<String>) {
    for (di, d) in elems.iter().enumerate().filter(|(_, d)| d.role == "dialog" && is_live(d)) {
        let Some((fi, footer)) = elems.iter().enumerate().find(|(_, e)| {
            e.parent == Some(di) && e.key.as_deref() == Some("footer") && is_live(e)
        }) else { continue };
        let [left, top, width, height] = d.rect;
        let mut buttons: Vec<(usize, &ElementInfo)> = Vec::new();
        for (i, e) in elems.iter().enumerate() {
            if !is_live(e) || !is_ancestor(elems, i, di) || out.len() >= MAX_VIOLATIONS {
                continue;
            }
            if e.parent == Some(di) && e.key.as_deref() == Some("body") && e.visible[3] < 16.0 {
                out.push(format!("COLLAPSED DIALOG BODY dialog={:?} visible={:?}", d.key, e.visible));
            }
            if is_alert(e) {
                let [_, y, _, h] = e.visible;
                if i > fi || (h > 0.5 && y + h > footer.rect[1] + 1.0) {
                    out.push(format!("DIALOG ERROR BELOW ACTIONS dialog={:?} alert={:?}", d.key, e.key));
                }
            }
            if e.role != "button" || !is_ancestor(elems, i, fi) {
                continue;
            }
            let [x, y, w, h] = e.rect;
            if x < left + 3.0 || x + w > left + width - 3.0 || y < top + 3.0 || y + h > top + height - 3.0
                || e.visible[2] < w - 1.0 || e.visible[3] < h - 1.0 {
                out.push(format!("DIALOG FOOTER INSET dialog={:?} {:?} button={:?} {:?} visible={:?}", d.key, d.rect, e.key, e.rect, e.visible));
            }
            for &(oi, other) in &buttons {
                let overlap = clip_rect(e.visible, other.visible);
                if overlap[2] > 1.0 && overlap[3] > 1.0 && !is_ancestor(elems, i, oi) {
                    out.push(format!("OVERLAPPING ACTIONS {:?} {:?}", e.key, other.key));
                }
            }
            buttons.push((i, e));
        }
    }
}
/// Assert no live `gap-plus`, `gap-before`, or `gap-after` overlaps the thumbnail sidebar's
/// scroll bar track, thumb slot, thumb, or resize grip (#818).
fn check_sidebar_gap(elems: &[ElementInfo], out: &mut Vec<String>) {
    let Some(thumbs) = elems.iter().find(|e| is_live(e) && e.key.as_deref() == Some("thumbs")) else {
        return;
    };
    let tr = thumbs.rect;
    if tr[2] <= 1.0 || tr[3] <= 1.0 {
        return;
    }
    let h_overlap = |a: [f32; 4], b: [f32; 4]| (a[0] + a[2]).min(b[0] + b[2]) - a[0].max(b[0]);
    let v_overlap = |a: [f32; 4], b: [f32; 4]| (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);

    // The scroll bar belonging to `thumbs` sits along `thumbs`'s left or right edge.
    let bars: Vec<&ElementInfo> = elems
        .iter()
        .filter(|e| {
            !e.exiting
                && !e.virtual_extent
                && e.rect[2] > 0.0
                && e.rect[3] > 0.0
                && matches!(e.key.as_deref(), Some("scroll-bar" | "thumb-slot" | "thumb"))
                && e.rect[0] >= tr[0] - 1.0
                && e.rect[0] + e.rect[2] <= tr[0] + tr[2] + 1.0
                && v_overlap(e.rect, tr) > 1.0
        })
        .collect();
    let grip = elems.iter().find(|e| !e.exiting && e.key.as_deref() == Some("sidebar-grip") && e.rect[2] > 0.0);

    for e in elems {
        if !is_live(e) || e.rect[2] <= 0.0 || e.rect[3] <= 0.0 {
            continue;
        }
        let Some(k) = e.key.as_deref() else { continue };
        let is_plus = k == "gap-plus";
        let is_strip = k == "gap-before" || k == "gap-after";
        if !is_plus && !is_strip {
            continue;
        }
        if is_plus
            && (e.rect[0] < tr[0] - 0.5 || e.rect[0] + e.rect[2] > tr[0] + tr[2] + 0.5)
            && out.len() < MAX_VIOLATIONS
        {
            out.push(format!("SIDEBAR GAP BOUNDS {k}={:?} outside thumbs={tr:?}", e.rect));
        }
        for bar in &bars {
            let ox = h_overlap(e.rect, bar.rect);
            if ox > 0.0 && v_overlap(e.rect, bar.rect) > 0.0 && out.len() < MAX_VIOLATIONS {
                out.push(format!(
                    "SIDEBAR GAP OVERLAP {k}={:?} overlaps {:?}={:?} by {ox:.2}pt",
                    e.rect, bar.key, bar.rect
                ));
            }
        }
        if is_plus
            && let Some(g) = grip
            && h_overlap(e.rect, g.rect) > 0.0
            && v_overlap(e.rect, g.rect) > 0.0
            && out.len() < MAX_VIOLATIONS
        {
            out.push(format!(
                "SIDEBAR GAP OVERLAP {k}={:?} overlaps sidebar-grip={:?}",
                e.rect, g.rect
            ));
        }
    }
}

/// The visible words of each live alert, gathered from the alert row and its descendant text.
/// A dialog's alert row has no text of its own, so scanning only its node would miss the message.
fn alert_text(elems: &[ElementInfo], idx: usize) -> String {
    let mut parts = Vec::new();
    for (j, e) in elems.iter().enumerate() {
        if j != idx && !is_ancestor(elems, j, idx) {
            continue;
        }
        if let Some(t) = e.text.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            parts.push(t);
        }
    }
    parts.join(" ")
}

/// Every live alert's words in tree order (inside and outside dialogs).
pub fn visible_alert_texts(elems: &[ElementInfo]) -> Vec<String> {
    elems
        .iter()
        .enumerate()
        .filter(|(_, e)| is_alert(e))
        .map(|(i, _)| alert_text(elems, i))
        .filter(|t| !t.is_empty())
        .collect()
}

/// Every live alert's words that sit inside a live dialog.
pub fn dialog_alert_texts(elems: &[ElementInfo]) -> Vec<String> {
    let dialogs: Vec<usize> = elems
        .iter()
        .enumerate()
        .filter(|(_, e)| is_live(e) && e.role == "dialog")
        .map(|(i, _)| i)
        .collect();
    elems
        .iter()
        .enumerate()
        .filter(|(i, e)| is_alert(e) && dialogs.iter().any(|&d| *i == d || is_ancestor(elems, *i, d)))
        .map(|(i, _)| alert_text(elems, i))
        .filter(|t| !t.is_empty())
        .collect()
}

/// Alerts still visible after a dialog closed whose words belonged to that dialog's inline errors.
pub fn stale_alert_violations(elems: &[ElementInfo], closed: &[String]) -> Vec<String> {
    let live = visible_alert_texts(elems);
    let mut out = Vec::new();
    for old in closed.iter().map(String::as_str).filter(|t| !t.is_empty()) {
        for now in &live {
            if now.as_str() == old || now.contains(old) || old.contains(now.as_str()) {
                out.push(format!("STALE ALERT after close: was {old:?}, still {now:?}"));
                if out.len() >= MAX_VIOLATIONS {
                    return out;
                }
            }
        }
    }
    out
}

fn instance_visible<S: 'static>(rt: &Runtime<S>, inst: &render::Instance) -> Option<[f32; 4]> {
    let [x, y, w, h] = inst.rect;
    let mut c = inst.clip;
    if let Some(node) = rt.spatial_nodes().get(inst.spatial_id() as usize) {
        c = [c[0].max(node.clip[0]), c[1].max(node.clip[1]), c[2].min(node.clip[2]), c[3].min(node.clip[3])];
    }
    let (x0, y0) = (x.max(c[0]), y.max(c[1]));
    let (x1, y1) = ((x + w).min(c[2]), (y + h).min(c[3]));
    (x1 > x0 + 0.05 && y1 > y0 + 0.05).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// Check painted glyphs and selection rects of multiline note editors (`note-text`,
/// `note-row-text`) against their owning field and popover/sidebar bounds (#912).
fn check_painted_note_fields<S: 'static>(rt: &Runtime<S>, elems: &[ElementInfo], out: &mut Vec<String>) {
    // `Instance::rect` and `SpatialNode::clip` are in device pixels, while `ElementInfo::rect` is
    // in view points (`window_scale * zoom` device pixels per view point).
    let px = rt.input_scale();
    let px = if px.is_finite() && px > 0.0 { px } else { 1.0 };
    let left_eps = 2.0 * px;
    let right_eps = 0.5 * px + 0.5;
    let vis_eps = 0.5 * px + 0.5;
    let own_eps = 1.0 * px + 0.5;
    let scale_rect = |r: [f32; 4]| [r[0] * px, r[1] * px, r[2] * px, r[3] * px];

    for (text_key, box_key) in [("note-text", "note-field"), ("note-row-text", "note-row-field")] {
        let Some(field) = elems.iter().find(|e| is_live(e) && e.key.as_deref() == Some(text_key)) else {
            continue;
        };
        let outer = scale_rect(
            elems
                .iter()
                .find(|e| is_live(e) && e.key.as_deref() == Some(box_key))
                .map_or(field.rect, |e| e.rect),
        );
        let fr = scale_rect(field.rect);
        if fr[2] <= 1.0 || fr[3] <= 1.0 {
            continue;
        }
        let (left, top, right, bottom) = (outer[0], outer[1], outer[0] + outer[2], outer[1] + outer[3]);

        // Selection rects when this note editor is focused must not escape the field horizontally
        // (raw) or escape the outer field box (visible).
        if field.focused {
            for &idx in &rt.core().paint.selection_rect_indices {
                let Some(sel) = rt.instances().get(idx) else { continue };
                if let Some(v) = instance_visible(rt, sel)
                    && (v[0] < left - vis_eps
                        || v[1] < top - vis_eps
                        || v[0] + v[2] > right + vis_eps
                        || v[1] + v[3] > bottom + vis_eps)
                {
                    if out.len() < MAX_VIOLATIONS {
                        out.push(format!(
                            "SELECTION OVERFLOW {text_key}: visible={v:?} escapes {box_key}={outer:?} (px={px})"
                        ));
                    }
                    break;
                }
                if sel.rect[0] < fr[0] - left_eps || sel.rect[0] + sel.rect[2] > fr[0] + fr[2] + right_eps {
                    if out.len() < MAX_VIOLATIONS {
                        out.push(format!(
                            "SELECTION UNWRAPPED {text_key}: rect={:?} escapes field=[{:.1}, {:.1}] (px={px})",
                            sel.rect,
                            fr[0],
                            fr[0] + fr[2]
                        ));
                    }
                    break;
                }
            }
        }

        // Glyphs belonging to a spatial node clipped inside `outer` must stay within `outer`
        // visibly and within `field` horizontally (wrapped, not overflowing past the right edge).
        for inst in rt.instances() {
            if inst.kind() != Some(render::Kind::Glyph) {
                continue;
            }
            let Some(node) = rt.spatial_nodes().get(inst.spatial_id() as usize) else { continue };
            let c = node.clip;
            let owned = c[0] >= left - own_eps
                && c[1] >= top - own_eps
                && c[0] < right
                && c[2] <= right + own_eps
                && c[2] > left
                && c[3] <= bottom + own_eps;
            if !owned {
                continue;
            }
            if inst.rect[0] < fr[0] - left_eps || inst.rect[0] + inst.rect[2] > fr[0] + fr[2] + right_eps {
                if out.len() < MAX_VIOLATIONS {
                    out.push(format!(
                        "GLYPH OVERFLOW X {text_key}: glyph={:?} escapes field=[{:.1}, {:.1}] (px={px})",
                        inst.rect,
                        fr[0],
                        fr[0] + fr[2]
                    ));
                }
                break;
            }
            if let Some(v) = instance_visible(rt, inst)
                && (v[0] < left - vis_eps
                    || v[1] < top - vis_eps
                    || v[0] + v[2] > right + vis_eps
                    || v[1] + v[3] > bottom + vis_eps)
            {
                if out.len() < MAX_VIOLATIONS {
                    out.push(format!(
                        "GLYPH OVERFLOW {text_key}: visible={v:?} escapes {box_key}={outer:?} (px={px})"
                    ));
                }
                break;
            }
        }
    }
}

/// Full runtime layout-geometry and painted note-field check.
pub fn check_runtime<S: 'static>(rt: &Runtime<S>) -> Vec<String> {
    let elems = rt.elements();
    let mut out = check_elements(&elems, rt.viewport());
    check_painted_note_fields(rt, &elems, &mut out);
    out
}

/// Format a non-empty violation list as `Err(...)`.
pub fn require_clean<S: 'static>(rt: &Runtime<S>, label: &str) -> Result<(), String> {
    let v = check_runtime(rt);
    if v.is_empty() {
        Ok(())
    } else {
        Err(format!("{label}: {} layout violation(s): {}", v.len(), v.join(" | ")))
    }
}