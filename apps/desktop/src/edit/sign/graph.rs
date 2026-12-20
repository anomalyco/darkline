//! The selected package supplies an ordered graph and a reducer's signature grant.
//! Shape at input time. Animation and export hold no worker or document handles.
use super::{App, Create, El, PAD, Pixels, Tx, el, engine, ink_rgb, set_error, t};
use reader_ink::{Drawing, SETTLE};
use reader_plugin_gpu::{Frame, Graph};
use reader_plugins::{Capability, Edit, Package};
use rune::time::{Instant, now};
use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

pub(crate) const MARK_INK: u32 = 0x1A00_0000;
const EXPORT: [u32; 2] = [1792, 640];

static CONTOUR: Graph = Graph {
    deposit: include_str!("../../../../../crates/plugins/examples/contour/deposit.wgsl"),
    material: include_str!("../../../../../crates/plugins/examples/contour/material.wgsl"),
    entries: &["fs_outline"],
};

pub(super) fn program(entry: &crate::plugins::Entry) -> Option<&'static Graph> {
    *entry.signature_graph.get_or_init(|| register(&entry.package))
}

fn register(package: &Package) -> Option<&'static Graph> {
    let shader = package.manifest.shader.as_ref()?;
    if !package.manifest.has(Capability::GpuOffscreen) || shader.passes.len() != 2 {
        return None;
    }
    let passes = [
        &package.assets.get(&shader.passes[0])?[..],
        &package.assets.get(&shader.passes[1])?[..],
    ];
    if CONTOUR.matches(&passes) {
        return Some(&CONTOUR);
    }
    // Intern the exact registered tables. This binds the trusted fast shaper to
    // the same bytes without rescanning 310 KiB at every text input or replay.
    let faces = reader_plugins::handwriting_tables(package)?;
    reader_ink::registered(&faces).then_some(&reader_ink_gpu::GRAPH)
}

pub(super) fn handwriting(entry: &crate::plugins::Entry) -> bool {
    program(entry).is_some_and(|graph| std::ptr::eq(graph, &reader_ink_gpu::GRAPH))
}

pub(crate) fn active(s: &App) -> Option<&'static Graph> {
    let c = s.edit.sg.create.as_ref()?;
    let (_, entry) = super::active_style(s, c)?;
    let graph = c.anim.graph?;
    if c.anim.target != Some(crate::plugins::Target::new(entry)) {
        return None;
    }
    (entry.frame.as_ref()?.edit == Some(Edit::Signature)).then_some(graph)
}

struct Export {
    start: Instant,
    send: Sender<Option<Vec<u8>>>,
    receive: Receiver<Option<Vec<u8>>>,
    submitted: Cell<bool>,
}

#[derive(Default)]
pub(super) struct Animation {
    graph: Option<&'static Graph>,
    target: Option<crate::plugins::Target>,
    geometry: Vec<[f32; 8]>,
    drawing: Option<Drawing>,
    text: String,
    offset: f32,
    #[cfg(target_arch = "wasm32")]
    browser: bool,
    start: Option<Instant>,
    duration: f32,
    clock: [f32; 3],
    software: Option<Pixels>,
    export: Option<Export>,
    reduced: Cell<bool>,
    cached: Cell<bool>,
}

pub(crate) struct Geometry<'a> {
    data: &'a [[f32; 8]],
    shaped: Option<reader_ink::Frame>,
    color: [f32; 3],
    clock: [f32; 3],
}

impl Geometry<'_> {
    pub(crate) fn frame(&self) -> Frame<'_> {
        if let Some(shaped) = &self.shaped {
            return reader_ink_gpu::bind(shaped, self.clock);
        }
        Frame {
            segments: self.data,
            material: 0,
            color: self.color,
            seed: 0,
            clock: self.clock,
        }
    }
}

