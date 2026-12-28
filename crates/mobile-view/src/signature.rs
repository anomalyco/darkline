//! Signatures: drawn on a pad, typed in the script face, or from a picture with its paper taken
//! out. Kept signatures live in memory for this visit (the browser host stores them in IndexedDB
//! through Request::SignSave / SignDelete) and are placed as stamp annotations on the current page.

use super::*;
use reader_ops::edit::annots;
use reader_ops::edit::sign::{self as engine, Signature};
use rune::{Pixels, TextEdit};

/// The inks: the theme's light scales (signatures sit on paper), black at step 12 and blue at
/// step 11 (#0069db, as markup's pen uses). Values are converted to sRGB for PDF DeviceRGB.
const INKS: [(&str, u8); 2] = [("ink", 12), ("blue", 11)];
pub(super) const STROKE: f32 = 2.5;
const HEIGHT: f64 = 36.0;
const MAX_W: f64 = 220.0;

#[cfg(not(target_arch = "wasm32"))]
static FONT: &[u8] = include_bytes!("../../../apps/desktop/assets/DancingScript.ttf");

#[cfg(target_arch = "wasm32")]
static FONT: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();

fn font() -> Option<&'static [u8]> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        Some(FONT)
    }
    #[cfg(target_arch = "wasm32")]
    {
        FONT.get().map(Vec::as_slice)
    }
}

pub(super) fn ink_color(i: usize) -> Color {
    let (scale, step) = INKS[i % INKS.len()];
    rune_theme_opencode::scale(scale, false, step)
}

/// Ink as sRGB 0..1 for PDF DeviceRGB, matching the live pad's strokes.
pub(super) fn ink_rgb(i: usize) -> [f32; 3] {
    let c = ink_color(i);
    [c.r, c.g, c.b].map(rune::color::srgb_encode)
}

pub(super) struct Preview {
    pub px: Pixels,
    pub w: f32,
    pub h: f32,
}

pub(super) struct Kept {
    pub id: String,
    pub sig: Signature,
    pub preview: Option<Preview>,
}

pub(super) struct State {
    pub kept: Vec<Kept>,
    pub creating: bool,
    /// 0 draw, 1 type, 2 image.
    pub mode: usize,
    pub ink: usize,
    pub strokes: Vec<Vec<[f32; 2]>>,
    pub active: Option<u64>,
    pub text: TextEdit,
    pub image: Option<Signature>,
    pub image_preview: Option<Preview>,
    pub type_preview: Option<Preview>,
    pub error: Option<String>,
    pub pending: Option<Signature>,
    #[cfg(target_arch = "wasm32")]
    font_requested: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            kept: vec![],
            creating: false,
            mode: 0,
            ink: 0,
            strokes: vec![],
            active: None,
            text: TextEdit::new(""),
            image: None,
            image_preview: None,
            type_preview: None,
            error: None,
            pending: None,
            #[cfg(target_arch = "wasm32")]
            font_requested: false,
        }
    }
}

impl State {
    fn reset_draft(&mut self) {
        self.creating = true;
        self.mode = 0;
        self.ink = 0;
        self.strokes.clear();
        self.active = None;
        self.text = TextEdit::new("");
        self.image = None;
        self.image_preview = None;
        self.type_preview = None;
        self.error = None;
    }
}

fn preview(sig: &Signature, height: f32) -> Option<Preview> {
    let (w, h, data) = engine::render(sig, height.round().max(1.) as u32).ok()?;
    let px = Pixels::new();
    px.set(w, h, data);
    Some(Preview { px, w: w as f32, h: h as f32 })
}

impl MobileView {
    /// Opens the signatures sheet for the page in view: kept signatures when there are any,
    /// otherwise the new-signature form. Bars and the Tools list call this; direct
    /// select_tool(Tool::Signature) remains the inline draw-on-page tool.
    pub fn sign(&mut self) {
        if !self.is_editable() {
            return;
        }
        self.reading = false;
        self.selection = None;
        self.tool = None;
        self.sign.pending = None;
        let start_new = self.sign.kept.is_empty();
        if start_new {
            self.sign.reset_draft();
        } else {
            self.sign.creating = false;
            self.sign.error = None;
        }
        self.show(Some(Sheet::Sign));
        self.request_sign_font();
    }

