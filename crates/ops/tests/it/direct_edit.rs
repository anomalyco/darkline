//! Direct page editing: invisible text runs and blocks, moving and deleting runs and paragraphs,
//! re-flowing a paragraph to a new width, page images' alignment and resource clean-up, lift
//! previews, and the bundled fonts' fallback.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::picture::ImageData;
use reader_ops::edit::text::{Editing, Grow, Search, TextTarget};
use reader_ops::edit::{
    EditDoc, FontSpec, LiftTarget, Op, OpResult, SaveMode, SaveOptions, Source, StandardFont, TextBox, add_text, lift,
    measure_text, new_blank, page_images, text,
};
use std::sync::Arc;

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn open(bytes: &[u8]) -> EditDoc {
    EditDoc::open(Arc::new(Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, 0).unwrap()))
}

fn save(d: &EditDoc, mode: SaveMode) -> (Vec<u8>, String) {
    let mut out = Vec::new();
    let report = d.save_to(&mut out, &SaveOptions { mode, ..Default::default() }).unwrap();
    (out, report.mode)
}

fn shift(r: [f64; 4], delta: [f64; 2]) -> [f64; 4] {
    [r[0] + delta[0], r[1] + delta[1], r[2] + delta[0], r[3] + delta[1]]
}

fn near(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() <= tol)
}

/// A 300 x 200 page with Helvetica (`/F1`) and `content`.
fn text_doc(content: &str) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ])
}

fn image_obj(rgb: [u8; 3]) -> Vec<u8> {
    stream(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &rgb,
    )
}

/// A 200 x 200 page with Helvetica text and a red image.
fn text_and_image_doc() -> Vec<u8> {
    let content = b"BT /F1 12 Tf 20 150 Td (Lift me) Tj ET\nq 50 0 0 50 120 30 cm /Im1 Do Q";
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>".to_vec(),
        stream("", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        image_obj([200, 30, 40]),
    ])
}

