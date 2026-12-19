//! The owner requested write-on as part of the ink itself. The controls and typed text
//! stay instantaneous; Reduce Motion goes directly to the settled impression.
use super::{App, Create, El, PAD, Pixels, Tx, el, engine, ink_rgb, set_error, store, t};
use reader_ink::{Drawing, Frame, SETTLE};
use rune::time::{Instant, now};
use std::cell::Cell;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Duration;

pub(crate) const MARK_INK: u32 = 0x1A00_0000;
const EXPORT: [u32; 2] = [1792, 640];

// Belongs to one revision of one dialog. Closing it or editing the signature drops
// the receiver, so even a late GPU callback cannot place a stale signature.
struct Export {
    start: Instant,
    send: Sender<Option<Vec<u8>>>,
    receive: Receiver<Option<Vec<u8>>>,
    submitted: Cell<bool>,
}

#[derive(Default)]
pub(super) struct Animation {
    drawing: Drawing,
    text: String,
    start: Option<Instant>,
    offset: f32,
    time: f32,
    software: Option<Pixels>,
    #[cfg(target_arch = "wasm32")]
    browser: bool,
    export: Option<Export>,
    reduced: Cell<bool>,
    cached: Cell<bool>,
}

impl Animation {
    fn elapsed(&self) -> f32 {
        self.offset
            + self
                .start
                .map_or(0.0, |start| start.elapsed().as_secs_f32())
    }

    fn settled(&self) -> f32 {
        self.drawing.duration + SETTLE
    }
}

pub(super) fn refresh(s: &mut App, replay: bool) {
    let Some(c) = s.edit.sg.create.as_mut() else {
        return;
    };
    if c.material.is_none() || c.mode == 2 {
        c.anim = Animation::default();
        return;
    }
    let a = &mut c.anim;
    a.export = None;
    c.error = None;
    let text = if c.mode == 1 {
        s.edit.sg.text.text.trim()
    } else {
        ""
    };
    if !text.is_empty() && !reader_ink::supported(text) {
        c.error = Some(t::sign_ink_error().into());
        *a = Animation::default();
        return;
    }
    if !replay && c.mode == 1 && !text.is_empty() && text == a.text {
        return;
    }
    a.cached.set(false);
    let mut drawing = if c.mode == 0 {
        reader_ink::drawn(&c.strokes)
    } else {
        reader_ink::typed(text, c.style)
    };
    // Don't restart an already-written prefix on every key. Bound the backlog
    // when the typist is faster than the pen, and start pasted text at the nib.
    let offset = if replay {
        0.0
    } else if c.mode == 0 {
        drawing.duration
    } else if !a.text.is_empty() && text.starts_with(&a.text) {
        drawing.continue_from(&a.drawing, &a.text, text, a.elapsed().min(a.settled()))
    } else if !text.is_empty() && a.text.starts_with(text) {
        drawing.duration
    } else {
        0.0
    };
    a.text = text.into();
    a.drawing = drawing;
    a.offset = offset;
    a.time = offset;
    a.start = Some(now());
    #[cfg(target_arch = "wasm32")]
    {
        a.browser = !s.headless;
        if a.browser {
            reader_ink_webgl::animate(&a.drawing, c.material.unwrap(), ink_rgb(c.ink), offset);
            return;
        }
    }
    if s.headless
        || rune::gpu_ready_instant().is_none()
        || (!cfg!(target_arch = "wasm32") && !crate::gpu::enabled())
    {
        a.software.get_or_insert_with(Pixels::new);
        paint_cpu(c);
    } else {
        a.software = None;
    }
    crate::boot::wake();
}

fn frame(c: &Create, settled: bool) -> Option<Frame> {
    let a = &c.anim;
    let time = if settled || a.reduced.get() {
        a.settled()
    } else {
        a.time
    };
    Some(a.drawing.frame(c.material?, ink_rgb(c.ink), time))
}