// Flatten the host's typed outlines in pad coordinates, retaining contour breaks.
fn contours(c: &Create, text: &str) -> Vec<[f32; 8]> {
    let mut geometry = Vec::new();
    let mut emit = |a: [f32; 2], b: [f32; 2], radius: f32| {
        if geometry.len() < 32768 {
            let t = geometry.len() as f32;
            geometry.push([a[0], a[1], radius, t, b[0], b[1], radius, t + 1.]);
        }
    };
    if c.mode == 0 {
        for stroke in &c.strokes {
            if let [p] = stroke.as_slice() {
                emit(*p, *p, 1.55);
            }
            for [a, b] in stroke.array_windows() {
                emit(*a, *b, 1.55);
            }
        }
    } else if text.len() <= 256
        && let Some(font) = super::font()
        && let Ok(engine::Signature {
            ink: engine::Ink::Outlines { segs },
            size,
            ..
        }) = engine::typed(text, font, [0.; 3])
    {
        use engine::Seg;
        let scale = ((PAD[0] - 24.) / size[0]).min((PAD[1] - 16.) / size[1]);
        let point = |[x, y]: [f32; 2]| [(x - size[0] * 0.5) * scale + 224., (y - size[1] * 0.5) * scale + 80.];
        let mut p = [0.; 2];
        let mut start = p;
        for seg in segs {
            match seg {
                Seg::M(q) => {
                    p = point(q);
                    start = p;
                }
                Seg::L(q) => {
                    let q = point(q);
                    emit(p, q, 0.68);
                    p = q;
                }
                Seg::Z => {
                    emit(p, start, 0.68);
                    p = start;
                }
                Seg::C(a, b, q) => {
                    let (o, a, b, q) = (p, point(a), point(b), point(q));
                    for i in 1..=6 {
                        let t = i as f32 / 6.;
                        let u = 1. - t;
                        let xy = |j: usize| u * u * u * o[j] + 3. * u * t * (u * a[j] + t * b[j]) + t * t * t * q[j];
                        let v = [xy(0), xy(1)];
                        emit(p, v, 0.68);
                        p = v;
                    }
                }
            }
        }
    }
    let duration = 1. / (geometry.len().max(1) as f32);
    for pair in &mut geometry {
        pair[3] *= duration;
        pair[7] *= duration;
    }
    geometry
}

pub(super) fn refresh(s: &mut App, replay: bool) {
    let Some(c) = s.edit.sg.create.as_ref() else { return };
    let selected = super::active_style(s, c);
    let target = selected.map(|(_, entry)| crate::plugins::Target::new(entry));
    let graph = selected.and_then(|(_, entry)| program(entry));
    let shaped = selected.filter(|(_, entry)| handwriting(entry)).map(|_| {
        let text = if c.mode == 1 { s.edit.sg.text.text.trim() } else { "" };
        let drawing = if c.mode == 0 {
            reader_ink::drawn(&c.strokes)
        } else {
            let drawing = reader_ink::typed(text, c.hand);
            if !text.is_empty() && drawing.strokes.is_empty() {
                return None;
            }
            drawing
        };
        Some((drawing, text.to_owned()))
    });
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    let Some(graph) = graph else {
        c.anim = Animation::default();
        return;
    };
    if let Some(shaped) = shaped {
        c.error = None;
        let Some((mut drawing, text)) = shaped else {
            c.anim = Animation::default();
            c.error = Some(t::sign_ink_error().into());
            return;
        };
        let a = &c.anim;
        let offset = if replay {
            0.
        } else if c.mode == 0 {
            drawing.duration
        } else if let Some(old) = &a.drawing
            && !a.text.is_empty()
            && text.starts_with(&a.text)
        {
            let elapsed = a.start.map_or(a.clock[0], |start| {
                (a.offset + start.elapsed().as_secs_f32()).min(a.duration)
            });
            drawing.continue_from(old, &a.text, &text, elapsed)
        } else if !text.is_empty() && a.text.starts_with(&text) {
            drawing.duration
        } else {
            0.
        };
        let software = s.headless
            || (!cfg!(target_arch = "wasm32") && (rune::gpu_ready_instant().is_none() || !crate::gpu::enabled()));
        let duration = drawing.duration + SETTLE;
        let animate = !software && !drawing.strokes.is_empty();
        c.anim = Animation {
            graph: Some(graph),
            target,
            text,
            offset,
            duration,
            start: animate.then(now),
            clock: [if animate { offset } else { duration }, 0., 0.],
            software: software.then(Pixels::new),
            drawing: Some(drawing),
            ..Default::default()
        };
        #[cfg(target_arch = "wasm32")]
        // Selecting a hand/material also prepares an empty pad. Creating the browser
        // surface on the first character instead cost 95–104 ms on the timed paths.
        if !software && let (Some(drawing), Some(material)) = (&c.anim.drawing, c.material) {
            c.anim.browser = true;
            reader_ink_webgl::animate(drawing, material, ink_rgb(c.ink), offset);
        }
        paint_cpu(c);
        crate::boot::wake();
        return;
    }
    let geometry = contours(c, s.edit.sg.text.text.trim());
    let software =
        s.headless || rune::gpu_ready_instant().is_none() || (!cfg!(target_arch = "wasm32") && !crate::gpu::enabled());
    let animate = replay && !software && !geometry.is_empty();
    c.anim = Animation {
        graph: Some(graph),
        target,
        geometry,
        start: animate.then(now),
        duration: 1.,
        clock: [if animate { 0. } else { 1. }, 0., 0.],
        software: software.then(Pixels::new),
        ..Default::default()
    };
    paint_cpu(c);
    crate::boot::wake();
}

