//! `redact` (experimental): remove text, image pixels and annotations under areas or search
//! matches, draw boxes over them, then prove it by extracting the text again.

use crate::Global;
use crate::cmd::edit::{open, save_doc};
use crate::cmd::search::{build_regex, page_string};
use crate::input::{Input, parse_pages};
use crate::out::{Fail, par_map};
use crate::write::{WriteOpts, WriteReport, report};
use clap::Args;
use reader_core::{Pattern, Query, Rect, SearchOptions};
use reader_ops::edit;
use std::collections::BTreeMap;

#[derive(Args, Debug)]
pub struct RedactArgs {
    /// The PDF.
    pub file: String,
    /// An area to redact: `PAGE:x,y,w,h` in points from the displayed top-left; repeat.
    #[arg(long, value_name = "PAGE:X,Y,W,H")]
    pub area: Vec<String>,
    /// Redact every occurrence of this text (case-insensitive, whitespace-flexible); repeat.
    #[arg(long, value_name = "TEXT")]
    pub text: Vec<String>,
    /// Redact every match of this regular expression (e.g. `\d{3}-\d{2}-\d{4}`); repeat.
    #[arg(long, value_name = "REGEX")]
    pub regex: Vec<String>,
    /// Redact every match of a kind of text, each match checked: email, phone, iban, card, date or url; repeat.
    #[arg(long, value_name = "KIND", value_parser = ["email", "phone", "iban", "card", "date", "url"])]
    pub pattern: Vec<String>,
    /// Redact a match `find` named, by its id (while the file is as find read it); repeat.
    #[arg(long, value_name = "ID")]
    pub id: Vec<String>,
    /// Pages to search for --text, --regex and --pattern (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Box colour drawn over each area: a name, #rrggbb, or `none`.
    #[arg(long, default_value = "black")]
    pub fill: String,
    /// Write the result even when re-extraction still finds text in an area.
    #[arg(long)]
    pub allow_incomplete: bool,
    /// Also take the redacted text out of bookmark titles, the document's properties and its XMP
    /// metadata (without it, they're listed as warnings).
    #[arg(long)]
    pub remove_hidden: bool,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    #[command(flatten)]
    pub write: WriteOpts,
}

fn parse_area(s: &str, n: usize) -> Result<(usize, [f64; 4]), Fail> {
    let bad = || Fail::usage(format!("--area `{s}` is not PAGE:x,y,w,h"));
    let (p, r) = s.split_once(':').ok_or_else(bad)?;
    let page = parse_pages(p, n, false)?;
    let v: Vec<f64> = r.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| bad())?;
    match (&page[..], &v[..]) {
        (&[p], &[x, y, w, h]) if w > 0.0 && h > 0.0 => Ok((p, [x, y, x + w, y + h])),
        _ => Err(bad()),
    }
}

