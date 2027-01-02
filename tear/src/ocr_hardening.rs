//! Black-box Tear property suite for OCR and core cancellation hardening:
//! - Scoped cancellation (`CancelToken::on_cancel_scoped` + `CancelGuard`): out-of-order guard
//!   drops release closures immediately, concurrent `cancel()` racing with registration never
//!   misses a subscriber, a panicking hook never suppresses sibling subscribers, and pre-cancelled
//!   `Ocr::recognize_cancellable` exits immediately without invoking the engine.
//! - RTL box refinement (`finish_text_layer` + `Document::set_ocr` + `Document::search`): every
//!   Arabic word on an RTL line snaps tightly to its ink while preserving reading order and
//!   searchable text, `refine_boxes = false` leaves boxes untouched, and mismatched or malformed
//!   `GrayImage` buffers are safely ignored.
//! - Bounded orientation strip resize (`ImageRef::resize_rgb_region`): matches `resize_rgb`
//!   bit-for-bit on normal images (shrink and grow) and extracts accurate 224x224 center windows
//!   from extreme narrow strips (`20_000 x 1`, `1 x 20_000`, `65_536 x 1`) without multi-GiB
//!   intermediates or coordinate precision collapse.
//! - On-disk `OcrCache` isolation (`Document::recognize_cached`): adding `+ori` to the engine
//!   cache identity prevents stale unrotated cached OCR from shadowing fresh upright recognition.
//! - Multi-column, RTL and tabular reading order (`finish_text_layer`): spanning headers and
//!   footers, narrow column gutters, right-to-left column order, vertical CJK columns and sparse
//!   receipt rows keep every input line once and in the expected reading order.
//!
//! Planted bugs (all mutate the host's call/engine/request, never the invariant checks):
//! - `ocr-cancel-hook-missed` (default): drops cancellation propagation on a subscriber.
//! - `ocr-rtl-snap-skips-words`: leaves RTL words `1..N` unsnapped while snapping only word `0`.
//! - `ocr-strip-region-corrupt`: shifts the region sample offset by 1 pixel.
//! - `ocr-ori-cache-collision`: omits `+ori` from the orientation-enabled engine's cache key.
//! - `ocr-layout-column-order`: swaps outer column positions (or shifts a price column below
//!   its item column) before layout so reading order is scrambled.