fn render_overlay(base: &Document, overlay: reader_core::Overlay) -> Bitmap {
    let doc = base.with_overlay(overlay).unwrap();
    doc.render(&RenderRequest { annotations: false, background: [0, 0, 0, 0], ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap()
}

fn alpha_any(b: &Bitmap, rect: [f64; 4]) -> bool {
    let x0 = (rect[0].floor().max(0.0) as u32).min(b.width);
    let y0 = (rect[1].floor().max(0.0) as u32).min(b.height);
    let x1 = (rect[2].ceil().max(0.0) as u32).min(b.width);
    let y1 = (rect[3].ceil().max(0.0) as u32).min(b.height);
    for y in y0..y1 {
        for x in x0..x1 {
            if b.data[((y * b.width + x) * 4 + 3) as usize] > 0 {
                return true;
            }
        }
    }
    false
}

fn alpha_outside(b: &Bitmap, rect: [f64; 4]) -> bool {
    let r = [rect[0] - 2.0, rect[1] - 2.0, rect[2] + 2.0, rect[3] + 2.0];
    for y in 0..b.height {
        for x in 0..b.width {
            let p = [x as f64, y as f64, x as f64 + 1.0, y as f64 + 1.0];
            let inside = p[0] >= r[0] && p[1] >= r[1] && p[2] <= r[2] && p[3] <= r[3];
            if !inside && b.data[((y * b.width + x) * 4 + 3) as usize] > 0 {
                return true;
            }
        }
    }
    false
}

/// Greedy-wrapped lines in Helvetica 12 on a 300 x 300 page, `measure` points wide, and the text.
fn paragraph_doc(words: &[&str], measure: f64) -> (Vec<u8>, String) {
    let font = FontSpec::Standard(StandardFont::Helvetica);
    let w = |s: &str| measure_text(&font, s, 12.0).unwrap();
    let space = w(" ");
    let mut lines: Vec<Vec<&str>> = vec![Vec::new()];
    for word in words {
        let line = lines.last_mut().unwrap();
        let with = if line.is_empty() { w(word) } else { line.iter().map(|x| w(x)).sum::<f64>() + line.len() as f64 * space + w(word) };
        if !line.is_empty() && with > measure {
            lines.push(vec![word]);
        } else {
            line.push(word);
        }
    }
    let mut content = String::from("BT /F1 12 Tf 20 450 Td 14 TL");
    for (k, l) in lines.iter().enumerate() {
        if k > 0 {
            content.push_str(" T*");
        }
        content.push_str(&format!(" ({}) Tj", l.join(" ")));
    }
    content.push_str(" ET");
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 500] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    (bytes, lines.iter().map(|l| l.join(" ")).collect::<Vec<_>>().join(" "))
}

fn without_id(b: &[u8]) -> Vec<u8> {
    let mut v = b.to_vec();
    if let Some(i) = v.windows(4).position(|w| w == b"/ID[")
        && let Some(j) = v[i + 4..].iter().position(|&c| c == b']')
    {
        v[i + 4..i + 4 + j].fill(b'0');
    }
    v
}

fn words_of(d: &EditDoc) -> Vec<String> {
    text::runs(d, 0).unwrap().into_iter().flat_map(|r| r.text.split_whitespace().map(str::to_string).collect::<Vec<_>>()).collect()
}

#[test]
fn invisible_text_runs_and_ocr_blocks_are_not_visible_or_editable() {
    let content = "BT /F1 12 Tf 20 150 Td (Visible line) Tj ET\n\
                   BT /F1 12 Tf 3 Tr 20 120 Td (Ocr three) Tj ET\n\
                   BT /F1 12 Tf 7 Tr 20 90 Td (Ocr seven) Tj ET\n\
                   BT /F1 12 Tf 0 Tr 20 60 Td (Other visible) Tj ET";
    let mut d = open(&text_doc(content));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 4, "{runs:?}");
    let flags: Vec<bool> = runs.iter().map(|r| r.visible).collect();
    assert_eq!(flags, [true, false, false, true], "render modes 3 and 7 draw nothing and stay uncoalesced");
    let visible_lines = vec![runs[0].rect, runs[3].rect];
    let hidden_lines = vec![runs[1].rect, runs[2].rect];
    let found = vec![(visible_lines.clone(), None), (hidden_lines, None)];
    let blocks = text::page_blocks(&d, 0, found, &[]).unwrap();
    assert_eq!(blocks.len(), 1, "an all-invisible OCR block isn't an outline: {blocks:?}");
    assert_eq!(blocks[0].lines, visible_lines);
    assert_eq!(blocks[0].move_why, None);
    // The content stream still has all four runs for edits that know their indices.
    assert_eq!(runs[1].text, "Ocr three");
    assert_eq!(runs[2].text, "Ocr seven");
    // An invisible run isn't matched in an editable block: its block was dropped, and deleting by
    // a run index that exists still works.
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Run(1) }).unwrap();
    assert_eq!(text::runs(&d, 0).unwrap().len(), 3);
}

