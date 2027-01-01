//! reader-ocr's reading order, from lines an engine found (none is needed).

use reader_ocr::{ImageRef, OcrOptions, Quad, RawLine, RawWord, Rect, finish_text_layer};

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
