use flate2::Compression;
use flate2::write::GzEncoder;
use reader_core::synctex::{self, SyncTexIndex};
use std::io::Write;
use std::path::Path;

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

// 6578176 sp == 100.0 bp; 657818 sp == 10.0 bp; 328909 sp == 5.0 bp.
const SAMPLE: &[u8] = br#"SyncTeX Version:1
Input:1:/proj/./main.tex
Input:2:/usr/local/texlive/texmf-dist/tex/latex/base/article.cls
Output:pdf
Magnification:1000
Unit:1
X Offset:0
Y Offset:0
Content:
<99
(1,50:0,0:6578176,657818,0
x1,50:1315635,0
)
>
{1
[1,10:6578176,39469056:26312704,32890880,0
(1,10:6578176,13156352:26312704,657818,328909
x1,10:6578176,13156352
k1,8:7893811,13156352:657818
x1,8:9867264,=
x1,8:16445440,13156352
x1,9:19734528,13156352
k1,10:32890880,13156352:657818
g1,10:32890880,13156352
)
(1,12:13156352,19734528:6578176,1315635,657818
(1,12,5:14471987,19734528:1973453,657818,328909
$1,12,5:14471987,19734528
)
(1,12,18:17103258,19734528:1973453,657818,328909
$1,12,18:17103258,19734528
)
)
f99:6578176,26312704
]
}1
Input:3:/proj/./chapters/ch01.tex
{2
[3,5:6578176,39469056:26312704,32890880,0
(3,5:6578176,9867264:26312704,657818,328909
x3,5:7235994,9867264
x3,5:13156352,9867264
)
]
}2
Postamble:
Count:12
"#;

#[test]
fn synctex_parse_forward_inverse_and_cold_parity() {
    let (gz, base) = (gzip(SAMPLE), Path::new("/proj"));
    let idx = SyncTexIndex::from_bytes(&gz, base.to_path_buf()).unwrap();
    let info = idx.info();
    assert_eq!((info.version, info.output.as_str(), info.page_count, info.inputs.len()), (1, "pdf", 2, 3));
    assert_eq!(info.inputs[0].path, Path::new("/proj/main.tex"));
    assert_eq!(info.inputs[2].path, Path::new("/proj/chapters/ch01.tex"));

    // Exact forward search on line 8 inside mixed-line paragraph hbox + kern left-edge anchor.
    let f8 = idx.forward(Path::new("/proj/main.tex"), 8, None).unwrap();
    assert_eq!((f8.page, f8.line, f8.exact, f8.rects.len()), (0, 8, true, 1));
    let r = f8.rects[0];
    assert!((r.x0 - 100.0).abs() < 0.05 && (r.x1 - 500.0).abs() < 0.05 && (r.y0 - 190.0).abs() < 0.05 && (r.y1 - 205.0).abs() < 0.05);
    assert!((f8.point.x - 110.0).abs() < 0.1);

    // Scaffolding-only line 10 falls back to nearest content line 9; line 11 prefers forward to 12.
    assert_eq!(idx.forward(Path::new("main.tex"), 10, None).map(|m| (m.line, m.exact)), Some((9, false)));
    assert_eq!(idx.forward(Path::new("main"), 11, None).map(|m| (m.line, m.exact)), Some((12, false)));

    // Column refinement, form instantiation, and moved-dir suffix fallback.
    assert!((idx.forward(Path::new("/proj/main.tex"), 12, Some(5)).unwrap().rects[0].x0 - 220.0).abs() < 0.1);
    assert!((idx.forward(Path::new("/proj/main.tex"), 12, Some(18)).unwrap().rects[0].x0 - 260.0).abs() < 0.1);
    let f50 = idx.forward(Path::new("/proj/main.tex"), 50, None).unwrap();
    assert!((f50.rects[0].x0 - 100.0).abs() < 0.1 && (f50.rects[0].y0 - 390.0).abs() < 0.1);
    let ch1 = idx.forward(Path::new("chapters/ch01.tex"), 5, None).unwrap();
    assert_eq!(ch1.page, 1);
    assert_eq!(idx.forward(Path::new("/other/checkout/chapters/ch01.tex"), 5, None).unwrap().page, 1);

    // Inverse search across mixed hbox, nested math column, form, and page 2 inter-sheet input.
    let inv8 = idx.inverse(0, 150.0, 198.0).unwrap();
    assert_eq!((inv8.file.as_path(), inv8.line), (Path::new("/proj/main.tex"), 8));
    assert_eq!(idx.inverse(0, 310.0, 198.0).unwrap().line, 9);
    let inv12 = idx.inverse(0, 270.0, 298.0).unwrap();
    assert_eq!((inv12.line, inv12.column), (12, Some(18)));
    let inv50 = idx.inverse(0, 125.0, 395.0).unwrap();
    assert_eq!(inv50.line, 50);
    let inv_p2 = idx.inverse(1, 200.0, 148.0).unwrap();
    assert_eq!((inv_p2.file.as_path(), inv_p2.line), (Path::new("/proj/chapters/ch01.tex"), 5));

    // Cold single-shot fast paths match warm index identically.
    assert_eq!(synctex::forward_bytes(&gz, base, Path::new("/proj/main.tex"), 8, None).unwrap().unwrap().rects, f8.rects);
    assert_eq!(synctex::forward_bytes(&gz, base, Path::new("chapters/ch01.tex"), 5, None).unwrap().unwrap().rects, ch1.rects);
    assert_eq!(synctex::inverse_bytes(&gz, base, 0, 150.0, 198.0).unwrap().unwrap(), inv8);
    assert_eq!(synctex::inverse_bytes(&gz, base, 0, 125.0, 395.0).unwrap().unwrap(), inv50);
    assert_eq!(synctex::inverse_bytes(&gz, base, 1, 200.0, 148.0).unwrap().unwrap(), inv_p2);
    assert_eq!(synctex::info_bytes(&gz, base).unwrap(), info);
}