#[test]
fn moving_runs_paragraphs_rotated_pages_and_uneven_blocks() {
    // A single run, moved twice, undone and redone, saved both ways.
    let mut d = open(&text_doc("BT /F1 12 Tf 20 150 Td (Hello moved) Tj ET"));
    let r0 = text::runs(&d, 0).unwrap().remove(0);
    let d1 = [10.0, 20.0];
    let res = d.apply(Op::MoveText { page: 0, target: TextTarget::Run(0), delta: d1 }).unwrap();
    let OpResult::Placed { rect, lines, .. } = res else { panic!("expected Placed") };
    assert!(near(rect, shift(r0.rect, d1), 0.05), "{rect:?} vs {:?}", shift(r0.rect, d1));
    assert_eq!(lines.len(), 1);
    let moved = text::runs(&d, 0).unwrap().remove(0);
    assert!(near(moved.rect, shift(r0.rect, d1), 0.05));
    assert_eq!(moved.text, "Hello moved");
    assert_eq!(moved.font, "Helvetica");
    // Moving again, then undo and redo.
    let d2 = [5.0, -3.0];
    let res = d.apply(Op::MoveText { page: 0, target: TextTarget::Run(0), delta: d2 }).unwrap();
    let OpResult::Placed { rect: rect2, .. } = res else { panic!("expected Placed") };
    assert!(near(rect2, shift(r0.rect, [15.0, 17.0]), 0.05));
    d.undo().unwrap();
    assert!(near(text::runs(&d, 0).unwrap()[0].rect, shift(r0.rect, d1), 0.05));
    d.redo().unwrap();
    assert!(near(text::runs(&d, 0).unwrap()[0].rect, shift(r0.rect, [15.0, 17.0]), 0.05));
    // Incremental and rewritten saves reopen with the move.
    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let (bytes, kind) = save(&d, mode);
        assert_eq!(kind, if mode == SaveMode::Incremental { "incremental" } else { "rewrite" });
        let again = open(&bytes);
        let r = text::runs(&again, 0).unwrap().remove(0);
        assert_eq!(r.text, "Hello moved");
        assert!(near(r.rect, shift(r0.rect, [15.0, 17.0]), 0.05), "{:?}", r.rect);
    }

    // A multi-line paragraph moves as a block.
    let mut d = open(&text_doc(
        "BT /F1 12 Tf 14 TL 20 150 Td (First line) Tj T* (Second line) Tj T* (Third line) Tj ET",
    ));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 3);
    let lines: Vec<[f64; 4]> = runs.iter().map(|r| r.rect).collect();
    let delta = [7.0, 11.0];
    let res = d.apply(Op::MoveText { page: 0, target: TextTarget::Block(lines.clone()), delta }).unwrap();
    let OpResult::Placed { lines: new_lines, .. } = res else { panic!("expected Placed") };
    assert_eq!(new_lines.len(), 3);
    for (old, new) in lines.iter().zip(&new_lines) {
        assert!(near(*new, shift(*old, delta), 0.05));
    }
    let after = text::runs(&d, 0).unwrap();
    for (old, r) in runs.iter().zip(&after) {
        assert_eq!(r.text, old.text);
        assert!(near(r.rect, shift(old.rect, delta), 0.05));
    }

    // A /Rotate 90 page moves in page space.
    let rotated = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Rotate 90 /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", b"BT /F1 12 Tf 40 50 Td (Rotated text) Tj ET"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    let mut d = open(&rotated);
    let r0 = text::runs(&d, 0).unwrap().remove(0);
    let delta = [7.0, 11.0];
    d.apply(Op::MoveText { page: 0, target: TextTarget::Run(0), delta }).unwrap();
    let moved = text::runs(&d, 0).unwrap().remove(0);
    assert_eq!(moved.text, "Rotated text");
    assert!(near(moved.rect, shift(r0.rect, delta), 0.2), "{:?} -> {:?}", r0.rect, moved.rect);
    // Its block moves too, though its lines can't be edited as a paragraph.
    let l = moved.rect;
    let line_box = [l[0] - 1.0, l[1] - 1.0, l[2] + 1.0, l[3] + 1.0];
    let blocks = text::page_blocks(&d, 0, vec![(vec![line_box], None)], &[]).unwrap();
    assert!(blocks[0].why.is_some(), "a turned page edits a line at a time");
    assert_eq!(blocks[0].move_why, None);

    // A block with uneven leading can't be edited as a paragraph, but can move (its show operators
    // stay their own).
    let mut d = open(&text_doc(
        "BT /F1 12 Tf 20 150 Td (First line) Tj 0 -14 Td (Second line) Tj 0 -20 Td (Third line) Tj ET",
    ));
    let runs = text::runs(&d, 0).unwrap();
    let lines: Vec<[f64; 4]> = runs.iter().map(|r| r.rect).collect();
    let blocks = text::page_blocks(&d, 0, vec![(lines.clone(), None)], &[]).unwrap();
    assert_eq!(blocks.len(), 1);
    assert!(blocks[0].why.is_some(), "uneven leading isn't edited as a paragraph");
    assert_eq!(blocks[0].move_why, None, "moving keeps its own operators: {blocks:?}");
    let delta = [3.0, 9.0];
    d.apply(Op::MoveText { page: 0, target: TextTarget::Block(lines.clone()), delta }).unwrap();
    for (old, r) in runs.iter().zip(text::runs(&d, 0).unwrap()) {
        assert!(near(r.rect, shift(old.rect, delta), 0.05));
    }

    // Text sharing a positioning stretch with text that wouldn't move is refused; moving the
    // whole block moves both.
    let mut d = open(&text_doc("BT /F1 12 Tf 20 150 Td (First) Tj 1 0 0 rg (Second) Tj ET"));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 2);
    let err = d.apply(Op::MoveText { page: 0, target: TextTarget::Run(0), delta: [10.0, 0.0] }).unwrap_err();
    assert!(err.message.contains("shares its position"), "{}", err.message);
    let line = [runs[0].rect[0], runs[0].rect[1], runs[1].rect[2].max(runs[0].rect[2]), runs[0].rect[3].max(runs[1].rect[3])];
    d.apply(Op::MoveText { page: 0, target: TextTarget::Block(vec![line]), delta: [10.0, 0.0] }).unwrap();
    let after = text::runs(&d, 0).unwrap();
    assert!(near(after[0].rect, shift(runs[0].rect, [10.0, 0.0]), 0.05));
    assert!(near(after[1].rect, shift(runs[1].rect, [10.0, 0.0]), 0.05));
}

