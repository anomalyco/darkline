//! G25: a page stored turned (`/Rotate 90`, `180` or `270`) keeps its text editable where it
//! stands. The text is set upright in the page's own coordinates, so `runs` must not call it
//! turned, `edit-text` must change it (shorter, longer, or in a font the run lacks), and the page
//! must draw it where it was and the way up its turn puts it. Text a producer turned itself (a 45°
//! watermark) stays blocked. And a watermark removed takes its image out of the file with it.

use crate::common::*;
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// `objs` (object 1 the catalog) as `page.pdf` in `d`.
fn write_pdf(d: &Path, objs: &[String]) -> std::path::PathBuf {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut at = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        at.push(pdf.len());
        pdf.extend(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = pdf.len();
    pdf.extend(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in at {
        pdf.extend(format!("{o:010} 00000 n \n").as_bytes());
    }
    pdf.extend(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    let f = d.join("page.pdf");
    std::fs::write(&f, pdf).unwrap();
    f
}

/// A one-page PDF (Helvetica as F1) whose page draws `content`.
fn page_pdf(d: &Path, content: &str) -> std::path::PathBuf {
    write_pdf(
        d,
        &[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        ],
    )
}

fn rect(v: &serde_json::Value) -> [f64; 4] {
    serde_json::from_value(v.clone()).unwrap()
}

/// How far along `dir` (a unit vector) a page-space box reaches: its lowest and highest.
fn span(r: [f64; 4], dir: (f64, f64)) -> (f64, f64) {
    let a = r[0] * dir.0 + r[1] * dir.1;
    let b = r[2] * dir.0 + r[3] * dir.1;
    (a.min(b), a.max(b))
}

/// The box around `a` and `b`.
fn join(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// The box around `r` grown by `pad` points each way.
fn grow(r: [f64; 4], pad: f64) -> [f64; 4] {
    [r[0] - pad, r[1] - pad, r[2] + pad, r[3] + pad]
}

fn within(outer: [f64; 4], inner: [f64; 4]) -> bool {
    inner[0] >= outer[0] && inner[1] >= outer[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

#[test]
fn text_on_a_page_stored_turned_is_edited_where_it_stands() {
    let d = tmp("turned-edit");
    let content = "BT /F1 18 Tf 72 700 Td (Hello World) Tj ET\n\
                   BT /F1 12 Tf 72 660 Td (Second line of body text) Tj ET\n\
                   q 0.7071 0.7071 -0.7071 0.7071 300 400 cm BT /F1 12 Tf 0 0 Td (Watermark) Tj ET Q\n";
    let base = page_pdf(&d, content);
    for deg in [90, 180, 270] {
        let rotated = d.join(format!("rotated-{deg}.pdf"));
        let edited = d.join(format!("edited-{deg}.pdf"));
        std::fs::copy(&base, &rotated).unwrap();
        ok(&["pages", s(&rotated), "--rotate", &deg.to_string(), "--in-place"]);
        std::fs::copy(&rotated, &edited).unwrap();

        // Its text is upright in the page's own coordinates: only the watermark, which its
        // producer turned, is turned.
        let before = json(&["runs", s(&edited)]);
        let runs = before["pages"][0]["runs"].as_array().unwrap();
        assert_eq!(runs.len(), 3, "{deg}°: {runs:?}");
        for r in &runs[..2] {
            assert!(r.get("blocked").is_none(), "{deg}°: “{}” is blocked: {}", r["text"].as_str().unwrap_or_default(), r["blocked"]);
        }
        assert_eq!(runs[2]["blocked"], "Turned or slanted text can't be edited yet.", "{deg}°");
        let was: Vec<[f64; 4]> = runs.iter().map(|r| rect(&r["rect"])).collect();

        // Shorter, then longer, then a character the run's font lacks (a bundled face sets it).
        ok(&["edit-text", s(&edited), "-p", "1", "-r", "1", "--text", "Hi", "--in-place"]);
        let set = json(&["edit-text", s(&edited), "-p", "1", "-r", "2", "--text", "A longer second line of body text than before", "--in-place"]);
        assert_eq!(set["details"]["run"], 2);
        let fb = json(&["edit-text", s(&edited), "-p", "1", "-r", "1", "--text", "Hαi", "--in-place"]);
        assert!(!fb["details"]["fallbacks"].as_array().is_none_or(|f| f.is_empty()), "{deg}°: no fallback for α: {fb}");

        let t = ok(&["text", s(&edited)]);
        assert!(t.contains("Hαi\n"), "{deg}°: {t}");
        assert!(t.contains("A longer second line of body text than before\n"), "{deg}°: {t}");
        // Still stored turned, its page as big as the turn makes it.
        let info = json(&["info", s(&edited)]);
        assert_eq!(info["pages"][0]["rotation"], deg);
        assert_eq!(info["pages"][0]["width"], if deg == 180 { 612.0 } else { 792.0 }, "{deg}°: {:?}", info["pages"][0]);

        // Only the two edited lines' pixels changed, and each one where it was or now reaches:
        // drawn along the page's own x, which the turn makes run down (90°), left (180°) or up
        // (270°), never across the page.
        let now = json(&["runs", s(&edited)]);
        let after = now["pages"][0]["runs"].as_array().unwrap();
        let dir = match deg {
            90 => (0.0, 1.0),
            180 => (-1.0, 0.0),
            270 => (0.0, -1.0),
            _ => (1.0, 0.0),
        };
        let perp = (-dir.1, dir.0);
        let mut allowed: Vec<[f64; 4]> = was[..2].iter().map(|r| grow(*r, 4.0)).collect();
        for r in after.iter().filter(|r| !r["text"].as_str().unwrap_or_default().contains("Watermark")) {
            let r = rect(&r["rect"]);
            let (lo, hi) = span(r, perp);
            for (k, a) in allowed.iter_mut().enumerate() {
                let (x, y) = span(grow(was[k], 4.0), perp);
                if hi.min(y) - lo.max(x) > 0.0 {
                    *a = join(*a, grow(r, 4.0));
                }
            }
        }
        let o = run(&["diff", "--schema", "1", s(&rotated), s(&edited), "--json"]);
        // Diff exits 1 when they differ, which is the point.
        assert_eq!(o.status.code(), Some(1), "{deg}°: {} {}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        let diff: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{deg}°: not one JSON document ({e})"));
        let page = &diff["pages"][0];
        assert_eq!(page["changed"], true, "{deg}°: the edit changed no pixels");
        for region in page["regions"].as_array().unwrap() {
            let b = rect(&region["bbox"]);
            assert!(allowed.iter().any(|a| within(*a, b)), "{deg}°: the render changed at {b:?}, outside the edited lines {allowed:?}");
        }
    }
}
/// Removing a marked watermark took its drawing off the pages and left the image itself in the
/// saved file, named by the pages' resources, for anyone to take out.
#[test]
fn a_removed_image_watermark_leaves_no_image_in_the_file() {
    let d = tmp("watermark-image");
    let base = page_pdf(&d, "BT /F1 18 Tf 72 700 Td (Body) Tj ET");
    let logo = d.join("logo.png");
    let mut e = png::Encoder::new(std::fs::File::create(&logo).unwrap(), 2, 1);
    e.set_color(png::ColorType::Rgb);
    e.write_header().unwrap().write_image_data(&[255, 0, 0, 0, 0, 255]).unwrap();
    let (marked, clean) = (d.join("marked.pdf"), d.join("clean.pdf"));
    ok(&["stamp", s(&base), "--watermark-image", s(&logo), "--rotate", "45", "-o", s(&marked)]);
    let images = |p: &Path| String::from_utf8_lossy(&std::fs::read(p).unwrap()).matches("/Subtype/Image").count();
    assert_eq!(images(&marked), 1);
    ok(&["watermarks", s(&marked), "--remove", "all", "-o", s(&clean)]);
    assert_eq!(images(&clean), 0, "the removed watermark's image is still in the file");
    assert!(ok(&["text", s(&clean)]).contains("Body"));
}

/// Regression: `merge --outline files` deduplicated bookmark titles by filename stem instead of
/// source index, shifting later titles onto the wrong sources when distinct input paths shared a
/// stem. `split --outline files` and `pages --outline files` / `--outline none` also need aligned
/// source titles and must honour the outline mode.
#[test]
fn merge_and_page_edits_keep_outline_titles_aligned_with_sources() {
    let d = tmp("outline-source-titles");
    let left_dir = d.join("left");
    let right_dir = d.join("right");
    std::fs::create_dir_all(&left_dir).unwrap();
    std::fs::create_dir_all(&right_dir).unwrap();

    let left_report = left_dir.join("report.pdf");
    let right_report = right_dir.join("report.pdf");
    let summary = d.join("summary.pdf");
    let plain_one = page_pdf(&d, "BT /F1 14 Tf 72 700 Td (One) Tj ET");
    std::fs::copy(&plain_one, &left_report).unwrap();
    std::fs::copy(&plain_one, &right_report).unwrap();
    std::fs::copy(&plain_one, &summary).unwrap();

    let titles_and_pages = |pdf: &Path| -> Vec<(String, i64)> {
        let out = json(&["outline", "get", s(pdf)]);
        out["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["title"].as_str().unwrap().to_string(), e["page"].as_i64().unwrap()))
            .collect()
    };

    // 1. Distinct paths with identical stems keep one title per source in order.
    let same_stem = d.join("same-stem.pdf");
    ok(&["merge", s(&left_report), s(&right_report), s(&summary), "--outline", "files", "-o", s(&same_stem)]);
    assert_eq!(
        titles_and_pages(&same_stem),
        vec![("report".into(), 1), ("report".into(), 2), ("summary".into(), 3)],
    );

    // 2. `--outline none` drops bookmarks; `--outline keep` preserves source bookmarks without wrapping.
    let form_src = fixture(&d);
    let form_copy = d.join("form.pdf");
    std::fs::copy(&form_src, &form_copy).unwrap();
    let keep_out = d.join("keep.pdf");
    ok(&["merge", s(&form_copy), s(&summary), "--outline", "keep", "-o", s(&keep_out)]);
    assert_eq!(titles_and_pages(&keep_out), vec![("Intro".into(), 1), ("Two".into(), 2)]);
    let none_out = d.join("none.pdf");
    ok(&["merge", s(&form_copy), s(&summary), "--outline", "none", "-o", s(&none_out)]);
    assert!(titles_and_pages(&none_out).is_empty());

    // 3. Repeated identical path without form fields shares one source and one bookmark.
    let two_page = d.join("alpha.pdf");
    ok(&["merge", s(&left_report), s(&right_report), "-o", s(&two_page)]);
    let shared_out = d.join("shared.pdf");
    let p1 = format!("{}:1", s(&two_page));
    let p2 = format!("{}:2", s(&two_page));
    ok(&["merge", &p1, s(&summary), &p2, "--outline", "files", "-o", s(&shared_out)]);
    assert_eq!(titles_and_pages(&shared_out), vec![("alpha".into(), 1), ("summary".into(), 2)]);

    // 4. Repeated identical path WITH form fields creates two separate sources and two bookmarks,
    //    preserving each source's nested outline and keeping both forms fillable.
    let form_dup = d.join("form-dup.pdf");
    ok(&["merge", s(&form_copy), s(&form_copy), "--outline", "files", "-o", s(&form_dup)]);
    let form_outline = json(&["outline", "get", s(&form_dup)]);
    let entries = form_outline["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2, "{form_outline}");
    assert_eq!(entries[0]["title"], "form");
    assert_eq!(entries[0]["page"], 1);
    assert_eq!(entries[0]["children"][0]["title"], "Intro");
    assert_eq!(entries[1]["title"], "form");
    assert_eq!(entries[1]["page"], 4);
    assert_eq!(entries[1]["children"][0]["title"], "Intro");
    let fields = json(&["forms", s(&form_dup)]);
    assert_eq!(fields["fields"].as_array().unwrap().len(), 2, "both repeated forms stay fillable: {fields}");

    // 5. `split --outline files` uses the input's stem instead of "Document 1".
    let split_pat = d.join("part-{n}.pdf");
    ok(&["split", s(&form_copy), "--every", "2", "--outline", "files", "-o", s(&split_pat)]);
    assert_eq!(titles_and_pages(&d.join("part-1.pdf")), vec![("form".into(), 1)]);
    assert_eq!(titles_and_pages(&d.join("part-2.pdf")), vec![("form".into(), 1)]);

    // 6. `pages --insert-file --outline files` aligns titles with sources, and
    //    `pages --insert-blank --outline none` honours `--outline none` instead of taking the
    //    in-tree fast path that ignored `--outline`.
    let pages_files = d.join("pages-files.pdf");
    ok(&["pages", s(&form_copy), "--insert-file", s(&summary), "--outline", "files", "-o", s(&pages_files)]);
    assert_eq!(titles_and_pages(&pages_files), vec![("form".into(), 1), ("summary".into(), 4)]);
    let pages_none = d.join("pages-none.pdf");
    ok(&["pages", s(&form_copy), "--insert-blank", "end", "--outline", "none", "-o", s(&pages_none)]);
    assert!(titles_and_pages(&pages_none).is_empty());
}