pub fn run(a: &RedactArgs, g: &Global) -> Result<(), Fail> {
    if a.area.is_empty() && a.text.is_empty() && a.regex.is_empty() && a.pattern.is_empty() && a.id.is_empty() {
        return Err(Fail::usage("say what to redact: --area PAGE:x,y,w,h, --text TEXT, --regex PATTERN, --pattern KIND or --id ID (from find)"));
    }
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc = input.doc()?;
    let n = doc.page_count();
    let mut areas: BTreeMap<usize, Vec<[f64; 4]>> = BTreeMap::new();
    for s in &a.area {
        let (p, r) = parse_area(s, n)?;
        areas.entry(p).or_default().push(r);
    }
    let regexes = a.regex.iter().map(|r| build_regex(r, false, false, false)).collect::<Result<Vec<_>, _>>()?;
    let patterns: Vec<Query> = a.pattern.iter().filter_map(|p| Pattern::parse(p)).map(Query::pattern).collect();
    let mut matches = 0usize;
    if !a.id.is_empty() {
        let rev = reader_mcp::pdf::revision_of(&open(&input, a.password.get()?)?);
        for id in &a.id {
            let (p, r) = reader_mcp::pdf::match_of(doc, rev, id).map_err(|e| Fail::usage(e).hint(format!("`{} find` gives the matches' ids", crate::out::BIN)))?;
            matches += 1;
            for x in doc.text_page(p)?.range_rects(r) {
                areas.entry(p).or_default().push([x.x0 as f64 - 0.5, x.y0 as f64 - 0.5, x.x1 as f64 + 0.5, x.y1 as f64 + 0.5]);
            }
        }
    }
    if !a.text.is_empty() || !regexes.is_empty() || !patterns.is_empty() {
        let pages = parse_pages(&a.pages, n, false)?;
        let found = par_map(&pages, g.threads, |&p| -> Result<Vec<Rect>, Fail> {
            let tp = doc.text_page(p)?;
            let mut rects = Vec::new();
            for t in &a.text {
                for h in tp.find(t, SearchOptions::default()) {
                    rects.extend(tp.range_rects(h.start..h.end));
                }
            }
            if !regexes.is_empty() {
                let (s, map) = page_string(&tp);
                for re in &regexes {
                    for m in re.find_iter(&s).filter(|m| !m.is_empty()) {
                        rects.extend(tp.range_rects(map[m.start()]..map[m.end() - 1] + 1));
                    }
                }
            }
            for q in &patterns {
                for h in tp.find_query(q) {
                    rects.extend(h.rects);
                }
            }
            Ok(rects)
        });
        for (&p, r) in pages.iter().zip(found) {
            let r = r?;
            matches += r.len();
            for x in r {
                areas.entry(p).or_default().push([x.x0 as f64 - 0.5, x.y0 as f64 - 0.5, x.x1 as f64 + 0.5, x.y1 as f64 + 0.5]);
            }
        }
    }
    let areas: Vec<(usize, Vec<[f64; 4]>)> = areas.into_iter().collect();
    // The text taken away, to find it in form values, alternate texts, bookmarks, metadata and
    // annotations.
    let mut terms = edit::redact::text_under(doc, &areas).map_err(Fail::from)?;
    terms.extend(a.text.iter().cloned());
    let mut doc = open(&input, a.password.get()?)?;
    let fill = if a.fill.eq_ignore_ascii_case("none") {
        None
    } else {
        let c = crate::cmd::render::parse_color(&a.fill)?;
        Some([c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0])
    };
    // Images drawn under an area: their pixels get painted over.
    let images = edit::redact::images_under(&doc, &areas).map_err(Fail::from)?;
    let rep = match doc.apply(edit::Op::Redact { areas: areas.clone(), images, fill, terms, remove_hidden: a.remove_hidden }).map_err(Fail::from)? {
        edit::OpResult::Redacted(r) => r,
        _ => Default::default(),
    };
    // Written to a temporary file beside the target, checked, then moved into place.
    let out = a.write.target(&a.file, std::slice::from_ref(&a.file))?;
    // Made new, this user's only, under a random name (security audit H-6); the save
    // below renames over it.
    let tmp = if out == "-" { reader_core::private::create_in(&std::env::temp_dir(), ".redact-", ".pdf") } else { reader_ops::pdf::durable::create_beside(std::path::Path::new(&out), "redact") }.map_err(Fail::write)?.0;
    let tmp_s = tmp.to_string_lossy().into_owned();
    let _cleanup = TmpFile(tmp.clone());
    let mut w = a.write.clone();
    w.dry_run = false;
    w.in_place = false;
    // An encrypted input stays encrypted, with its password and permissions.
    let keep = reader_ops::pdf::crypt::kept(doc.source(0)).map_err(Fail::from)?;
    let user = keep.as_ref().map(|e| e.user_password.clone());
    let o = edit::SaveOptions { encrypt: keep, ..Default::default() };
    let mut written = save_doc(&doc, &tmp_s, false, &w, o, n)?;
    let pages = written.pages;
    // Proof: no character of the result has its centre in an area, and the searches find nothing.
    let check = reader_core::Document::open_with_password(&tmp, user.as_deref().filter(|u| !u.is_empty())).map_err(Fail::from)?;
    let (leftover, left_text) = edit::redact::leftover(&check, &areas).map_err(Fail::from)?;
    // A video or a sound that still plays from under an area is a redaction that didn't take.
    let media_left = edit::redact::leftover_media(&check, &areas).map_err(Fail::from)?;
    let mut remaining = 0usize;
    let searched = if a.text.is_empty() && regexes.is_empty() && patterns.is_empty() { vec![] } else { parse_pages(&a.pages, check.page_count(), false)? };
    for p in searched {
        let tp = check.text_page(p)?;
        for t in &a.text {
            remaining += tp.find(t, SearchOptions::default()).len();
        }
        for q in &patterns {
            remaining += tp.find_query(q).len();
        }
        let (s, _) = page_string(&tp);
        for re in &regexes {
            remaining += re.find_iter(&s).filter(|m| !m.is_empty()).count();
        }
    }
    let verified = leftover == 0 && remaining == 0 && media_left == 0;
    if !verified && !a.allow_incomplete {
        return Err(Fail::new("redaction_incomplete", 6, format!("after redaction, {leftover} characters remain in the areas ({left_text:?}), {media_left} media annotation(s) still play there and {remaining} matches remain; nothing was written")).hint("the text may be drawn in a way the redactor can't rewrite yet; --allow-incomplete writes the result anyway (boxes drawn), or rasterise those pages"));
    }
    drop(check);
    if !a.write.dry_run {
        if out == "-" {
            crate::out::emit(&std::fs::read(&tmp).map_err(|e| Fail::io(e.to_string()))?)?;
        } else {
            reader_ops::pdf::durable::replace(&tmp, std::path::Path::new(&out)).map_err(|e| Fail::io(format!("{out}: {e}")))?;
        }
    }
    written.path = out;
    written.pages = pages;
    let mut wr = WriteReport::new("redact", vec![a.file.clone()], a.write.dry_run);
    wr.outputs.push(written);
    wr.details = serde_json::json!({
        "experimental": true,
        "matches": matches,
        "areas": areas.iter().map(|(p, r)| serde_json::json!({"page": p + 1, "rects": r.iter().map(|x| x.map(|v| (v * 100.0).round() / 100.0)).collect::<Vec<_>>()})).collect::<Vec<_>>(),
        "removed": rep,
        "verification": {"verified": verified, "characters_left_in_areas": leftover, "media_left_in_areas": media_left, "matches_left": remaining},
    });
    wr.warnings.push("redact is experimental: check the result before sharing it".into());
    if rep.regions_rasterised > 0 {
        wr.warnings.push(format!("{} region(s) couldn't be cut exactly and were drawn again as pictures, the areas blank in them", rep.regions_rasterised));
    }
    for h in rep.hidden.iter().filter(|h| !h.removed) {
        wr.warnings.push(match h.place.as_str() {
            "outline" => format!("the bookmark {:?} holds redacted text (--remove-hidden takes it out)", h.name),
            "info" => format!("the document property {} holds redacted text (--remove-hidden removes it)", h.name),
            "annotation" => format!("an annotation ({}) holds redacted text (--remove-hidden takes it out)", h.name),
            "pieceinfo" => format!("the application data {} holds redacted text (--remove-hidden removes it)", h.name),
            "ocg" => format!("the layer {:?} holds redacted text (--remove-hidden takes it out)", h.name),
            "page-xmp" => format!("the XMP metadata of {} holds redacted text (--remove-hidden removes it)", h.name),
            "viewport" => format!("a page viewport ({}) holds redacted text (--remove-hidden takes it out)", h.name),
            _ => "the XMP metadata holds redacted text (--remove-hidden removes it)".to_string(),
        });
    }
    for term in &rep.short_terms {
        wr.warnings.push(format!("the term {term:?} is shorter than three letters and wasn't looked for outside the pages; check bookmarks, properties and metadata"));
    }
    if !verified {
        wr.warnings.push(format!("{leftover} characters remain in the areas, {media_left} media annotation(s) still play there, and {remaining} matches remain"));
    }
    report(wr, g.json)
}