#[test]
fn deleting_runs_blocks_and_text_beside_a_neighbour() {
    // A run deleted, undone, redone, saved and reopened.
    let mut d = open(&text_doc("BT /F1 12 Tf 20 150 Td (Delete me) Tj ET"));
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Run(0) }).unwrap();
    assert!(text::runs(&d, 0).unwrap().is_empty());
    d.undo().unwrap();
    assert_eq!(text::runs(&d, 0).unwrap()[0].text, "Delete me");
    d.redo().unwrap();
    assert!(text::runs(&d, 0).unwrap().is_empty());
    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let (bytes, _) = save(&d, mode);
        assert!(text::runs(&open(&bytes), 0).unwrap().is_empty());
    }

    // A paragraph's lines deleted together.
    let mut d = open(&text_doc(
        "BT /F1 12 Tf 14 TL 20 150 Td (Line one) Tj T* (Line two) Tj T* (Line three) Tj ET",
    ));
    let lines: Vec<[f64; 4]> = text::runs(&d, 0).unwrap().iter().map(|r| r.rect).collect();
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Block(lines) }).unwrap();
    assert!(text::runs(&d, 0).unwrap().is_empty());

    // A run deleted from the same positioning stretch keeps the next run's place.
    let mut d = open(&text_doc("BT /F1 12 Tf 20 150 Td (Keep this) Tj 1 0 0 rg (Stay here) Tj ET"));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 2);
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Run(0) }).unwrap();
    let after = text::runs(&d, 0).unwrap();
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].text, "Stay here");
    assert!(near(after[0].rect, runs[1].rect, 0.05), "neighbour moved: {:?} -> {:?}", runs[1].rect, after[0].rect);

    // A `'` operator's line move and advance stay for the next text.
    let mut d = open(&text_doc("BT /F1 12 Tf 14 TL 20 150 Td (Head) Tj (On line) ' 0 0 1 rg (After) Tj ET"));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 3, "{runs:?}");
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Run(1) }).unwrap();
    let after = text::runs(&d, 0).unwrap();
    assert_eq!(after.len(), 2);
    let last = after.iter().find(|r| r.text == "After").expect("After stays");
    assert!(near(last.rect, runs[2].rect, 0.05), "' moved its neighbour: {:?} -> {:?}", runs[2].rect, last.rect);

    // A `"` operator's spacing and line move stay too.
    let mut d = open(&text_doc("BT /F1 12 Tf 14 TL 3 Tw 1 Tc 20 150 Td (Head) Tj 3 1 (Quoted) \" 0 0 1 rg (After) Tj ET"));
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs.len(), 3, "{runs:?}");
    d.apply(Op::DeleteText { page: 0, target: TextTarget::Run(1) }).unwrap();
    let after = text::runs(&d, 0).unwrap();
    let last = after.iter().find(|r| r.text == "After").expect("After stays");
    assert!(near(last.rect, runs[2].rect, 0.05), "\" moved its neighbour: {:?} -> {:?}", runs[2].rect, last.rect);
}