use crate::common;
use reader_core::reader_ocr::{
    CancelToken as OcrCancelToken, Direction, Engine as OcrEngineTrait, GrayImage, ImageRef,
    Ocr, OcrError, OcrOptions, OcrRequest, PixelRect as OcrPixelRect, Quad as OcrQuad, RawLine,
    RawWord, Rect as OcrRect, finish_text_layer,
};
use reader_core::{
    Bitmap, CancelToken, Document, Error, ErrorKind, OcrCache, OcrLine, OcrPage, OcrParams,
    OcrWord, Point, Quad, Recognizer, SearchOptions,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "ocr-hardening";
const BUG_CANCEL: &str = "ocr-cancel-hook-missed";
const BUG_RTL: &str = "ocr-rtl-snap-skips-words";
const BUG_STRIP: &str = "ocr-strip-region-corrupt";
const BUG_ORI_CACHE: &str = "ocr-ori-cache-collision";
const BUG_LAYOUT_COL_ORDER: &str = "ocr-layout-column-order";
const MAX_STEPS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Bug {
    None,
    CancelHookMissed,
    RtlSnapSkipsWords,
    StripRegionCorrupt,
    OriCacheCollision,
    LayoutColumnOrder,
}

impl Bug {
    fn from_ctx(ctx: &HostCtx) -> Self {
        match ctx.bug.as_deref() {
            Some(BUG_CANCEL) => Self::CancelHookMissed,
            Some(BUG_RTL) => Self::RtlSnapSkipsWords,
            Some(BUG_STRIP) => Self::StripRegionCorrupt,
            Some(BUG_ORI_CACHE) => Self::OriCacheCollision,
            Some(BUG_LAYOUT_COL_ORDER) => Self::LayoutColumnOrder,
            _ => Self::None,
        }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum GrayMode {
    Valid,
    MismatchedRegion,
    TruncatedBuffer,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Action {
    CancelScoped {
        live_count: usize,
        drop_mask: u8,
        panic_first: bool,
        race: bool,
    },
    RtlRefine {
        shift_px: u32,
        refine_boxes: bool,
        gray_mode: GrayMode,
    },
    StripResize {
        variant: u8,
    },
    OriCacheIsolation {
        with_ori: bool,
        doc_idx: usize,
    },
    LayoutReadingOrder {
        variant: u8,
    },
}

struct Trial {
    dir: PathBuf,
    cache: OcrCache,
    docs: Vec<PathBuf>,
    no_ori_calls: Arc<AtomicUsize>,
    with_ori_calls: Arc<AtomicUsize>,
    seen_no_ori: [bool; 2],
    seen_with_ori: [bool; 2],
}

fn scan_pdf(tag: u8) -> Vec<u8> {
    let pixel_byte = (b'A' + (tag % 20)) as char;
    let img_data = pixel_byte.to_string().repeat(64);
    let stream = "q 300 0 0 400 0 0 cm /Im1 Do Q";
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Resources << /XObject << /Im1 5 0 R >> >> /Contents 4 0 R >>".into(),
        format!("<< /Length {} >>\nstream\n{stream}\nendstream", stream.len()),
        format!(
            "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 64 >>\nstream\n{img_data}\nendstream"
        ),
    ])
}

fn fill_black(rgba: &mut [u8], width: u32, x0: u32, y0: u32, x1: u32, y1: u32) {
    for y in y0..y1 {
        for x in x0..x1 {
            let o = (y as usize * width as usize + x as usize) * 4;
            rgba[o..o + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
}

struct CountingOcrEngine {
    id: &'static str,
    name: String,
    calls: Arc<AtomicUsize>,
}

impl OcrEngineTrait for CountingOcrEngine {
    fn id(&self) -> &str {
        self.id
    }
    fn name(&self) -> String {
        self.name.clone()
    }
    fn recognize(&self, _image: ImageRef<'_>, _options: &OcrOptions, _cancel: &OcrCancelToken) -> Result<Vec<RawLine>, OcrError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

struct OriSimRecognizer {
    with_ori: bool,
    collide_cache_id: bool,
    calls: Arc<AtomicUsize>,
}

impl Recognizer for OriSimRecognizer {
    fn recognize(&self, _image: &Bitmap, cancel: &CancelToken) -> reader_core::Result<OcrPage> {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        let (engine, word) = if self.with_ori {
            ("paddle:det+rec+ori", "UPRIGHT_ORIENTED_TOKEN")
        } else {
            ("paddle:det+rec", "SIDEWAYS_GARBLED_TOKEN")
        };
        Ok(OcrPage {
            engine: engine.into(),
            ms: 1.0,
            regions: Vec::new(),
            lines: vec![OcrLine {
                words: vec![OcrWord {
                    text: word.into(),
                    quad: Quad {
                        points: [
                            Point::new(24.0, 40.0),
                            Point::new(220.0, 40.0),
                            Point::new(220.0, 64.0),
                            Point::new(24.0, 64.0),
                        ],
                    },
                    confidence: 0.98,
                }],
                rtl: false,
                hyphenated: false,
                block: 0,
            }],
        })
    }

    fn cache_id(&self) -> Option<String> {
        if self.with_ori && !self.collide_cache_id {
            Some("paddle:PP-OCRv6_small_det+PP-OCRv6_small_rec+ori".into())
        } else {
            Some("paddle:PP-OCRv6_small_det+PP-OCRv6_small_rec".into())
        }
    }
}

fn check_cancel_scoped(live_count: usize, drop_mask: u8, panic_first: bool, race: bool, bug: Bug) -> Result<(), Failure> {
    let n = live_count.clamp(2, 6);
    let token = CancelToken::new();
    let fired: Vec<Arc<AtomicUsize>> = (0..n).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    let retained: Vec<Arc<()>> = (0..n).map(|_| Arc::new(())).collect();
    let mut guards = Vec::with_capacity(n);

    for i in 0..n {
        let hit = Arc::clone(&fired[i]);
        let hold = Arc::clone(&retained[i]);
        let do_panic = panic_first && i == 0 && (drop_mask & 1) == 0;
        let skip_hook = bug == Bug::CancelHookMissed && i == n - 1;
        let guard = if skip_hook {
            // Planted fault: subscriber drops its guard immediately instead of keeping it scoped.
            let g = token.on_cancel_scoped(move || {
                let _keep = hold;
                hit.fetch_add(1, Ordering::SeqCst);
            });
            drop(g);
            None
        } else {
            Some(token.on_cancel_scoped(move || {
                let _keep = hold;
                hit.fetch_add(1, Ordering::SeqCst);
                if do_panic {
                    panic!("simulated subscriber panic");
                }
            }))
        };
        guards.push(guard);
    }

    // Drop a seeded subset of guards out of order before cancel(): they must release captures
    // immediately and must never fire when cancel() runs.
    let mut dropped = vec![false; n];
    for (i, g) in guards.iter_mut().enumerate() {
        // Keep the last subscriber live so the planted bug and sibling assertions always observe it.
        if i + 1 < n && ((drop_mask >> i) & 1) != 0 {
            dropped[i] = true;
            *g = None;
            if Arc::strong_count(&retained[i]) != 1 {
                return Err(Failure::assert(
                    "cancel-guard-retained",
                    format!("dropped CancelGuard {i} retained closure capture"),
                ));
            }
        }
    }

    let cancel_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        token.cancel();
    }));
    let expect_panic = panic_first && !dropped[0];
    if expect_panic != cancel_result.is_err() {
        return Err(Failure::assert(
            "cancel-panic-propagation",
            format!("expected panic={expect_panic}, got is_err={}", cancel_result.is_err()),
        ));
    }

    // Every live subscriber must have fired exactly once (even after an earlier subscriber
    // panicked), and every dropped subscriber must have fired zero times.
    for i in 0..n {
        let want = usize::from(!dropped[i]);
        let got = fired[i].load(Ordering::SeqCst);
        if got != want {
            return Err(Failure::assert(
                "cancel-subscriber-count",
                format!("subscriber {i} (dropped={}) fired {got} times, expected {want}", dropped[i]),
            ));
        }
    }

    // Repeat cancel() must be a no-op.
    token.cancel();
    for i in 0..n {
        let want = usize::from(!dropped[i]);
        let got = fired[i].load(Ordering::SeqCst);
        if got != want {
            return Err(Failure::assert(
                "cancel-repeat-fired",
                format!("subscriber {i} fired again on repeat cancel(): {got} != {want}"),
            ));
        }
    }

    // Concurrent race between cancel() and on_cancel_scoped() must never miss firing the hook.
    if race {
        for _ in 0..16 {
            let raced = CancelToken::new();
            let barrier = Arc::new(Barrier::new(2));
            let hit = Arc::new(AtomicBool::new(false));
            let t_cancel = raced.clone();
            let b_cancel = Arc::clone(&barrier);
            let jh = std::thread::spawn(move || {
                b_cancel.wait();
                t_cancel.cancel();
            });
            barrier.wait();
            let h = Arc::clone(&hit);
            let _g = raced.on_cancel_scoped(move || {
                h.store(true, Ordering::SeqCst);
            });
            let _ = jh.join();
            if !hit.load(Ordering::SeqCst) {
                return Err(Failure::assert(
                    "cancel-race-missed",
                    "concurrent cancel() vs on_cancel_scoped() missed firing hook",
                ));
            }
        }
    }

    // Pre-cancelled Ocr::recognize_cancellable must return Cancelled immediately without calling
    // the underlying engine.
    let engine_calls = Arc::new(AtomicUsize::new(0));
    let ocr = Ocr::new().with_engine(CountingOcrEngine {
        id: "counting",
        name: "counting:v1".into(),
        calls: Arc::clone(&engine_calls),
    });
    let pixels = vec![255u8; 4 * 64 * 64];
    let img = ImageRef::new(&pixels, 64, 64, 64 * 4).map_err(|e| Failure::assert("img", e.to_string()))?;
    let ocr_cancel = OcrCancelToken::new();
    ocr_cancel.cancel();
    let res = ocr.recognize_cancellable(&OcrRequest::new(img), &ocr_cancel);
    if !matches!(res, Err(OcrError::Cancelled)) {
        return Err(Failure::assert("ocr-pre-cancelled", format!("expected Cancelled, got {res:?}")));
    }
    if engine_calls.load(Ordering::SeqCst) != 0 {
        return Err(Failure::assert(
            "ocr-pre-cancelled-ran-engine",
            format!("engine invoked {} times on pre-cancelled token", engine_calls.load(Ordering::SeqCst)),
        ));
    }

    Ok(())
}

fn check_rtl_refine(trial: &Trial, shift_px: u32, refine_boxes: bool, gray_mode: GrayMode, bug: Bug) -> Result<(), Failure> {
    let shift = shift_px.min(20);
    let (w, h) = (440u32, 80u32);
    let mut rgba = vec![255u8; 4 * w as usize * h as usize];
    let ink_blocks = [
        (280 + shift, 340 + shift),
        (160 + shift, 220 + shift),
        (40 + shift, 100 + shift),
    ];
    for &(x0, x1) in &ink_blocks {
        fill_black(&mut rgba, w, x0, 26, x1, 50);
    }
    let image = ImageRef::new(&rgba, w, h, w as usize * 4).map_err(|e| Failure::assert("rtl-img", e.to_string()))?;
    let full_gray = image.to_gray();
    let broken_gray = GrayImage { width: w, height: h, data: Vec::new() };

    let raw_words: Vec<RawWord> = [
        ("مرحبا", ink_blocks[0]),
        ("بالعالم", ink_blocks[1]),
        ("العربي", ink_blocks[2]),
    ]
    .into_iter()
    .map(|(text, (x0, x1))| RawWord {
        text: text.into(),
        quad: OcrQuad::from_rect(OcrRect::new((x0 - 12) as f32, 20.0, (x1 - x0 + 24) as f32, 36.0)),
        confidence: 0.96,
    })
    .collect();

    let raw_line = || {
        vec![RawLine {
            quad: OcrQuad::from_rect(OcrRect::new((ink_blocks[2].0 - 16) as f32, 20.0, 340.0, 36.0)),
            confidence: 0.96,
            words: raw_words.clone(),
        }]
    };

    let (region, gray_arg): (OcrPixelRect, Option<&GrayImage>) = match gray_mode {
        GrayMode::Valid => (OcrPixelRect { x: 0, y: 0, width: w, height: h }, Some(&full_gray)),
        GrayMode::MismatchedRegion => (OcrPixelRect { x: 16, y: 8, width: w - 32, height: h - 16 }, Some(&full_gray)),
        GrayMode::TruncatedBuffer => (OcrPixelRect { x: 0, y: 0, width: w, height: h }, Some(&broken_gray)),
    };
    let opts = OcrOptions { refine_boxes, ..Default::default() };

    let mut layer = finish_text_layer(image, gray_arg, region, raw_line(), &opts, None, "tear".into());
    if bug == Bug::RtlSnapSkipsWords && refine_boxes && matches!(gray_mode, GrayMode::Valid) {
        // Planted fault: reproduce the pre-fix RTL prev_end bug where word 0 snaps but words 1..N
        // keep their loose unrefined boxes.
        let unrefined = finish_text_layer(
            image,
            None,
            region,
            raw_line(),
            &OcrOptions { refine_boxes: false, ..Default::default() },
            None,
            "tear".into(),
        );
        let words = &mut layer.blocks[0].lines[0].words;
        for (dst, src) in words.iter_mut().zip(&unrefined.blocks[0].lines[0].words).skip(1) {
            dst.quad = src.quad;
        }
    }

    if layer.blocks.len() != 1 || layer.blocks[0].lines.len() != 1 {
        return Err(Failure::assert("rtl-line-count", format!("unexpected layout: {:?}", layer.blocks.len())));
    }
    let line = &layer.blocks[0].lines[0];
    if line.direction != Direction::Rtl {
        return Err(Failure::assert("rtl-direction", format!("expected Direction::Rtl, got {:?}", line.direction)));
    }
    let got_texts: Vec<&str> = line.words.iter().map(|wd| wd.text.as_str()).collect();
    if got_texts != ["مرحبا", "بالعالم", "العربي"] {
        return Err(Failure::assert("rtl-order", format!("reading order corrupted: {got_texts:?}")));
    }

    let should_snap = refine_boxes && matches!(gray_mode, GrayMode::Valid);
    for (idx, (wd, &(ix0, ix1))) in line.words.iter().zip(&ink_blocks).enumerate() {
        let b = wd.quad.bounds();
        if should_snap {
            let ex0 = ix0 as f32;
            let ex1 = ix1 as f32;
            if (b.x - ex0).abs() > 2.0 || (b.right() - ex1).abs() > 2.0 || (b.y - 26.0).abs() > 2.0 || (b.bottom() - 50.0).abs() > 2.0 {
                return Err(Failure::assert(
                    "rtl-word-unsnapped",
                    format!("RTL word {idx} ({}) snapped to {b:?}, expected x={ex0}..{ex1} y=26..50", wd.text),
                ));
            }
        } else {
            let ex0 = (ix0 - 12 + region.x) as f32;
            let ex1 = (ix1 + 12 + region.x) as f32;
            if (b.x - ex0).abs() > 0.01 || (b.right() - ex1).abs() > 0.01 {
                return Err(Failure::assert(
                    "rtl-unexpected-refine",
                    format!("word {idx} mutated when refine should be skipped ({gray_mode:?}, refine_boxes={refine_boxes}): {b:?} vs x={ex0}..{ex1}"),
                ));
            }
        }
    }

    // Feed the refined RTL layer through a real Document so text extraction and search agree.
    if should_snap {
        let doc = common::ok("rtl-open", Document::open(&trial.docs[0]))?;
        let page = OcrPage {
            engine: "tear".into(),
            ms: 1.0,
            regions: Vec::new(),
            lines: vec![OcrLine {
                words: line
                    .words
                    .iter()
                    .map(|wd| OcrWord {
                        text: wd.text.clone(),
                        quad: Quad { points: wd.quad.0.map(|p| Point::new(p.x, p.y)) },
                        confidence: wd.confidence,
                    })
                    .collect(),
                rtl: true,
                hyphenated: false,
                block: 0,
            }],
        };
        common::ok("rtl-set-ocr", doc.set_ocr(0, page))?;
        let mut hits = Vec::new();
        common::ok(
            "rtl-search",
            doc.search("بالعالم", SearchOptions::default(), [0], &CancelToken::new(), |_, m| {
                hits.extend(m);
                true
            }),
        )?;
        if hits.is_empty() {
            return Err(Failure::assert("rtl-doc-search", "Document::search missed RTL OCR word"));
        }
    }

    Ok(())
}

struct LayoutSpec {
    text: &'static str,
    x: f32,
    y: f32,
    w: f32,
    col: u8,
}

fn push_layout_line(
    specs: &mut Vec<LayoutSpec>,
    expected: &mut Vec<&'static str>,
    text: &'static str,
    x: f32,
    y: f32,
    w: f32,
    col: u8,
    marker: &'static str,
) {
    specs.push(LayoutSpec { text, x, y, w, col });
    expected.push(marker);
}

fn layout_raw_line(spec: &LayoutSpec) -> RawLine {
    let quad = OcrQuad::from_rect(OcrRect::new(spec.x, spec.y, spec.w, 20.0));
    RawLine {
        quad,
        confidence: 0.96,
        words: vec![RawWord { text: spec.text.into(), quad, confidence: 0.96 }],
    }
}

fn shift_raw_line(line: &mut RawLine, dx: f32, dy: f32) {
    for p in &mut line.quad.0 {
        p.x += dx;
        p.y += dy;
    }
    for wd in &mut line.words {
        for p in &mut wd.quad.0 {
            p.x += dx;
            p.y += dy;
        }
    }
}

fn check_layout_reading_order(variant: u8, bug: Bug) -> Result<(), Failure> {
    let v = variant % 4;
    let mut specs: Vec<LayoutSpec> = Vec::new();
    let mut expected: Vec<&'static str> = Vec::new();
    match v {
        0 => {
            push_layout_line(
                &mut specs,
                &mut expected,
                "Header spanning across all three columns of the page MKH0",
                60.0,
                40.0,
                760.0,
                0,
                "MKH0",
            );
            let left = [
                ("Left column first line of prose MKA1", "MKA1"),
                ("and the second line continues the same column MKA2", "MKA2"),
                ("while the third line keeps the story going MKA3", "MKA3"),
                ("until the fourth line closes it. MKA4", "MKA4"),
            ];
            let middle = [
                ("Middle column begins with its own text MKB1", "MKB1"),
                ("and carries the discussion forward clearly MKB2", "MKB2"),
                ("with another sentence that flows smoothly MKB3", "MKB3"),
                ("before it finishes in this middle column. MKB4", "MKB4"),
            ];
            let right = [
                ("Right column starts a little higher MKC1", "MKC1"),
                ("and keeps its own paragraph intact here MKC2", "MKC2"),
                ("running down to the bottom of the page MKC3", "MKC3"),
                ("with a final line that ends the column. MKC4", "MKC4"),
            ];
            for (r, (text, marker)) in left.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 60.0, 90.0 + r as f32 * 25.0, 220.0, 1, marker);
            }
            for (r, (text, marker)) in middle.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 330.0, 90.0 + r as f32 * 25.0, 220.0, 2, marker);
            }
            for (r, (text, marker)) in right.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 600.0, 70.0 + r as f32 * 25.0, 220.0, 3, marker);
            }
            push_layout_line(
                &mut specs,
                &mut expected,
                "Footer note at the bottom of the page MKF0",
                60.0,
                230.0,
                760.0,
                0,
                "MKF0",
            );
        }
        1 => {
            push_layout_line(
                &mut specs,
                &mut expected,
                "Header spanning across narrow columns MKH1",
                60.0,
                40.0,
                676.0,
                0,
                "MKH1",
            );
            let left = [
                ("First narrow column starts the text MKA1", "MKA1"),
                ("and continues along its own narrow line MKA2", "MKA2"),
                ("while staying inside this first column MKA3", "MKA3"),
                ("until the first column finishes cleanly. MKA4", "MKA4"),
            ];
            let middle = [
                ("Second narrow column opens its text MKB1", "MKB1"),
                ("and moves down through separate prose MKB2", "MKB2"),
                ("with enough words to remain a column MKB3", "MKB3"),
                ("until the second column reaches its end. MKB4", "MKB4"),
            ];
            let right = [
                ("Third narrow column starts above them MKC1", "MKC1"),
                ("and keeps its own lines within the gutter MKC2", "MKC2"),
                ("with each sentence staying on its side MKC3", "MKC3"),
                ("until the third column closes every thought. MKC4", "MKC4"),
            ];
            let xs = [60.0f32, 288.0, 516.0];
            for (r, (text, marker)) in left.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, xs[0], 90.0 + r as f32 * 25.0, 220.0, 1, marker);
            }
            for (r, (text, marker)) in middle.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, xs[1], 90.0 + r as f32 * 25.0, 220.0, 2, marker);
            }
            for (r, (text, marker)) in right.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, xs[2], 58.0 + r as f32 * 25.0, 220.0, 3, marker);
            }
            push_layout_line(
                &mut specs,
                &mut expected,
                "Footer note at the bottom of the narrow page MKF1",
                60.0,
                151.0,
                676.0,
                0,
                "MKF1",
            );
        }
        2 => {
            push_layout_line(
                &mut specs,
                &mut expected,
                "عنوان الصفحة يمتد عبر الأعمدة الثلاثة MKHR",
                80.0,
                40.0,
                720.0,
                0,
                "MKHR",
            );
            let right = [
                ("العمود الأيمن يبدأ النص بوضوح هنا MKRA1", "MKRA1"),
                ("ويستمر في السطر الثاني من هذه الفقرة MKRA2", "MKRA2"),
                ("حتى ينتهي العمود الأيمن عند نهايته MKRA3", "MKRA3"),
            ];
            let middle = [
                ("العمود الأوسط يقع في قلب الصفحة MKRB1", "MKRB1"),
                ("ويحمل فقرة مستقلة واضحة المعاني MKRB2", "MKRB2"),
                ("حتى ينتهي العمود الأوسط بسلام MKRB3", "MKRB3"),
            ];
            let left = [
                ("العمود الأيسر يأتي في النهاية MKRC1", "MKRC1"),
                ("ويقدم نصا مختصرا ومفيدا للقارئ MKRC2", "MKRC2"),
                ("حتى ينتهي العمود الأيسر أخيرا MKRC3", "MKRC3"),
            ];
            for (r, (text, marker)) in right.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 600.0, 90.0 + r as f32 * 25.0, 200.0, 3, marker);
            }
            for (r, (text, marker)) in middle.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 340.0, 90.0 + r as f32 * 25.0, 200.0, 2, marker);
            }
            for (r, (text, marker)) in left.iter().enumerate() {
                push_layout_line(&mut specs, &mut expected, text, 80.0, 90.0 + r as f32 * 25.0, 200.0, 1, marker);
            }
        }
        _ => {
            push_layout_line(&mut specs, &mut expected, "Stapler MKT1", 60.0, 100.0, 300.0, 1, "MKT1");
            push_layout_line(&mut specs, &mut expected, "102", 400.0, 101.0, 80.0, 2, "102");
            push_layout_line(&mut specs, &mut expected, "USD 12.51", 528.0, 99.0, 152.0, 3, "12.51");
            push_layout_line(&mut specs, &mut expected, "Notebook MKT2", 60.0, 125.0, 300.0, 1, "MKT2");
            push_layout_line(&mut specs, &mut expected, "101", 401.0, 124.0, 80.0, 2, "101");
            push_layout_line(&mut specs, &mut expected, "6.02 SR", 532.0, 126.0, 148.0, 3, "6.02");
            push_layout_line(&mut specs, &mut expected, "Blue pens MKT3", 60.0, 150.0, 300.0, 1, "MKT3");
            push_layout_line(&mut specs, &mut expected, "103", 400.0, 149.0, 80.0, 2, "103");
            push_layout_line(&mut specs, &mut expected, "15.73 USD", 529.0, 151.0, 151.0, 3, "15.73");
            push_layout_line(&mut specs, &mut expected, "with refill MKT4", 78.0, 175.0, 282.0, 1, "MKT4");
            push_layout_line(&mut specs, &mut expected, "Shipping MKT5", 60.0, 200.0, 300.0, 1, "MKT5");
            push_layout_line(&mut specs, &mut expected, "104", 402.0, 200.0, 80.0, 2, "104");
            push_layout_line(&mut specs, &mut expected, "8.04 SR", 531.0, 199.0, 147.0, 3, "8.04");
        }
    }
    let mut raw: Vec<RawLine> = specs.iter().map(layout_raw_line).collect();
    if bug == Bug::LayoutColumnOrder {
        if v == 3 {
            for (spec, line) in specs.iter().zip(raw.iter_mut()) {
                if spec.col == 3 {
                    shift_raw_line(line, 0.0, 300.0);
                }
            }
        } else {
            let mut x1 = None;
            let mut x3 = None;
            for s in &specs {
                if s.col == 1 && x1.is_none() {
                    x1 = Some(s.x);
                }
                if s.col == 3 && x3.is_none() {
                    x3 = Some(s.x);
                }
            }
            if let (Some(x1), Some(x3)) = (x1, x3) {
                for (spec, line) in specs.iter().zip(raw.iter_mut()) {
                    if spec.col == 1 {
                        shift_raw_line(line, x3 - x1, 0.0);
                    } else if spec.col == 3 {
                        shift_raw_line(line, x1 - x3, 0.0);
                    }
                }
            }
        }
    }
    let (w, h) = (1100u32, 900u32);
    let pixels = vec![255u8; 4 * w as usize * h as usize];
    let image = ImageRef::new(&pixels, w, h, w as usize * 4).map_err(|e| Failure::assert("layout-img", e.to_string()))?;
    let layer = finish_text_layer(
        image,
        None,
        OcrPixelRect { x: 0, y: 0, width: w, height: h },
        raw,
        &OcrOptions::default(),
        None,
        "tear".into(),
    );
    let text = layer.text();
    for marker in &expected {
        let count = text.matches(marker).count();
        if count != 1 {
            return Err(Failure::assert(
                "layout-marker-count",
                format!("variant {v}: marker {marker} appeared {count} times, expected once; text={text:?}"),
            ));
        }
    }
    for pair in expected.windows(2) {
        let a = text.find(pair[0]).unwrap_or(usize::MAX);
        let b = text.find(pair[1]).unwrap_or(usize::MAX);
        if a >= b {
            return Err(Failure::assert(
                "layout-reading-order",
                format!("variant {v}: expected {pair:?} in order, got text={text:?}"),
            ));
        }
    }
    Ok(())
}
fn check_strip_resize(variant: u8, bug: Bug) -> Result<(), Failure> {
    let offset_shift = u32::from(bug == Bug::StripRegionCorrupt);
    match variant % 4 {
        0 => {
            // Normal image shrink + grow parity against resize_rgb.
            let (w, h) = (53u32, 37u32);
            let mut rgba = vec![0u8; 4 * w as usize * h as usize];
            for y in 0..h {
                for x in 0..w {
                    let o = (y as usize * w as usize + x as usize) * 4;
                    rgba[o] = ((x * 9 + y * 5) % 256) as u8;
                    rgba[o + 1] = ((x * 3 + y * 11) % 256) as u8;
                    rgba[o + 2] = ((x * 13 + y * 7) % 256) as u8;
                    rgba[o + 3] = if (x + y) % 4 == 0 { 160 } else { 255 };
                }
            }
            let img = ImageRef::new(&rgba, w, h, w as usize * 4).map_err(|e| Failure::assert("img", e.to_string()))?;
            for (rw, rh, ox, oy, cw, ch) in [(25u32, 19u32, 4u32, 3u32, 13u32, 11u32), (104, 74, 17, 11, 40, 32)] {
                let full = img.resize_rgb(rw, rh);
                let crop = img.resize_rgb_region(rw, rh, ox + offset_shift, oy, cw, ch);
                if crop.len() != cw as usize * ch as usize {
                    return Err(Failure::assert("strip-len", "unexpected crop len"));
                }
                for dy in 0..ch as usize {
                    for dx in 0..cw as usize {
                        let got = crop[dy * cw as usize + dx];
                        let want = full[(oy as usize + dy) * rw as usize + (ox as usize + dx)];
                        if got != want {
                            return Err(Failure::assert(
                                "strip-parity",
                                format!("resize_rgb_region mismatch at ({dx},{dy}): {got:?} != {want:?}"),
                            ));
                        }
                    }
                }
            }
        }
        1 => {
            // Horizontal 20_000 x 1 strip: virtual grid is 5_120_000 x 256 (3.66 GiB if full).
            let (sw, sh) = (20_000u32, 1u32);
            let mut rgba = vec![0u8; 4 * sw as usize * sh as usize];
            for x in 0..sw as usize {
                let o = x * 4;
                rgba[o..o + 4].copy_from_slice(&[(x % 251) as u8, 120, 200, 255]);
            }
            let img = ImageRef::new(&rgba, sw, sh, sw as usize * 4).map_err(|e| Failure::assert("strip-h", e.to_string()))?;
            let (rw, rh) = (sw * 256, 256u32);
            let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
            let crop = img.resize_rgb_region(rw, rh, ox + offset_shift * 256, oy, 224, 224);
            if crop.len() != 224 * 224 {
                return Err(Failure::assert("strip-h-len", "unexpected crop len"));
            }
            // Center of 20_000 pixels is around x=9999..10000: verify expected red channel at center.
            let center = crop[112 * 224 + 112];
            let expected_r = (10_000usize % 251) as i16;
            if (center[0] as i16 - expected_r).abs() > 2 || center[1] != 120 || center[2] != 200 {
                return Err(Failure::assert(
                    "strip-h-color",
                    format!("20000x1 center pixel {center:?}, expected r~{expected_r} g=120 b=200"),
                ));
            }
        }
        2 => {
            // Vertical 1 x 20_000 strip.
            let (sw, sh) = (1u32, 20_000u32);
            let mut rgba = vec![0u8; 4 * sw as usize * sh as usize];
            for y in 0..sh as usize {
                let o = y * 4;
                rgba[o..o + 4].copy_from_slice(&[60, (y % 251) as u8, 180, 255]);
            }
            let img = ImageRef::new(&rgba, sw, sh, sw as usize * 4).map_err(|e| Failure::assert("strip-v", e.to_string()))?;
            let (rw, rh) = (256u32, sh * 256);
            let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
            let crop = img.resize_rgb_region(rw, rh, ox, oy + offset_shift * 256, 224, 224);
            let center = crop[112 * 224 + 112];
            let expected_g = (10_000usize % 251) as i16;
            if center[0] != 60 || (center[1] as i16 - expected_g).abs() > 2 || center[2] != 180 {
                return Err(Failure::assert(
                    "strip-v-color",
                    format!("1x20000 center pixel {center:?}, expected r=60 g~{expected_g} b=180"),
                ));
            }
        }
        _ => {
            // 65_536 x 1 strip: virtual width 16_777_216 (2^24) tests f64 precision so adjacent
            // columns across the 224-wide center crop do not collapse into identical samples.
            let (sw, sh) = (65_536u32, 1u32);
            let mut rgba = vec![0u8; 4 * sw as usize * sh as usize];
            // Put a clean 0 -> 255 ramp right across the center pixels 32_767 and 32_768.
            for x in 0..sw as usize {
                let v = if x < 32_768 { 0u8 } else { 255u8 };
                let o = x * 4;
                rgba[o..o + 4].copy_from_slice(&[v, v, v, 255]);
            }
            let img = ImageRef::new(&rgba, sw, sh, sw as usize * 4).map_err(|e| Failure::assert("strip-65k", e.to_string()))?;
            let (rw, rh) = (sw * 256, 256u32);
            let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
            let crop = img.resize_rgb_region(rw, rh, ox + offset_shift * 64, oy, 224, 224);
            let distinct: std::collections::BTreeSet<u8> = crop.iter().take(224).map(|px| px[0]).collect();
            // Across the 224-px bilinear transition over 256 sub-pixels from 0 to 255, f64 yields
            // ~223 distinct luminance values; f32 precision collapse dropped this to <= 170.
            if distinct.len() < 200 || crop[0][0] > 30 || crop[223][0] < 225 {
                return Err(Failure::assert(
                    "strip-65k-precision",
                    format!(
                        "65536x1 center ramp degraded: distinct={} left={} right={}",
                        distinct.len(),
                        crop[0][0],
                        crop[223][0]
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn check_ori_cache(trial: &mut Trial, with_ori: bool, doc_idx: usize, bug: Bug) -> Result<(), Failure> {
    let idx = doc_idx % trial.docs.len();
    let doc = common::ok("cache-open", Document::open(&trial.docs[idx]))?;
    let calls = if with_ori { &trial.with_ori_calls } else { &trial.no_ori_calls };
    let before_calls = calls.load(Ordering::SeqCst);
    let rec = OriSimRecognizer {
        with_ori,
        collide_cache_id: bug == Bug::OriCacheCollision,
        calls: Arc::clone(calls),
    };
    let params = OcrParams { force: true, dpi: 150.0 };
    let cancel = CancelToken::new();
    let page = common::ok("cache-rec", doc.recognize_cached(0, &rec, params, Some(&trial.cache), &cancel))?;

    let want_token = if with_ori { "UPRIGHT_ORIENTED_TOKEN" } else { "SIDEWAYS_GARBLED_TOKEN" };
    let text = common::ok("cache-text", doc.text_page(0))?.text();
    if !text.contains(want_token) {
        return Err(Failure::assert(
            "ori-cache-poisoned",
            format!("with_ori={with_ori} doc={idx}: expected {want_token:?}, got text={text:?} engine={:?}", page.engine),
        ));
    }
    let mut hits = Vec::new();
    common::ok(
        "cache-search",
        doc.search(want_token, SearchOptions::default(), [0], &CancelToken::new(), |_, m| {
            hits.extend(m);
            true
        }),
    )?;
    if hits.is_empty() {
        return Err(Failure::assert("ori-cache-search", format!("search missed {want_token:?}")));
    }

    let seen = if with_ori { &mut trial.seen_with_ori[idx] } else { &mut trial.seen_no_ori[idx] };
    let after_calls = calls.load(Ordering::SeqCst);
    if *seen {
        if after_calls != before_calls {
            return Err(Failure::assert(
                "ori-cache-miss-on-repeat",
                format!("expected cache hit on repeat with_ori={with_ori} doc={idx}"),
            ));
        }
    } else {
        if after_calls != before_calls + 1 {
            return Err(Failure::assert(
                "ori-cache-unexpected-hit",
                format!("first run for with_ori={with_ori} doc={idx} did not invoke recognizer (cache collision)"),
            ));
        }
        *seen = true;
    }

    // Also verify Ocr::fingerprint differentiates engines with vs without "+ori".
    let o_plain = Ocr::new().with_engine(CountingOcrEngine {
        id: "paddle",
        name: "paddle:det+rec".into(),
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let o_ori = Ocr::new().with_engine(CountingOcrEngine {
        id: "paddle",
        name: if bug == Bug::OriCacheCollision { "paddle:det+rec".into() } else { "paddle:det+rec+ori".into() },
        calls: Arc::new(AtomicUsize::new(0)),
    });
    let fp_plain = common::ok("fp-plain", o_plain.fingerprint(&OcrOptions::default()))?;
    let fp_ori = common::ok("fp-ori", o_ori.fingerprint(&OcrOptions::default()))?;
    if fp_plain == fp_ori {
        return Err(Failure::assert(
            "ori-fingerprint-collision",
            format!("Ocr::fingerprint collided with vs without +ori: {fp_plain}"),
        ));
    }

    // Confirm cancelled Document::recognize_cached returns Cancelled immediately.
    let pre_cancel = CancelToken::new();
    pre_cancel.cancel();
    let fresh = common::ok("cancel-open", Document::open(&trial.docs[idx]))?;
    let err = fresh.recognize(0, &rec, params, &pre_cancel);
    if !matches!(err, Err(ref e) if e.kind == ErrorKind::Cancelled) {
        return Err(Failure::assert("doc-pre-cancel", format!("expected Cancelled, got {err:?}")));
    }

    Ok(())
}

struct Suite;

impl Host for Suite {
    type App = Trial;
    type Action = Action;
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Trial, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let cache = OcrCache::new(dir.join("ocr-cache"), OcrCache::DEFAULT_MAX_BYTES);
        let mut docs = Vec::with_capacity(2);
        for i in 0..2u8 {
            let p = dir.join(format!("scan-{i}.pdf"));
            std::fs::write(&p, scan_pdf(i)).map_err(|e| Failure::assert("write-pdf", e.to_string()))?;
            docs.push(p);
        }
        Ok(Trial {
            dir,
            cache,
            docs,
            no_ori_calls: Arc::new(AtomicUsize::new(0)),
            with_ori_calls: Arc::new(AtomicUsize::new(0)),
            seen_no_ori: [false; 2],
            seen_with_ori: [false; 2],
        })
    }

    fn act(&self, trial: &mut Trial, action: Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = Bug::from_ctx(ctx);
        match action {
            Action::CancelScoped { live_count, drop_mask, panic_first, race } => {
                check_cancel_scoped(live_count, drop_mask, panic_first, race, bug)
            }
            Action::RtlRefine { shift_px, refine_boxes, gray_mode } => {
                check_rtl_refine(trial, shift_px, refine_boxes, gray_mode, bug)
            }
            Action::StripResize { variant } => check_strip_resize(variant, bug),
            Action::OriCacheIsolation { with_ori, doc_idx } => check_ori_cache(trial, with_ori, doc_idx, bug),
            Action::LayoutReadingOrder { variant } => check_layout_reading_order(variant, bug),
        }
    }

    fn close(&self, trial: Trial, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&trial.dir);
    }
}

impl Test for Suite {
    type State = usize;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "OCR and core cancellation hardening: scoped CancelToken races/panics/drops, RTL ink snapping and finish_text_layer guards, multi-column/RTL/tabular reading order, bounded strip resize_rgb_region, and +ori OcrCache isolation".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG_CANCEL.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, Suite)
    }

    fn state(&self) -> usize {
        0
    }

    fn choices(&self, w: &World<'_, usize>) -> Vec<Choice<Action>> {
        if *w.state >= MAX_STEPS {
            return Vec::new();
        }
        vec![
            Choice::exact(Action::CancelScoped { live_count: 4, drop_mask: 0b0010, panic_first: false, race: true }).weight(3),
            Choice::exact(Action::CancelScoped { live_count: 5, drop_mask: 0b0100, panic_first: true, race: false }).weight(3),
            Choice::exact(Action::RtlRefine { shift_px: 0, refine_boxes: true, gray_mode: GrayMode::Valid }).weight(3),
            Choice::exact(Action::RtlRefine { shift_px: 12, refine_boxes: true, gray_mode: GrayMode::Valid }).weight(2),
            Choice::exact(Action::RtlRefine { shift_px: 4, refine_boxes: false, gray_mode: GrayMode::Valid }).weight(2),
            Choice::exact(Action::RtlRefine { shift_px: 0, refine_boxes: true, gray_mode: GrayMode::MismatchedRegion }).weight(2),
            Choice::exact(Action::RtlRefine { shift_px: 0, refine_boxes: true, gray_mode: GrayMode::TruncatedBuffer }).weight(2),
            Choice::exact(Action::StripResize { variant: 0 }).weight(2),
            Choice::exact(Action::StripResize { variant: 1 }).weight(2),
            Choice::exact(Action::StripResize { variant: 2 }).weight(2),
            Choice::exact(Action::StripResize { variant: 3 }).weight(3),
            Choice::exact(Action::OriCacheIsolation { with_ori: false, doc_idx: 0 }).weight(3),
            Choice::exact(Action::OriCacheIsolation { with_ori: true, doc_idx: 0 }).weight(3),
            Choice::exact(Action::OriCacheIsolation { with_ori: false, doc_idx: 1 }).weight(2),
            Choice::exact(Action::OriCacheIsolation { with_ori: true, doc_idx: 1 }).weight(2),
            Choice::exact(Action::LayoutReadingOrder { variant: 0 }).weight(3),
            Choice::exact(Action::LayoutReadingOrder { variant: 1 }).weight(3),
            Choice::exact(Action::LayoutReadingOrder { variant: 2 }).weight(2),
            Choice::exact(Action::LayoutReadingOrder { variant: 3 }).weight(3),
        ]
    }

    fn act(&self, w: &mut World<'_, usize>, action: Action) -> Result<(), Failure> {
        *w.state += 1;
        w.send(HOST, action);
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(Suite)]
}