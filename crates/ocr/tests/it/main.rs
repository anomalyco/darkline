//! reader-ocr's reading order, from lines an engine found (none is needed).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use reader_ocr::{
    CancelToken, Direction, Engine, GrayImage, ImageRef, Ocr, OcrError, OcrOptions, OcrRequest, PixelRect, Quad,
    RawLine, RawWord, Rect, finish_text_layer,
};

#[test]
fn incomplete_images_never_reach_pixel_kernels() {
    let gray = reader_ocr::GrayImage { width: 64, height: 64, data: vec![0; 128] };
    assert!(gray.marks(1.0).is_none());
    assert!(ImageRef::new(&[0; 4], 1, 2, usize::MAX).is_err());
}

#[test]
fn ocr_cache_key_matches_standalone_cache_key_with_engine_version() {
    use reader_ocr::{CancelToken, Engine, Ocr, OcrError, OcrRequest, cache_key, image_hash};

    struct VersionedEngine(&'static str);
    impl Engine for VersionedEngine {
        fn id(&self) -> &str { "vision" }
        fn name(&self) -> String { "vision:r3".into() }
        fn version(&self) -> String { self.0.into() }
        fn recognize(&self, _: ImageRef<'_>, _: &OcrOptions, _: &CancelToken) -> Result<Vec<RawLine>, OcrError> { Ok(Vec::new()) }
    }

    let rgba = vec![240u8; 8 * 8 * 4];
    let img = ImageRef::new(&rgba, 8, 8, 32).unwrap();
    let opts = OcrOptions { languages: vec!["de".into(), "en".into()], ..Default::default() };
    let req = OcrRequest::new(img).with_options(opts.clone());

    let ocr15 = Ocr::new().with_engine(VersionedEngine("15.0"));
    let ocr16 = Ocr::new().with_engine(VersionedEngine("16.0"));
    let key15 = ocr15.cache_key(&req).unwrap();
    let key16 = ocr16.cache_key(&req).unwrap();
    assert_eq!(key15, cache_key(&image_hash(&img), &opts, "vision:r3", "15.0"));
    assert_ne!(key15, key16);
}

#[cfg(feature = "paddle")]
#[test]
fn detector_requires_one_score_per_pixel() {
    use reader_ocr::paddle::{Detector, detect};

    // Single ONNX GlobalAveragePool: three scores instead of a 32x32 plane. The
    // inverse mismatch would write past the end of the threshold mask.
    let model = b"\x08\x07:X\n\x19\n\x01X\x12\x01Y\x22\x11GlobalAveragePool\x12\x01g\
                  Z\x1b\n\x01X\x12\x16\n\x14\x08\x01\x12\x10\n\x02\x08\x01\n\x02\x08\x03\n\x02\x08 \n\x02\x08 \
                  b\x1b\n\x01Y\x12\x16\n\x14\x08\x01\x12\x10\n\x02\x08\x01\n\x02\x08\x03\n\x02\x08\x01\n\x02\x08\x01B\x04\n\x00\x10\x0b";
    let det = Detector::from_bytes(model.to_vec(), "").unwrap();
    let image = ImageRef::new(&[255; 16 * 16 * 4], 16, 16, 64).unwrap();
    assert!(matches!(detect(&det, image, 32), Err(reader_ocr::OcrError::Model(_))));
}

/// The copied text of a page whose lines are at `(x, y)`, 10 px a character and 20 high.
fn read(lines: &[(f32, f32, &str)]) -> String {
    let pixels = vec![255; 4 * 1000 * 1000];
    let raw = lines
        .iter()
        .map(|&(x, y, text)| {
            let quad = |from: usize, n: usize| Quad::from_rect(Rect::new(x + 10.0 * from as f32, y, 10.0 * n as f32, 20.0));
            let mut at = 0;
            let words = text
                .split(' ')
                .map(|w| {
                    at += w.len() + 1;
                    RawWord { text: w.into(), quad: quad(at - w.len() - 1, w.len()), confidence: 1.0 }
                })
                .collect();
            RawLine { quad: quad(0, text.len()), confidence: 1.0, words }
        })
        .collect();
    let image = ImageRef::new(&pixels, 1000, 1000, 4000).unwrap();
    finish_text_layer(image, None, reader_ocr::PixelRect { x: 0, y: 0, width: 1000, height: 1000 }, raw, &OcrOptions::default(), None, "test".into()).text()
}

/// A real bug's guard: the dates at the right of a scanned CV's jobs were read after the last job.
#[test]
fn a_line_at_the_right_is_read_with_its_row_and_columns_stay_whole() {
    let long = "- Taught maths to classes of thirty students for six years and ran a weekly coding club";
    let text = read(&[
        (50.0, 100.0, "Teacher, Greenfield"),
        (830.0, 100.0, "2018 - 2024"),
        (50.0, 125.0, long),
        (50.0, 150.0, "Volunteer, Food Bank"),
        (830.0, 150.0, "2016 - 2018"),
        (50.0, 175.0, long),
    ]);
    assert_eq!(text, format!("Teacher, Greenfield 2018 - 2024\n{long}\nVolunteer, Food Bank 2016 - 2018\n{long}"));

    // A place over the dates, with nothing under them: no column of their own.
    let text = read(&[
        (50.0, 100.0, "Northwind"),
        (870.0, 100.0, "Tallinn"),
        (50.0, 125.0, "Engineer"),
        (830.0, 125.0, "2016 - 2020"),
        (50.0, 150.0, "- Built the billing service"),
    ]);
    assert_eq!(text, "Northwind Tallinn\nEngineer 2016 - 2020\n- Built the billing service");

    // The same with the places and dates read a pixel or two off their rows, under a point as wide as
    // the page, and hollow bullets read as an "o".
    let wide = "o Tested trading strategies and wrote the reports for the board at the end of each";
    let text = read(&[
        (50.0, 100.0, "Lucena Research"),
        (890.0, 102.0, "Lagos"),
        (50.0, 125.0, "Data Scientist"),
        (830.0, 127.0, "2012 - 2014"),
        (70.0, 150.0, wide),
        (90.0, 174.0, "month of the year, with a summary for the press and one for the staff in every office"),
        (50.0, 200.0, "Northwind"),
        (870.0, 198.0, "Tallinn"),
        (50.0, 225.0, "Engineer"),
        (830.0, 227.0, "2016 - 2020"),
        (70.0, 250.0, wide),
    ]);
    assert!(text.starts_with(&format!("Lucena Research Lagos\nData Scientist 2012 - 2014\n{wide}")), "{text}");
    assert!(text.ends_with(&format!("Northwind Tallinn\nEngineer 2016 - 2020\n{wide}")), "{text}");

    // A sentence read in two pieces isn't a row.
    let text = read(&[
        (50.0, 100.0, "The committee met in the spring, and the chair asked each region to go ahead."),
        (50.0, 124.0, "Dynamic languages such as"),
        (330.0, 125.0, "JavaScript, Python and Ruby are popular with them"),
        (50.0, 150.0, "since they are expressive and make it easy to ship a program as a source file."),
    ]);
    assert!(text.contains("such as\nJavaScript, Python and Ruby are popular with them since"), "{text}");

    // A sidebar's short lines level with a job's aren't in its rows.
    let text = read(&[
        (50.0, 100.0, "Skills"),
        (50.0, 125.0, "Python"),
        (50.0, 150.0, "Rust"),
        (50.0, 175.0, "SQL"),
        (400.0, 100.0, "Teacher, Greenfield"),
        (830.0, 100.0, "2018 - 2024"),
        (400.0, 125.0, "- Taught maths to classes of thirty"),
        (400.0, 150.0, "- Ran a weekly coding club"),
        (400.0, 175.0, "- Wrote the reports"),
    ]);
    assert_eq!(text, "Skills Python Rust SQL\nTeacher, Greenfield 2018 - 2024\n- Taught maths to classes of thirty - Ran a weekly coding club - Wrote the reports");

    // Nor are a place and dates level with its points.
    let text = read(&[
        (50.0, 100.0, "Engineer, Northwind"),
        (870.0, 100.0, "Tallinn"),
        (50.0, 125.0, "- Built the billing service"),
        (830.0, 125.0, "2016 - 2020"),
        (50.0, 150.0, "- Led a team of four"),
    ]);
    assert!(text.contains("Tallinn 2016 - 2020"), "{text}");
    // Dates level with no line are still read.
    let text = read(&[
        (50.0, 100.0, "Engineer, Northwind"),
        (870.0, 100.0, "Tallinn"),
        (830.0, 122.0, "2016 - 2020"),
        (50.0, 133.0, "- Built the billing service"),
    ]);
    assert!(text.contains("Tallinn 2016 - 2020"), "{text}");
    // Nor is a wrapped title mixed with its wrapped dates.
    let text = read(&[
        (50.0, 100.0, "Engineer, Harbour Freight"),
        (700.0, 100.0, "Jun 2018 - Feb"),
        (50.0, 125.0, "Systems"),
        (700.0, 125.0, "2021"),
        (50.0, 150.0, "- Built the shipment tracking service for the warehouses"),
    ]);
    assert!(text.contains("Harbour Freight Systems") && text.contains("Feb 2021"), "{text}");

    // Or a letter's date in the address beside it. A list's amounts are in its rows.
    let text = read(&[
        (50.0, 100.0, "Northwind Ltd"),
        (820.0, 100.0, "Invoice 1234"),
        (50.0, 125.0, "Long Street 12"),
        (840.0, 125.0, "1 May 2024"),
        (50.0, 150.0, "10115 Tallinn, Harju county, Estonia"),
    ]);
    assert_eq!(text, "Northwind Ltd Long Street 12 10115 Tallinn, Harju county, Estonia\nInvoice 1234 1 May 2024");
    let text = read(&[
        (50.0, 100.0, "Hosting"),
        (880.0, 100.0, "120.00"),
        (50.0, 125.0, "Support"),
        (890.0, 125.0, "40.00"),
        (50.0, 150.0, "Storage for backups"),
        (900.0, 150.0, "9.50"),
    ]);
    assert_eq!(text, "Hosting 120.00\nSupport 40.00\nStorage for backups 9.50");

    // Line numbers in the margin stay out of the sentence beside them.
    let text = read(&[
        (50.0, 100.0, "The costs stay within the budget that was agreed last year in"),
        (900.0, 100.0, "5"),
        (50.0, 125.0, "Tallinn and Lagos, and the board publishes a short summary in"),
        (890.0, 125.0, "10"),
        (50.0, 150.0, "October every year."),
    ]);
    assert!(text.contains("last year in Tallinn") && text.contains("summary in October"), "{text}");
}

/// A real bug's guard: duplicate asides, hyphenation across a row, and columns folded into rows.
#[test]
fn beside_rows_do_not_duplicate_drop_or_interleave() {
    // Two close left lines overlap the same right-hand line of a two-line aside block while the
    // second right-hand line sits between rows: must not panic, duplicate, or drop the second line.
    let tail = "- Built the billing service for users";
    let text = read(&[
        (50.0, 100.0, "Alpha"),
        (50.0, 113.0, "Beta"),
        (50.0, 140.0, tail),
        (800.0, 106.0, "120.00"),
        (810.0, 127.0, "40.00"),
    ]);
    for want in ["Alpha", "Beta", tail, "120.00", "40.00"] {
        assert!(text.contains(want), "missing {want}: {text}");
    }
    assert_eq!(text.matches("120.00").count(), 1, "{text}");
    assert_eq!(text.matches("40.00").count(), 1, "{text}");

    // A hyphen at the end of a host line in a side-by-side row is not a line-break hyphen.
    let text = read(&[
        (50.0, 100.0, "R&D-"),
        (500.0, 100.0, "since 2020"),
        (50.0, 140.0, "- Built the pipeline"),
    ]);
    assert!(text.contains("R&D- since 2020"), "{text}");
    assert!(!text.contains("R&D-since"), "{text}");

    // Two-column prose beside short left headings stays in its own column.
    let headings = [(50.0, 100.0, "Intro"), (50.0, 125.0, "Overview of the document"), (50.0, 150.0, "- Details")];
    let mut lines = headings.to_vec();
    lines.extend([(400.0, 100.0, "The quick brown fox jumps over"), (400.0, 125.0, "and climbs the fence smoothly.")]);
    let text = read(&lines);
    assert!(text.contains("Intro Overview of the document - Details"), "{text}");
    assert!(text.contains("The quick brown fox jumps over and climbs the fence smoothly."), "{text}");
    assert!(!text.contains("Intro The quick"), "{text}");

    let mut lines = headings.to_vec();
    lines.extend([
        (400.0, 100.0, "Quarterly results were published today"),
        (400.0, 125.0, "Regional offices reported steady gains"),
    ]);
    let text = read(&lines);
    assert!(text.contains("Intro Overview of the document - Details"), "{text}");
    assert!(text.contains("Quarterly results were published today Regional offices reported steady gains"), "{text}");
    assert!(!text.contains("Intro Quarterly"), "{text}");
}

/// Paint an opaque black rectangle onto an RGBA white canvas.
fn fill_black(rgba: &mut [u8], width: u32, x0: u32, y0: u32, x1: u32, y1: u32) {
    for y in y0..y1 {
        for x in x0..x1 {
            let o = (y as usize * width as usize + x as usize) * 4;
            rgba[o..o + 4].copy_from_slice(&[0, 0, 0, 255]);
        }
    }
}

/// A real bug's guard: RTL lines pass words right-to-left (descending visual `s`), so `snap_to_ink`
/// used to clamp `words[1..]` against `words[0]`'s right edge and leave them unsnapped.
#[test]
fn rtl_snap_to_ink_refines_all_words_in_reading_order() {
    let (w, h) = (400u32, 80u32);
    let mut rgba = vec![255u8; 4 * w as usize * h as usize];
    // Three distinct black ink blocks at y=26..50: left (40..100), middle (160..220), right (280..340).
    fill_black(&mut rgba, w, 40, 26, 100, 50);
    fill_black(&mut rgba, w, 160, 26, 220, 50);
    fill_black(&mut rgba, w, 280, 26, 340, 50);

    let image = ImageRef::new(&rgba, w, h, w as usize * 4).unwrap();
    let gray = image.to_gray();
    // Words in RTL reading order (rightmost first), each with loose engine boxes padded 12 px past ink.
    let raw = vec![RawLine {
        quad: Quad::from_rect(Rect::new(20.0, 20.0, 340.0, 36.0)),
        confidence: 0.95,
        words: vec![
            RawWord { text: "مرحبا".into(), quad: Quad::from_rect(Rect::new(268.0, 20.0, 84.0, 36.0)), confidence: 0.95 },
            RawWord { text: "بالعالم".into(), quad: Quad::from_rect(Rect::new(148.0, 20.0, 84.0, 36.0)), confidence: 0.95 },
            RawWord { text: "العربي".into(), quad: Quad::from_rect(Rect::new(28.0, 20.0, 84.0, 36.0)), confidence: 0.95 },
        ],
    }];

    let layer = finish_text_layer(image, Some(&gray), PixelRect { x: 0, y: 0, width: w, height: h }, raw, &OcrOptions::default(), None, "test".into());
    assert_eq!(layer.blocks.len(), 1);
    let line = &layer.blocks[0].lines[0];
    assert_eq!(line.direction, Direction::Rtl);
    assert_eq!(line.words.len(), 3);
    assert_eq!(line.words.iter().map(|wd| wd.text.as_str()).collect::<Vec<_>>(), vec!["مرحبا", "بالعالم", "العربي"]);

    let expected = [(280.0f32, 340.0f32), (160.0, 220.0), (40.0, 100.0)];
    for (wd, (ex0, ex1)) in line.words.iter().zip(expected) {
        let b = wd.quad.bounds();
        assert!(
            (b.x - ex0).abs() <= 2.0 && (b.right() - ex1).abs() <= 2.0 && (b.y - 26.0).abs() <= 2.0 && (b.bottom() - 50.0).abs() <= 2.0,
            "word {} snapped to {:?}, expected x={ex0}..{ex1}, y=26..50",
            wd.text,
            b
        );
    }
}

/// A real bug's guard: `finish_text_layer` must honour `options.refine_boxes = false` even when a
/// caller supplies `Some(&gray)`, and ignore mismatched or malformed `GrayImage` buffers.
#[test]
fn finish_text_layer_respects_refine_boxes_and_gray_dimensions() {
    let (w, h) = (200u32, 80u32);
    let mut rgba = vec![255u8; 4 * w as usize * h as usize];
    fill_black(&mut rgba, w, 50, 26, 110, 50);
    let image = ImageRef::new(&rgba, w, h, w as usize * 4).unwrap();
    let gray = image.to_gray();
    let raw = || {
        vec![RawLine {
            quad: Quad::from_rect(Rect::new(30.0, 20.0, 100.0, 36.0)),
            confidence: 0.95,
            words: vec![RawWord { text: "hello".into(), quad: Quad::from_rect(Rect::new(30.0, 20.0, 100.0, 36.0)), confidence: 0.95 }],
        }]
    };
    let full = PixelRect { x: 0, y: 0, width: w, height: h };

    // refine_boxes = false keeps the engine's exact box even when gray is provided.
    let no_refine = OcrOptions { refine_boxes: false, ..Default::default() };
    let layer = finish_text_layer(image, Some(&gray), full, raw(), &no_refine, None, "test".into());
    let b = layer.blocks[0].lines[0].words[0].quad.bounds();
    assert!((b.x - 30.0).abs() < 0.01 && (b.right() - 130.0).abs() < 0.01, "unexpectedly refined: {b:?}");

    // Mismatched full-page gray with a cropped region must not snap against the wrong coordinates.
    let cropped = PixelRect { x: 20, y: 10, width: 150, height: 60 };
    let layer = finish_text_layer(image, Some(&gray), cropped, raw(), &OcrOptions::default(), None, "test".into());
    let b = layer.blocks[0].lines[0].words[0].quad.bounds();
    assert!((b.x - 50.0).abs() < 0.01 && (b.right() - 150.0).abs() < 0.01, "snapped with mismatched gray: {b:?}");

    // Malformed GrayImage with truncated buffer must not panic.
    let broken = GrayImage { width: w, height: h, data: Vec::new() };
    let layer = finish_text_layer(image, Some(&broken), full, raw(), &OcrOptions::default(), None, "test".into());
    let b = layer.blocks[0].lines[0].words[0].quad.bounds();
    assert!((b.x - 30.0).abs() < 0.01 && (b.right() - 130.0).abs() < 0.01, "unexpectedly changed: {b:?}");
}

struct CountingEngine(Arc<AtomicUsize>);

impl Engine for CountingEngine {
    fn id(&self) -> &str {
        "counting"
    }
    fn recognize(&self, _image: ImageRef<'_>, _options: &OcrOptions, _cancel: &CancelToken) -> Result<Vec<RawLine>, OcrError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

/// A real bug's guard: an already-cancelled `CancelToken` exits `recognize_cancellable` at entry
/// without running `to_gray`, blank detection, or any engine.
#[test]
fn recognize_cancellable_returns_cancelled_immediately_without_invoking_engine() {
    let calls = Arc::new(AtomicUsize::new(0));
    let ocr = Ocr::new().with_engine(CountingEngine(Arc::clone(&calls)));
    let pixels = vec![255u8; 4 * 64 * 64];
    let image = ImageRef::new(&pixels, 64, 64, 64 * 4).unwrap();
    let cancel = CancelToken::new();
    cancel.cancel();

    let err = ocr.recognize_cancellable(&OcrRequest::new(image), &cancel).unwrap_err();
    assert_eq!(err, OcrError::Cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

/// A real bug's guard: `resize_rgb_region` matches `resize_rgb` cropped bit-for-bit (both shrinking
/// and growing) and handles a `20_000 x 1` narrow strip without allocating a multi-GiB intermediate.
#[test]
fn resize_rgb_region_matches_resize_rgb_and_handles_narrow_strips() {
    let (w, h) = (47u32, 31u32);
    let mut rgba = vec![0u8; 4 * w as usize * h as usize];
    for y in 0..h {
        for x in 0..w {
            let o = (y as usize * w as usize + x as usize) * 4;
            rgba[o] = ((x * 7 + y * 13) % 256) as u8;
            rgba[o + 1] = ((x * 11 + y * 5) % 256) as u8;
            rgba[o + 2] = ((x * 3 + y * 17) % 256) as u8;
            rgba[o + 3] = if (x + y) % 5 == 0 { 180 } else { 255 };
        }
    }
    let image = ImageRef::new(&rgba, w, h, w as usize * 4).unwrap();

    for (rw, rh, ox, oy, cw, ch) in [(23u32, 17u32, 5u32, 3u32, 11u32, 9u32), (96, 70, 19, 13, 40, 30)] {
        let full = image.resize_rgb(rw, rh);
        let region = image.resize_rgb_region(rw, rh, ox, oy, cw, ch);
        assert_eq!(region.len(), cw as usize * ch as usize);
        for dy in 0..ch as usize {
            for dx in 0..cw as usize {
                assert_eq!(
                    region[dy * cw as usize + dx],
                    full[(oy as usize + dy) * rw as usize + (ox as usize + dx)],
                    "mismatch at ({dx}, {dy}) for {rw}x{rh} crop ({ox},{oy},{cw},{ch})"
                );
            }
        }
    }

    // 20_000 x 1 strip: orientation's short-side=256 resize implies a 5_120_000 x 256 virtual grid
    // (3.66 GiB if materialized), but the 224x224 center window allocates only ~150 KiB.
    let (sw, sh) = (20_000u32, 1u32);
    let mut strip_rgba = vec![0u8; 4 * sw as usize * sh as usize];
    for x in 0..sw as usize {
        strip_rgba[x * 4..x * 4 + 4].copy_from_slice(&[40, 120, 200, 255]);
    }
    let strip = ImageRef::new(&strip_rgba, sw, sh, sw as usize * 4).unwrap();
    let (rw, rh) = (sw * 256, 256u32);
    let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
    let crop = strip.resize_rgb_region(rw, rh, ox, oy, 224, 224);
    assert_eq!(crop.len(), 224 * 224);
    assert_eq!(crop[0], [40, 120, 200]);
    assert_eq!(crop[224 * 224 - 1], [40, 120, 200]);

    // 65_536 x 1 strip (virtual width 2^24): f64 coordinate math preserves smooth ramp resolution
    // across the center 224-wide crop instead of collapsing adjacent samples in f32.
    let sw2 = 65_536u32;
    let mut ramp = vec![0u8; 4 * sw2 as usize];
    for x in 0..sw2 as usize {
        let v = if x < 32_768 { 0u8 } else { 255u8 };
        ramp[x * 4..x * 4 + 4].copy_from_slice(&[v, v, v, 255]);
    }
    let ramp_img = ImageRef::new(&ramp, sw2, 1, sw2 as usize * 4).unwrap();
    let (rw2, rh2) = (sw2 * 256, 256u32);
    let (ox2, oy2) = ((rw2 - 224) / 2, (rh2 - 224) / 2);
    let ramp_crop = ramp_img.resize_rgb_region(rw2, rh2, ox2, oy2, 224, 224);
    let distinct: std::collections::BTreeSet<u8> = (0..224).map(|dx| ramp_crop[dx][0]).collect();
    assert!(distinct.len() >= 200, "65536x1 center ramp collapsed to {} distinct values", distinct.len());
}