#[test]
fn reflowing_a_paragraph_narrows_widens_and_drags_its_edge() {
    let words = [
        "ab", "ba", "aab", "abb", "bab", "aba", "bba", "aaa", "abab", "baba", "bbba", "aabb",
        "abba", "baab", "babb", "aaab", "bbab", "abbb", "baaa", "baba", "aaba", "abaa", "baba", "aabb",
    ];
    let (bytes, original_text) = paragraph_doc(&words, 90.0);
    let mut d = open(&bytes);
    let lines: Vec<[f64; 4]> = text::runs(&d, 0).unwrap().iter().map(|r| r.rect).collect();
    assert!(lines.len() >= 3, "the paragraph wraps at 90 pt: {}", lines.len());
    let blocks = text::page_blocks(&d, 0, vec![(lines.clone(), None)], &[]).unwrap();
    assert!(blocks[0].why.is_none(), "paragraph gate: {:?}", blocks[0].why);

    // Narrower: wraps to more lines.
    let x_narrow = [20.0, 60.0];
    let res = d.apply(Op::ReflowText { page: 0, lines: lines.clone(), x: x_narrow, grow: Grow::Push }).unwrap();
    let OpResult::Placed { rect: narrow_rect, lines: narrow_lines, .. } = res else { panic!("expected Placed") };
    assert!(narrow_lines.len() > lines.len(), "{} -> {}", lines.len(), narrow_lines.len());
    assert!(narrow_lines.iter().all(|l| l[0] >= 19.9 && l[2] <= 60.5), "{narrow_lines:?}");
    assert_eq!(words_of(&d).join(" "), original_text);
    let expect_rect = narrow_lines.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |r, l| [r[0].min(l[0]), r[1].min(l[1]), r[2].max(l[2]), r[3].max(l[3])]);
    assert!(near(narrow_rect, expect_rect, 0.05));
    // Undo and redo.
    d.undo().unwrap();
    let restored = text::runs(&d, 0).unwrap();
    assert_eq!(restored.len(), lines.len());
    for (old, r) in lines.iter().zip(&restored) {
        assert!(near(r.rect, *old, 0.05));
    }
    d.redo().unwrap();
    assert_eq!(text::runs(&d, 0).unwrap().len(), narrow_lines.len());

    // Widening from the original wraps to fewer lines.
    d.undo().unwrap();
    let x_wide = [20.0, 200.0];
    let res = d.apply(Op::ReflowText { page: 0, lines: lines.clone(), x: x_wide, grow: Grow::Push }).unwrap();
    let OpResult::Placed { lines: wide_lines, .. } = res else { panic!("expected Placed") };
    assert!(wide_lines.len() < lines.len(), "{} -> {}", lines.len(), wide_lines.len());
    assert_eq!(words_of(&d).join(" "), original_text);
    // Save and reopen both ways from the widened state.
    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let (out, _) = save(&d, mode);
        let again = open(&out);
        let r = text::runs(&again, 0).unwrap();
        assert_eq!(r.len(), wide_lines.len(), "reopened line count");
        assert_eq!(words_of(&again).join(" "), original_text);
    }

    // Dragging the left edge shifts where the lines start.
    d.undo().unwrap();
    let x_shift = [30.0, 100.0];
    d.apply(Op::ReflowText { page: 0, lines: lines.clone(), x: x_shift, grow: Grow::Push }).unwrap();
    let shifted = text::runs(&d, 0).unwrap();
    assert!((shifted[0].rect[0] - 30.0).abs() < 0.1, "{:?}", shifted[0].rect);
    assert_eq!(words_of(&d).join(" "), original_text);

    // The editing preview sets its width too: narrower wraps lower, a run refuses, too narrow
    // refuses.
    let d0 = open(&bytes);
    let mut ed = Editing::block(&d0, 0, &lines, 1.0).unwrap();
    let text0 = ed.text();
    let before = ed.preview(&text0, Search::Indexed).unwrap();
    ed.set_width(x_narrow).unwrap();
    let narrow = ed.preview(&text0, Search::Indexed).unwrap();
    assert!(narrow.baselines.last().unwrap() > before.baselines.last().unwrap(), "{:?} vs {:?}", narrow.baselines.last(), before.baselines.last());
    assert!(ed.set_width([20.0, 25.0]).is_err(), "too narrow for its type");
    assert!(ed.set_width([20.0, f64::NAN]).is_err());
    let mut line = Editing::run(&d0, 0, 0, 1.0).unwrap();
    assert!(line.set_width(x_narrow).is_err());
}