    pub(super) fn signature_new(&mut self) {
        self.sign.reset_draft();
        self.request_sign_font();
    }

    pub(super) fn signature_mode(&mut self, mode: usize) {
        if self.sign.mode == mode {
            return;
        }
        self.sign.mode = mode;
        self.sign.error = None;
        if mode == 1 {
            self.refresh_type_preview();
            self.request_sign_font();
        }
    }

    pub(super) fn signature_ink(&mut self, ink: usize) {
        if self.sign.ink == ink {
            return;
        }
        self.sign.ink = ink;
        self.sign.error = None;
        if self.sign.mode == 1 {
            self.refresh_type_preview();
        }
    }

    pub(super) fn signature_text_changed(&mut self) {
        self.sign.error = None;
        self.request_sign_font();
        self.refresh_type_preview();
    }

    pub(super) fn signature_touch(&mut self, id: u64, phase: Phase, p: [f32; 2]) {
        match phase {
            Phase::Start => {
                if self.sign.active.is_some() {
                    return;
                }
                self.sign.active = Some(id);
                self.draw_start(p);
            }
            Phase::Move => {
                if self.sign.active == Some(id) {
                    self.draw_move(p);
                }
            }
            Phase::End => {
                if self.sign.active == Some(id) {
                    self.sign.active = None;
                    self.draw_end();
                }
            }
            Phase::Cancel => {
                if self.sign.active == Some(id) {
                    self.sign.active = None;
                    self.sign.strokes.pop();
                    self.sign.error = None;
                }
            }
        }
    }

    pub(super) fn draw_start(&mut self, p: [f32; 2]) {
        self.sign.error = None;
        self.sign.strokes.push(vec![p]);
    }

    pub(super) fn draw_move(&mut self, p: [f32; 2]) {
        if let Some(st) = self.sign.strokes.last_mut()
            && st.last().is_none_or(|q| (q[0] - p[0]).hypot(q[1] - p[1]) > 1.5)
        {
            st.push(p);
        }
    }

    pub(super) fn draw_end(&mut self) {
        self.sign.active = None;
    }

    pub(super) fn signature_clear(&mut self) {
        self.sign.strokes.clear();
        self.sign.active = None;
        self.sign.error = None;
    }

    pub(super) fn signature_choose_image(&mut self) {
        self.request(Request::SignImage);
    }

    pub(super) fn signature_place_kept(&mut self, i: usize) {
        let Some(sig) = self.sign.kept.get(i).map(|k| k.sig.clone()) else { return };
        self.arm_signature(sig);
    }

    fn arm_signature(&mut self, sig: Signature) {
        self.sign.pending = Some(sig);
        self.sign.error = None;
        self.selection = None;
        self.tool = Some(Tool::Signature);
        self.show(None);
    }

    /// Places an armed signature centred on the next tap's page point. Returns whether one was armed.
    pub(super) fn place_pending_signature(&mut self, page: usize, at: Point) -> bool {
        let Some(sig) = self.sign.pending.take() else { return false };
        self.tool = None;
        if let Err(e) = self.place_signature(sig, page, at) {
            self.report(e);
        }
        true
    }

    pub(super) fn signature_forget(&mut self, i: usize) {
        if i >= self.sign.kept.len() {
            return;
        }
        let gone = self.sign.kept.remove(i);
        self.request(Request::SignDelete(gone.id));
    }

