//! Writes each non-English language's compiled table as a binary locale blob into a folder, for
//! the browser build to fetch beside `app_bg.wasm` (scripts/web.sh):
//!
//! ```text
//! cargo run --quiet -p reader-i18n --example web_locales -- target/web/locales
//! ```
//!
//! The format is `crates/i18n/src/lib.rs`'s (`LOCALE_MAGIC`, `decode_locale`); English is
//! compiled into the module and gets no file.

use std::path::Path;

fn main() {
    let out = std::env::args_os().nth(1).expect("usage: web_locales <out_dir>");
    let dir = Path::new(&out);
    std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for lang in reader_i18n::Language::all().filter(|l| *l != reader_i18n::Language::ENGLISH) {
        let path = dir.join(format!("{}.bin", lang.tag()));
        std::fs::write(&path, reader_i18n::encode_locale(lang)).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    }
}