#[test]
fn page_images_alignment_and_shared_xobject_retirement() {
    // 45-degree rotation isn't axis-aligned; upright and quarter turns are.
    let im1 = image_obj([10, 20, 30]);
    let c0 = stream("", b"q 50 0 0 50 20 50 cm /Im1 Do Q");
    let c1 = stream("", b"q 0 50 -50 0 100 50 cm /Im1 Do Q");
    let c2 = stream("", b"q 35.355 35.355 -35.355 35.355 100 50 cm /Im1 Do Q");
    let axis = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 6 0 R /Resources << /XObject << /Im1 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 7 0 R /Resources << /XObject << /Im1 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 8 0 R /Resources << /XObject << /Im1 9 0 R >> >> >>".to_vec(),
        c0, c1, c2, im1,
    ]);
    let d = open(&axis);
    let a0 = page_images::list(&d, 0).unwrap();
    let a1 = page_images::list(&d, 1).unwrap();
    let a2 = page_images::list(&d, 2).unwrap();
    assert!(a0[0].axis_aligned, "upright image");
    assert!(a1[0].axis_aligned, "a quarter turn is axis-aligned");
    assert!(!a2[0].axis_aligned, "a 45-degree turn isn't axis-aligned");

    // Two pages sharing /Pages /Resources with one image.
    let shared = || {
        let c0 = stream("", b"q 50 0 0 50 20 100 cm /Im1 Do Q");
        let c1 = stream("", b"q 50 0 0 50 120 100 cm /Im1 Do Q");
        pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 200] /Resources << /XObject << /Im1 7 0 R >> >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
            c0, c1, image_obj([222, 33, 44]),
        ])
    };
    let bytes = shared();
    let fresh = open(&bytes);
    let original_rewrite = save(&fresh, SaveMode::Rewrite).0;
    let mut d = open(&bytes);
    let page1_before = page_images::list(&d, 1).unwrap()[0].rect;
    // Moving on page 0 leaves page 1's image and shared resources intact.
    d.apply(Op::MovePageImage { page: 0, index: 0, rect: [40.0, 60.0, 100.0, 120.0] }).unwrap();
    assert!(near(page_images::list(&d, 0).unwrap()[0].rect, [40.0, 60.0, 100.0, 120.0], 0.05));
    assert!(near(page_images::list(&d, 1).unwrap()[0].rect, page1_before, 0.05));
    // Remove it from page 0: page 1 still has it, and the rewritten file still holds it.
    d.apply(Op::RemovePageImage { page: 0, index: 0 }).unwrap();
    assert!(page_images::list(&d, 0).unwrap().is_empty());
    assert_eq!(page_images::list(&d, 1).unwrap().len(), 1);
    let (after_one, _) = save(&d, SaveMode::Rewrite);
    assert!(after_one.windows(3).any(|w| w == [222, 33, 44]), "page 1's image was retired too soon");
    // Remove it from page 1 too: the shared image XObject is retired from the rewritten file.
    d.apply(Op::RemovePageImage { page: 1, index: 0 }).unwrap();
    assert!(page_images::list(&d, 1).unwrap().is_empty());
    let (after_both, _) = save(&d, SaveMode::Rewrite);
    assert!(!after_both.windows(3).any(|w| w == [222, 33, 44]), "unused image XObject stayed in the rewritten file");
    assert!(!after_both.windows(b"/Subtype /Image".len()).any(|w| w == b"/Subtype /Image"));
    // Undo the two removals and the move: the document is as it was, bit for bit.
    d.undo().unwrap();
    d.undo().unwrap();
    d.undo().unwrap();
    assert_eq!(page_images::list(&d, 0).unwrap().len(), 1);
    assert_eq!(page_images::list(&d, 1).unwrap().len(), 1);
    assert_eq!(without_id(&save(&d, SaveMode::Rewrite).0), without_id(&original_rewrite), "undo didn't restore the shared resources and image");

    // Sequential removal from a page inheriting /Pages /Resources: removing the shared image
    // first copies /Resources inline onto page 0; removing the solo image second must still
    // retire it from the ancestor /Pages /Resources while keeping the shared image for page 1.
    let seq = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 200] /Resources << /XObject << /ImShared 7 0 R /ImSolo 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream("", b"q 50 0 0 50 20 100 cm /ImShared Do Q q 50 0 0 50 120 100 cm /ImSolo Do Q"),
        stream("", b"q 50 0 0 50 20 100 cm /ImShared Do Q"),
        image_obj([211, 44, 55]),
        image_obj([199, 88, 77]),
    ]);
    let mut d = open(&seq);
    d.apply(Op::RemovePageImage { page: 0, index: 0 }).unwrap();
    d.apply(Op::RemovePageImage { page: 0, index: 0 }).unwrap();
    let (rewritten, _) = save(&d, SaveMode::Rewrite);
    assert!(rewritten.windows(3).any(|w| w == [211, 44, 55]), "shared image still drawn on page 1");
    assert!(!rewritten.windows(3).any(|w| w == [199, 88, 77]), "solo image stayed in rewritten file after sequential removal");
}