fn raster(c: &Create, w: u32, h: u32) -> Vec<u8> {
    if let (Some(drawing), Some(material)) = (&c.anim.drawing, c.material) {
        let frame = drawing.frame(material, ink_rgb(c.ink), c.anim.duration);
        return reader_ink::raster(&frame, w, h);
    }
    let mut rgba = vec![0u8; w as usize * h as usize * 4];
    let scale = w as f32 / PAD[0];
    let color = ink_rgb(c.ink).map(|v| (v * 255.).round() as u8);
    for &[x, y, r, _, u, v, _, _] in &c.anim.geometry {
        let dx = u - x;
        let dy = v - y;
        let len = (dx * dx + dy * dy).max(1e-8);
        let range = |a: f32, b: f32, n: u32| {
            ((a.min(b) - r) * scale - 1.) as u32..(((a.max(b) + r) * scale + 1.) as u32).min(n)
        };
        for j in range(y, v, h) {
            for i in range(x, u, w) {
                let px = (i as f32 + 0.5) / scale - x;
                let py = (j as f32 + 0.5) / scale - y;
                let t = ((px * dx + py * dy) / len).clamp(0., 1.);
                let alpha = (0.5 + (r - (px - t * dx).hypot(py - t * dy)) * scale).clamp(0., 1.);
                let k = ((j * w + i) * 4) as usize;
                rgba[k..k + 3].copy_from_slice(&color);
                rgba[k + 3] = rgba[k + 3].max((alpha * 255.).round() as u8);
            }
        }
    }
    rgba
}

fn paint_cpu(c: &Create) {
    if let Some(px) = &c.anim.software {
        px.set(448, 160, raster(c, 448, 160));
    }
}

pub(super) fn layer(c: &Create) -> El {
    let a = &c.anim;
    #[cfg(target_arch = "wasm32")]
    if a.browser {
        return el().key("sign-preview").absolute(0., 0.).size(PAD[0], PAD[1]);
    }
    let layer = if let Some(px) = &a.software {
        el().pixels(px)
    } else {
        rune::effect(MARK_INK).effect_data([
            a.clock[0],
            c.ink as f32,
            a.geometry.len() as f32,
            a.export.is_some() as u8 as f32,
        ])
    };
    layer.key("sign-preview").absolute(0., 0.).size(PAD[0], PAD[1])
}

pub(crate) fn ink_cached(s: &App) -> bool {
    s.edit
        .sg
        .create
        .as_ref()
        .is_some_and(|c| c.anim.cached.get() && c.anim.export.is_none())
}

pub(crate) fn prepare_ink(s: &App) -> Option<(Geometry<'_>, bool)> {
    let c = s.edit.sg.create.as_ref()?;
    let a = &c.anim;
    let export = a.export.as_ref().is_some_and(|e| !e.submitted.replace(true));
    let mut clock = a.clock;
    if a.export.is_some() || a.reduced.get() {
        clock[0] = a.duration;
    }
    a.cached.set(!export && clock[0] >= a.duration);
    Some((
        Geometry {
            data: &a.geometry,
            shaped: a
                .drawing
                .as_ref()
                .zip(c.material)
                .map(|(drawing, material)| drawing.frame(material, ink_rgb(c.ink), clock[0])),
            color: ink_rgb(c.ink),
            clock,
        },
        export,
    ))
}

pub(crate) fn finish_ink(s: &App) -> impl FnOnce(Option<Vec<u8>>) + Send + 'static {
    let send = s
        .edit
        .sg
        .create
        .as_ref()
        .and_then(|c| c.anim.export.as_ref())
        .map(|e| e.send.clone());
    move |rgba| {
        if let Some(send) = send
            && send.send(rgba).is_ok()
        {
            crate::boot::wake();
        }
    }
}

pub(super) fn save(s: &mut App) {
    if active(s).is_none() {
        set_error(s, t::plugins_busy().into());
        return;
    }
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    if c.anim.geometry.is_empty() && c.anim.drawing.as_ref().is_none_or(|d| d.strokes.is_empty()) {
        let message = if c.mode == 1 {
            t::sign_need_name()
        } else {
            t::sign_need_drawing()
        };
        set_error(s, message.into());
    } else if c.anim.software.is_some() {
        complete(s, None);
    } else if c.anim.export.is_none() {
        let (send, receive) = mpsc::channel();
        c.anim.export = Some(Export {
            start: now(),
            send,
            receive,
            submitted: Cell::new(false),
        });
        #[cfg(target_arch = "wasm32")]
        if c.anim.browser
            && let (Some(drawing), Some(material)) = (&c.anim.drawing, c.material)
        {
            let settled = drawing.frame(material, ink_rgb(c.ink), c.anim.duration);
            reader_ink_webgl::export(&settled, finish_ink(s));
        }
        crate::boot::wake();
    }
}

