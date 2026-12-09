//! How OCR words join a page's own text (no OCR engine needed), and, on Apple platforms with
//! the `ocr` feature, recognition of a real scan.

use reader_core::{Granularity, OcrLine, OcrPage, OcrWord, Point, Quad, Rect, SearchOptions, Selection, Size, TextPage, TextPos};

fn word(text: &str, x0: f32, y0: f32, x1: f32, y1: f32) -> OcrWord {
    OcrWord { text: text.into(), quad: Quad::from_rect(Rect::new(x0, y0, x1, y1)), confidence: 0.99 }
}

fn scan() -> OcrPage {
    OcrPage {
        lines: vec![
            OcrLine { words: vec![word("NATIONAL", 60.0, 60.0, 150.0, 75.0), word("GLORY.", 155.0, 60.0, 240.0, 75.0)], block: 0, ..Default::default() },
            OcrLine { words: vec![word("illustrious", 20.0, 120.0, 120.0, 132.0), word("achieve-", 125.0, 120.0, 200.0, 132.0)], hyphenated: true, block: 1, ..Default::default() },
            OcrLine { words: vec![word("ments,", 20.0, 135.0, 80.0, 147.0), word("and", 85.0, 135.0, 110.0, 147.0)], block: 1, ..Default::default() },
        ],
        engine: "test".into(),
        ..Default::default()
    }
}

#[test]
fn ocr_words_select_copy_and_search_like_text() {
    let tp = TextPage::from_ocr(0, Size::new(300.0, 400.0), &scan());
    assert_eq!(tp.text(), "NATIONAL GLORY.\nillustrious achievements, and");
    assert!(tp.lines.iter().all(|l| l.ocr));
    // Search sees through the hyphenation.
    assert_eq!(tp.find("achievements", SearchOptions::default()).len(), 1);
    // A double-click selects a word, a triple-click a line.
    let i = tp.char_near(Point::new(100.0, 67.0)).unwrap();
    let w = Selection::start(&tp, i, Granularity::Word);
    assert_eq!(tp.text_range(w.anchor_start.index..w.anchor_end.index), "NATIONAL");
    let l = Selection::start(&tp, tp.char_near(Point::new(30.0, 140.0)).unwrap(), Granularity::Line);
    assert_eq!(tp.text_range(l.anchor_start.index..l.anchor_end.index), "ments, and");
    let _ = TextPos::default();
}

#[test]
fn cjk_ocr_words_join_without_synthetic_spaces() {
    let page = OcrPage {
        lines: vec![
            OcrLine { words: vec![word("東京", 60.0, 60.0, 100.0, 75.0), word("都", 100.0, 60.0, 120.0, 75.0)], block: 0, ..Default::default() },
            OcrLine { words: vec![word("東京", 60.0, 90.0, 100.0, 105.0), word("2026", 105.0, 90.0, 145.0, 105.0)], block: 0, ..Default::default() },
        ],
        engine: "test".into(),
        ..Default::default()
    };
    let tp = TextPage::from_ocr(0, Size::new(300.0, 400.0), &page);
    assert_eq!(tp.text(), "東京都\n東京 2026", "CJK characters gained a synthetic space");
    assert_eq!(tp.find("東京都", SearchOptions::default()).len(), 1);
    assert_eq!(tp.find("東京 2026", SearchOptions::default()).len(), 1);
}