#[test]
fn lifting_text_images_and_added_images_previews_only_that_element() {
    let bytes = text_and_image_doc();
    let mut d = open(&bytes);
    let base = Document::from_bytes(bytes.clone(), None).unwrap();
    let runs = text::runs(&d, 0).unwrap();
    assert_eq!(runs[0].text, "Lift me");
    let text_rect = runs[0].rect;
    let image_rect = page_images::list(&d, 0).unwrap()[0].rect;
    assert!(!alpha_any(&base.render(&RenderRequest { annotations: false, background: [0, 0, 0, 0], ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap(), [0.0, 0.0, 0.0, 0.0]));

    // Text lifted: ink draws only the text, under keeps the image and drops the text.
    let t = lift(&d, 0, &LiftTarget::Text(TextTarget::Run(0))).unwrap();
    assert_eq!(text::runs(&d, 0).unwrap()[0].text, "Lift me", "lift doesn't change the document");
    let ink = render_overlay(&base, t.ink);
    assert!(alpha_any(&ink, text_rect), "ink has the text");
    assert!(!alpha_outside(&ink, text_rect), "ink has nothing else");
    let under = render_overlay(&base, t.under);
    assert!(!alpha_any(&under, text_rect), "under has no text");
    assert!(alpha_any(&under, image_rect), "under keeps the image");

    // Image lifted: ink draws only the image, under keeps the text.
    let i = lift(&d, 0, &LiftTarget::Image(0)).unwrap();
    let ink = render_overlay(&base, i.ink);
    assert!(alpha_any(&ink, image_rect), "ink has the image");
    assert!(!alpha_outside(&ink, image_rect), "ink has nothing else");
    let under = render_overlay(&base, i.under);
    assert!(!alpha_any(&under, image_rect), "under has no image");
    assert!(alpha_any(&under, text_rect), "under keeps the text");

    // An image added by the editor lifts too, found by its id.
    let raw = [30, 180, 60].repeat(8 * 8);
    let mut jpg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpg, 90).encode(&raw, 8, 8, jpeg_encoder::ColorType::Rgb).unwrap();
    let added = ImageData { name: "added.jpg".into(), bytes: Arc::new(jpg) };
    let added_rect = [20.0, 120.0, 80.0, 180.0];
    d.apply(Op::AddImage { page: 0, rect: added_rect, image: added, id: "a1".into(), opts: Default::default() }).unwrap();
    let list = page_images::list(&d, 0).unwrap();
    assert!(list.iter().any(|img| img.added.as_deref() == Some("a1")), "{list:?}");
    let a = lift(&d, 0, &LiftTarget::Added("a1".into())).unwrap();
    let ink = render_overlay(&base, a.ink);
    assert!(alpha_any(&ink, added_rect), "ink has the added image");
    assert!(!alpha_outside(&ink, added_rect), "ink has nothing else");
    let under = render_overlay(&base, a.under);
    assert!(!alpha_any(&under, added_rect), "under has no added image");
    assert!(alpha_any(&under, text_rect), "under keeps the page's text");
    assert!(alpha_any(&under, image_rect), "under keeps the page's image");
    assert!(lift(&d, 0, &LiftTarget::Added("missing".into())).is_err());
    assert_eq!(page_images::list(&d, 0).unwrap().len(), list.len(), "lift leaves the document as it was");
}

#[test]
fn lifting_an_image_inside_a_form_copies_the_form_chain_isolated() {
    let form_content = b"q 50 0 0 50 20 20 cm /Im1 Do Q 0 0 1 rg 150 150 20 20 re f";
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << /Fm1 5 0 R >> >> >>".to_vec(),
        stream("", b"q /Fm1 Do Q"),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Resources << /XObject << /Im1 6 0 R >> >>", form_content),
        image_obj([200, 30, 40]),
    ]);
    let mut d = open(&bytes);
    let base = Document::from_bytes(bytes.clone(), None).unwrap();
    let img = page_images::list(&d, 0).unwrap();
    assert_eq!(img.len(), 1);
    assert!(img[0].in_form);
    let image_rect = img[0].rect;
    let blue_rect = [150.0, 30.0, 170.0, 50.0];
    let full = LiftTarget::Image(0);
    let l = lift(&d, 0, &full).unwrap();
    let ink = render_overlay(&base, l.ink);
    assert!(alpha_any(&ink, image_rect), "ink keeps the image inside the form");
    assert!(!alpha_outside(&ink, image_rect), "ink drops the form's other paint");
    let under = render_overlay(&base, l.under);
    assert!(!alpha_any(&under, image_rect), "under drops the image from the form copy");
    assert!(alpha_any(&under, blue_rect), "under keeps the form's other paint");
    // Removing the image for a lift doesn't change the document.
    d.apply(Op::RemovePageImage { page: 0, index: 0 }).unwrap();
    assert!(page_images::list(&d, 0).unwrap().is_empty());
}