/// Removes a temporary file when dropped (if it is still there).
struct TmpFile(std::path::PathBuf);
impl Drop for TmpFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    /// H-6 (security audit): redacting writes the result to a temporary file (named by
    /// this process's id and the page count) before checking it; neither it nor the file a save
    /// writes beside it is reached through a symlink planted at a name they could take.
    #[cfg(unix)]
    #[test]
    fn redacting_never_writes_through_a_planted_symlink() {
        use clap::Parser;
        let d = std::env::temp_dir().join(format!("reader-cli-redact-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let content = "BT /F1 12 Tf 72 720 Td (Name: Secret Person) Tj ET";
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
        ];
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = pdf.len();
        pdf.extend_from_slice(b"xref\n0 6\n0000000000 65535 f\r\n");
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size 6 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
        let input = d.join("in.pdf");
        std::fs::write(&input, &pdf).unwrap();
        let victim = d.join("victim");
        std::fs::write(&victim, b"the victim's file").unwrap();
        let pid = std::process::id();
        let tmp = format!(".redact-{pid}-1.pdf");
        std::os::unix::fs::symlink(&victim, d.join(&tmp)).unwrap();
        for k in 0..1_000 {
            std::os::unix::fs::symlink(&victim, d.join(format!(".{tmp}.save-{pid}-{k}.tmp"))).unwrap();
        }
        for n in 0..1000 {
            std::os::unix::fs::symlink(&victim, d.join(format!(".{tmp}.{pid}-{n}.tmp"))).unwrap();
        }
        let out = d.join("out.pdf");
        let cli = crate::Cli::try_parse_from([env!("CARGO_BIN_NAME"), "--quiet", "redact", &input.to_string_lossy(), "--text", "Secret Person", "-o", &out.to_string_lossy()]).unwrap();
        crate::dispatch(&cli.command, &cli.global).unwrap();
        assert!(std::fs::read(&victim).unwrap() == b"the victim's file", "redacting wrote through a planted symlink");
        assert!(reader_core::Document::open(&out).unwrap().text_page(0).unwrap().text().find("Secret").is_none());
        let _ = std::fs::remove_dir_all(&d);
    }
}