#[test]
fn synctex_discover_busy_quoted_and_corrupt() {
    let dir = std::env::temp_dir().join(format!("reader-synctex-disc-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let pdf = dir.join("my doc.pdf");
    std::fs::write(&pdf, b"%PDF-1.4\n").unwrap();
    std::fs::write(dir.join("my doc.synctex(busy)"), b"partial").unwrap();
    assert!(synctex::is_busy(&pdf));
    assert_eq!(synctex::discover(&pdf), None);

    let quoted = dir.join("\"my doc\".synctex.gz");
    std::fs::write(&quoted, gzip(SAMPLE)).unwrap();
    assert_eq!(synctex::discover(&pdf).as_deref(), Some(quoted.as_path()));
    let unquoted = dir.join("my doc.synctex.gz");
    std::fs::write(&unquoted, gzip(SAMPLE)).unwrap();
    assert_eq!(synctex::discover(&pdf).as_deref(), Some(unquoted.as_path()));
    let _ = std::fs::remove_dir_all(&dir);

    assert!(SyncTexIndex::from_bytes(b"not synctex", Path::new(".").to_path_buf()).is_err());
    assert!(SyncTexIndex::from_bytes(&[0x1f, 0x8b, 0x08, 0x00], Path::new(".").to_path_buf()).is_err());
}

#[test]
fn synctex_malformed_sheets_forms_and_gzip_never_panic_or_oom() {
    let base = Path::new("/proj");

    // Huge sparse sheet/input/form indices must not allocate dense page tables (e.g. {4294967295 -> 32 GiB).
    let huge_idx = b"SyncTeX Version:1\nInput:4294967295:/proj/a.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nContent:\n<4294967295\nx4294967295,1:0,0\n>\n{4294967295\n(4294967295,1:0,0:6578176,657818,0\nx4294967295,1:0,0\n)\nf4294967295:0,0\n}4294967295\nPostamble:\n";
    let idx = SyncTexIndex::from_bytes(huge_idx, base.to_path_buf()).unwrap();
    assert_eq!(idx.info().page_count, 1);
    assert_eq!(synctex::info_bytes(huge_idx, base).unwrap().page_count, 1);
    assert_eq!(idx.forward(Path::new("/proj/a.tex"), 1, None).unwrap().page, 4_294_967_294);
    assert_eq!(idx.inverse(4_294_967_294, 10.0, 0.0).unwrap().line, 1);

    // Out-of-order sheets with a gap ({3 before {1, missing {2) must not invert page_hboxes slice.
    let ooo_gap = b"SyncTeX Version:1\nInput:1:/proj/a.tex\nOutput:pdf\nMagnification:1000\nUnit:1\nContent:\n{3\n(1,3:0,6578176:6578176,657818,0\nx1,3:0,6578176\n)\n(1,4:0,13156352:6578176,657818,0\nx1,4:0,13156352\n)\n}3\n{1\n(1,1:0,6578176:6578176,657818,0\nx1,1:0,6578176\n)\n}1\nPostamble:\n";
    let idx = SyncTexIndex::from_bytes(ooo_gap, base.to_path_buf()).unwrap();
    assert_eq!(idx.inverse(0, 10.0, 95.0).unwrap().line, 1);
    assert!(idx.inverse(1, 10.0, 95.0).is_none());
    assert_eq!(idx.inverse(2, 10.0, 95.0).unwrap().line, 3);

    // Unclosed sheet followed immediately by a 1-byte `{` line after CR/CRLF at EOF must not underflow slice bounds.
    let cr_underflow = b"SyncTeX Version:1\nContent:\r{1\r{";
    assert!(SyncTexIndex::from_bytes(cr_underflow, base.to_path_buf()).is_ok());
    let crlf_empty = b"SyncTeX Version:1\r\nContent:\r\n{1\r\n{";
    assert!(SyncTexIndex::from_bytes(crlf_empty, base.to_path_buf()).is_ok());
    let empty_form = b"SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n<1\n>\n<2\n(1,7:0,6578176:6578176,657818,0\nx1,7:0,6578176\n)\n>\n{1\nf2:0,0\n}1\n";
    assert_eq!(SyncTexIndex::from_bytes(empty_form, base.to_path_buf()).unwrap().forward(Path::new("/proj/a.tex"), 7, None).unwrap().line, 7);

    // Direct and mutual cyclic form references must fail cleanly without hanging or overflowing the stack.
    let self_cycle = b"SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n<1\nf1:0,0\nf1:0,0\n>\n{1\nf1:0,0\n}1\n";
    assert!(SyncTexIndex::from_bytes(self_cycle, base.to_path_buf()).is_err());
    assert!(synctex::inverse_bytes(self_cycle, base, 0, 0.0, 0.0).is_err());

    let mutual_cycle = b"SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n<1\nf2:0,0\n>\n<2\nf1:0,0\n>\n{1\nf1:0,0\n}1\n";
    assert!(SyncTexIndex::from_bytes(mutual_cycle, base.to_path_buf()).is_err());

    // Exponential DAG ("billion laughs") form expansion must fail fast without allocating gigabytes.
    let mut dag = String::from("SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n");
    for k in 1u32..32 {
        dag.push_str(&format!("<{k}\nf{n}:0,0\nf{n}:0,0\n>\n", n = k + 1));
    }
    dag.push_str("<32\nx1,1:0,0\n>\n{1\nf1:0,0\n}1\n");
    assert!(SyncTexIndex::from_bytes(dag.as_bytes(), base.to_path_buf()).is_err());
    assert!(synctex::inverse_bytes(dag.as_bytes(), base, 0, 0.0, 0.0).is_err());

    // Empty-form exponential DAG must also be rejected cleanly.
    let mut empty_dag = String::from("SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n");
    for k in 1u32..32 {
        empty_dag.push_str(&format!("<{k}\nf{n}:0,0\nf{n}:0,0\n>\n", n = k + 1));
    }
    empty_dag.push_str("<32\n>\n{1\nf1:0,0\n}1\n");
    assert!(SyncTexIndex::from_bytes(empty_dag.as_bytes(), base.to_path_buf()).is_err());

    // Deep non-cyclic linear form chains (>8 levels) work without hitting an arbitrary depth cap.
    let mut chain = String::from("SyncTeX Version:1\nInput:1:/proj/a.tex\nContent:\n");
    for k in 1u32..20 {
        chain.push_str(&format!("<{k}\nf{n}:0,0\n>\n", n = k + 1));
    }
    chain.push_str("<20\n(1,77:6578176,6578176:6578176,657818,0\nx1,77:6578176,6578176\n)\n>\n{1\nf1:0,0\n}1\n");
    let chain_idx = SyncTexIndex::from_bytes(chain.as_bytes(), base.to_path_buf()).unwrap();
    assert_eq!(chain_idx.forward(Path::new("/proj/a.tex"), 77, None).unwrap().line, 77);

    // Forged gzip ISIZE trailer (4 GiB) on a tiny payload must not pre-allocate 256 MiB.
    let mut gz_forged = gzip(b"SyncTeX Version:1\nContent:\n");
    let n = gz_forged.len();
    gz_forged[n - 4..n].copy_from_slice(&u32::MAX.to_le_bytes());
    let _ = SyncTexIndex::from_bytes(&gz_forged, base.to_path_buf());
}