#[test]
fn text_with_characters_outside_winansi_sets_with_the_bundled_fonts_fallback() {
    let mut d = new_blank(1, [300.0, 300.0]).unwrap();
    let item = TextBox {
        text: "\u{414} \u{142}\u{f3}d\u{17a}".into(),
        rect: [20.0, 20.0, 0.0, 0.0],
        font: FontSpec::Standard(StandardFont::Helvetica),
        size: 14.0,
        ..Default::default()
    };
    add_text(&mut d, 0, &item).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let doc = Document::from_bytes(out, None).unwrap();
    let text = doc.text_page(0).unwrap().text();
    assert!(text.contains('\u{414}'), "Cyrillic missing from {text:?}");
    assert!(text.contains('\u{142}'), "Latin Extended missing from {text:?}");
    assert!(text.contains('\u{f3}'), "accented Latin missing from {text:?}");
}

#[test]
fn moving_text_in_a_tight_clip_refuses_cleanly() {
    let base = open(&text_doc("BT /F1 12 Tf 20 150 Td (Clipped text) Tj ET"));
    let r = text::runs(&base, 0).unwrap().remove(0).rect;
    let ux = r[0] - 0.2;
    let uy = 200.0 - r[3] - 0.2;
    let uw = r[2] - r[0] + 0.4;
    let uh = r[3] - r[1] + 0.4;
    let content = format!("q {ux:.3} {uy:.3} {uw:.3} {uh:.3} re W n BT /F1 12 Tf 20 150 Td (Clipped text) Tj ET Q");
    let mut d = open(&text_doc(&content));
    let before = text::runs(&d, 0).unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].text, "Clipped text");
    let blocks = text::page_blocks(&d, 0, vec![(vec![before[0].rect], None)], &[]).unwrap();
    assert_eq!(blocks[0].move_why.as_deref(), Some("This text is clipped to where it is, so it can't be moved."));
    let err = text::move_text(&mut d, 0, &TextTarget::Run(0), [2.0, 0.0]).unwrap_err().to_string();
    assert!(err.contains("clipped") && err.contains("cut it off"), "{err}");
    let after = text::runs(&d, 0).unwrap();
    assert!(near(after[0].rect, before[0].rect, 0.05), "refused move changed the text");
    let err = text::move_text(&mut d, 0, &TextTarget::Run(0), [0.0, 2.0]).unwrap_err().to_string();
    assert!(err.contains("clipped"), "{err}");
}