fn paint_cpu(c: &Create) {
    if let Some(px) = &c.anim.software
        && let Some(frame) = frame(c, false)
    {
        px.set(448, 160, reader_ink::raster(&frame, 448, 160));
    }
}

pub(super) fn layer(c: &Create) -> El {
    let a = &c.anim;
    #[cfg(target_arch = "wasm32")]
    if a.browser {
        return el()
            .key("sign-preview")
            .absolute(0., 0.)
            .size(PAD[0], PAD[1]);
    }
    let layer = if let Some(px) = &a.software {
        el().pixels(px)
    } else {
        rune::effect(MARK_INK).effect_data([
            a.time,
            c.ink as f32,
            c.style as u32 as f32,
            a.export.is_some() as u8 as f32,
        ])
    };
    layer
        .key("sign-preview")
        .absolute(0.0, 0.0)
        .size(PAD[0], PAD[1])
}

pub(crate) fn ink_cached(s: &App) -> bool {
    s.edit
        .sg
        .create
        .as_ref()
        .is_some_and(|c| c.anim.cached.get() && c.anim.export.is_none())
}

pub(crate) fn prepare_ink(s: &App) -> Option<(Frame, bool)> {
    let c = s.edit.sg.create.as_ref()?;
    let export = c
        .anim
        .export
        .as_ref()
        .is_some_and(|e| !e.submitted.replace(true));
    let frame = frame(c, c.anim.export.is_some())?;
    c.anim
        .cached
        .set(!export && (c.anim.reduced.get() || c.anim.time >= c.anim.settled()));
    Some((frame, export))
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

pub(super) fn save(s: &mut App) -> bool {
    let Some(c) = s.edit.sg.create.as_mut() else {
        return false;
    };
    if c.mode == 2 || c.material.is_none() {
        return false;
    }
    if c.anim.drawing.strokes.is_empty() {
        set_error(s, t::sign_ink_error().into());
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
            && let Some(settled) = frame(c, true)
        {
            reader_ink_webgl::export(&settled, finish_ink(s));
        }
        crate::boot::wake();
    }
    true
}

fn complete(s: &mut App, pixels: Option<Vec<u8>>) {
    let Some(c) = s.edit.sg.create.as_mut() else {
        return;
    };
    c.anim.export = None;
    let [w, h] = EXPORT;
    let rgba = match pixels {
        Some(data) => data,
        None => {
            let Some(frame) = frame(c, true) else { return };
            reader_ink::raster(&frame, w, h)
        }
    };
    match engine::texture(w, h, &rgba) {
        Ok(sig) => store(s, sig),
        Err(e) => set_error(s, t::sign_cant_keep(e)),
    }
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
        .is_some_and(|c| c.anim.browser && !c.anim.drawing.strokes.is_empty());
    // A replacement browser device has no canvas until the current
    // revision is submitted again, even if the pen stopped long ago.
    if active
        && reader_ink_webgl::needs_preview()
        && let Some(c) = &s.edit.sg.create
        && let Some(material) = c.material
    {
        let a = &c.anim;
        reader_ink_webgl::animate(
            &a.drawing,
            material,
            ink_rgb(c.ink),
            a.elapsed().min(a.settled()),
        );
    }
    let rect = active.then(|| {
        cx.layout_with("sign-pad", |r| [r[0], r[1], r[2], r[3]])
            .unwrap_or_default()
    });
    reader_ink_webgl::position(rect, cx.is_reduced_motion());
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
    if let Some(e) = &a.export {
        if let Ok(pixels) = e.receive.try_recv() {
            complete(s, pixels);
            return true;
        }
        // A lost device need not deliver a mapping callback.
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
    if a.start.is_none() || a.drawing.strokes.is_empty() {
        return false;
    }
    a.time = if a.reduced.get() {
        a.settled()
    } else {
        a.elapsed().min(a.settled())
    };
    if a.time < a.settled() {
        tx.wake_after(Duration::ZERO);
    } else {
        a.start = None;
        a.offset = a.time;
    }
    paint_cpu(c);
    true
}