fn complete(s: &mut App, pixels: Option<Vec<u8>>) {
    if active(s).is_none() {
        return;
    }
    let Some(c) = s.edit.sg.create.as_mut() else { return };
    c.anim.export = None;
    let [w, h] = EXPORT;
    let rgba = pixels.unwrap_or_else(|| raster(c, w, h));
    match engine::texture(w, h, &rgba) {
        Ok(sig) => {
            let ready = super::thumb(&sig, 36., s.scale.max(1.));
            super::keep(s, sig, ready);
        }
        Err(e) => set_error(s, t::sign_cant_keep(e)),
    }
}

pub(crate) fn motion(s: &App, reduced: bool) {
    if let Some(c) = &s.edit.sg.create {
        c.anim.reduced.set(reduced);
    }
}

pub(crate) fn tick(s: &mut App, tx: &mut Tx) -> bool {
    let Some(c) = s.edit.sg.create.as_mut() else {
        return false;
    };
    let a = &mut c.anim;
    if let Some(target) = a.target
        && !s
            .plugins
            .entries
            .iter()
            .any(|e| e.enabled && crate::plugins::Target::new(e) == target)
    {
        c.anim = Animation::default();
        c.style = None;
        return true;
    }
    if let Some(e) = &a.export {
        if let Ok(pixels) = e.receive.try_recv() {
            complete(s, pixels);
            return true;
        }
        let remaining = Duration::from_secs(2).saturating_sub(e.start.elapsed());
        if remaining.is_zero() {
            complete(s, None);
            return true;
        }
        tx.wake_after(remaining);
    }
    #[cfg(target_arch = "wasm32")]
    if a.browser {
        return false;
    }
    let Some(start) = a.start else { return false };
    let time = if a.reduced.get() {
        a.duration
    } else {
        (a.offset + start.elapsed().as_secs_f32()).min(a.duration)
    };
    a.clock = [time, time - a.clock[0], a.clock[2] + 1.];
    if time < a.duration {
        tx.wake_after(Duration::ZERO);
    } else {
        a.start = None;
    }
    true
}

/// A worker frame replaces the gesture preview without deserializing a single point.
/// Ignore replies from a different dialog, a cleared pad, or a previous generation.
pub(super) fn receive(s: &mut App) -> bool {
    let Some(c) = s.edit.sg.create.as_ref() else {
        return false;
    };
    if c.mode != 0 || c.strokes.is_empty() || !c.anim.graph.is_some_and(|g| std::ptr::eq(g, &CONTOUR)) {
        return false;
    }
    let Some((i, entry)) = super::active_style(s, c) else {
        return false;
    };
    if entry.busy() || c.anim.target != Some(crate::plugins::Target::new(entry)) {
        return false;
    }
    let Some(frame) = s.plugins.entries[i].frame.as_mut() else {
        return false;
    };
    if frame.segments.is_empty() {
        return false;
    }
    let Some(c) = s.edit.sg.create.as_mut() else {
        return false;
    };
    c.anim.geometry = std::mem::take(&mut frame.segments);
    c.anim.cached.set(false);
    paint_cpu(c);
    true
}

pub(super) fn worker_strokes(c: &Create) -> bool {
    c.anim.graph.is_some_and(|g| std::ptr::eq(g, &CONTOUR))
}

pub(crate) fn target(s: &App) -> Option<crate::plugins::Target> {
    let a = &s.edit.sg.create.as_ref()?.anim;
    active(s)?;
    a.software.is_none().then_some(a.target).flatten()
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn position(s: &App, cx: &mut rune::Cx<App>) {
    if s.edit.sg.create.is_none() {
        reader_ink_webgl::release();
        return;
    }
    let active = s
        .edit
        .sg
        .create
        .as_ref()
        .is_some_and(|c| c.anim.browser && c.anim.drawing.as_ref().is_some_and(|d| !d.strokes.is_empty()));
    // A replacement browser device has no canvas until the current
    // revision is submitted again, even if the pen stopped long ago.
    if active
        && reader_ink_webgl::needs_preview()
        && let Some(c) = &s.edit.sg.create
        && let Some(material) = c.material
        && let Some(drawing) = &c.anim.drawing
    {
        let a = &c.anim;
        reader_ink_webgl::animate(
            drawing,
            material,
            ink_rgb(c.ink),
            (a.offset + a.start.map_or(0., |t| t.elapsed().as_secs_f32())).min(a.duration),
        );
    }
    let rect = active.then(|| {
        cx.layout_with("sign-pad", |r| [r[0], r[1], r[2], r[3]])
            .unwrap_or_default()
    });
    reader_ink_webgl::position(rect, cx.is_reduced_motion());
}