    pub(super) fn save_signature(&mut self) {
        let ink = ink_rgb(self.sign.ink);
        let sig = match self.sign.mode {
            0 => {
                if self.sign.strokes.iter().all(Vec::is_empty) {
                    self.sign.error = Some(reader_i18n::t::mobile_sign_need_drawing().to_string());
                    return;
                }
                match engine::drawn(&self.sign.strokes, STROKE, ink) {
                    Ok(sig) => sig,
                    Err(e) => {
                        self.sign.error = Some(e.to_string());
                        return;
                    }
                }
            }
            1 => {
                let text = self.sign.text.text.trim().to_owned();
                if text.is_empty() {
                    self.sign.error = Some(reader_i18n::t::mobile_sign_need_name().to_string());
                    return;
                }
                let Some(font) = font() else {
                    self.request_sign_font();
                    self.sign.error = Some(reader_i18n::t::sign_cant_keep("the font").to_string());
                    return;
                };
                match engine::typed(&text, font, ink) {
                    Ok(sig) => sig,
                    Err(e) => {
                        self.sign.error = Some(e.to_string());
                        return;
                    }
                }
            }
            _ => match self.sign.image.clone() {
                Some(sig) => sig,
                None => {
                    self.sign.error = Some(reader_i18n::t::mobile_sign_need_image().to_string());
                    return;
                }
            },
        };
        let id = annots::stamp().0;
        let preview = preview(&sig, 96.);
        self.sign.kept.insert(0, Kept { id: id.clone(), sig: sig.clone(), preview });
        self.request(Request::SignSave(id, sig.clone()));
        self.arm_signature(sig);
    }

    fn place_signature(&mut self, sig: Signature, page: usize, at: Point) -> Result<(), String> {
        let doc = self.doc.as_ref().ok_or("Open a document")?;
        let sizes = doc.page_sizes();
        let page = page.min(sizes.len().saturating_sub(1));
        let size = sizes.get(page).ok_or("This document has no pages")?;
        let aspect = sig.size[0] as f64 / sig.size[1].max(1e-3) as f64;
        let (mut w, mut h) = (HEIGHT * aspect, HEIGHT);
        if w > MAX_W {
            (w, h) = (MAX_W, MAX_W / aspect.max(1e-6));
        }
        let sw = size.w as f64;
        let sh = size.h as f64;
        let x = (at.x as f64 - w / 2.0).clamp(0.0, (sw - w).max(0.0));
        let y = (at.y as f64 - h / 2.0).clamp(0.0, (sh - h).max(0.0));
        let (id, date) = annots::stamp();
        self.apply(Op::AddSignature { page, rect: [x, y, x + w, y + h], sig, id, date })?;
        self.sign.pending = None;
        self.show(None);
        self.tool = None;
        self.selection = None;
        self.error = None;
        Ok(())
    }

    pub(super) fn refresh_type_preview(&mut self) {
        let text = self.sign.text.text.trim().to_owned();
        let preview = if text.is_empty() || font().is_none() {
            None
        } else {
            font().and_then(|font| engine::typed(&text, font, ink_rgb(self.sign.ink)).ok()).and_then(|sig| preview(&sig, 96.))
        };
        self.sign.type_preview = preview;
    }

    fn request_sign_font(&mut self) {
        #[cfg(target_arch = "wasm32")]
        {
            if FONT.get().is_none() && !self.sign.font_requested {
                self.sign.font_requested = true;
                self.request(Request::SignFont);
            }
        }
    }

    /// The browser host fetched the script face for typed signatures.
    pub fn set_sign_font(&mut self, bytes: Vec<u8>) {
        #[cfg(target_arch = "wasm32")]
        {
            let _ = FONT.set(bytes);
            self.refresh_type_preview();
        }
        #[cfg(not(target_arch = "wasm32"))]
        {
            let _ = bytes;
        }
    }

    /// The browser host returned a picture chosen for an image signature.
    pub fn set_sign_image(&mut self, name: impl Into<String>, bytes: Vec<u8>) {
        let name = name.into();
        match engine::image(&name, &bytes) {
            Ok(sig) => {
                let preview = preview(&sig, 96.);
                self.sign.image = Some(sig);
                self.sign.image_preview = preview;
                self.sign.error = None;
            }
            Err(_) => {
                self.sign.error = Some(reader_i18n::t::mobile_not_a_picture().to_string());
            }
        }
    }

    /// The browser host loaded the signatures kept on this device (newest first).
    pub fn set_signatures(&mut self, list: Vec<(String, Signature)>) {
        self.sign.kept = list.into_iter().rev().map(|(id, sig)| Kept { preview: preview(&sig, 96.), id, sig }).collect();
        if self.sign.kept.is_empty() && self.sheet == Some(Sheet::Sign) {
            self.sign.reset_draft();
        }
    }
}
