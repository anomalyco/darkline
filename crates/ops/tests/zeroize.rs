//! M-4 (security audit): passwords given for encrypting, and every copy made of them on
//! the way to the keys, are wiped before their memory is freed. An allocator that looks at each
//! block as it's freed finds them if they aren't; its own test binary, as it's the process's.

use reader_ops::edit::{EncryptOptions, SaveMode, SaveOptions};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const USER: &str = "ZeroizeSentinelUser0123456789";
const OWNER: &str = "ZeroizeSentinelOwner987654321";

static WATCHING: AtomicBool = AtomicBool::new(false);
static FOUND: AtomicUsize = AtomicUsize::new(0);

struct Watch;

// SAFETY: every call is passed on to the system allocator unchanged; a block is only read
// (while it's still allocated) before it's freed.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if WATCHING.load(Ordering::Relaxed) {
            let block = unsafe { std::slice::from_raw_parts(p, l.size()) };
            if [USER, OWNER].iter().any(|s| block.windows(s.len()).any(|w| w == s.as_bytes())) {
                FOUND.fetch_add(1, Ordering::Relaxed);
            }
        }
        unsafe { System.dealloc(p, l) }
    }
}

#[global_allocator]
static A: Watch = Watch;

fn pdf() -> Vec<u8> {
    let objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>", "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>", "<< /Length 13 >>\nstream\n(secret text)\nendstream"];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(b"xref\n0 5\n0000000000 65535 f\r\n");
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
    out
}

#[test]
fn passwords_are_wiped_before_their_memory_is_freed() {
    let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(pdf())), None, None).unwrap();
    WATCHING.store(true, Ordering::SeqCst);
    let e = EncryptOptions { user_password: USER.into(), owner_password: OWNER.into(), print: true, print_high_quality: true, modify: true, copy: true, annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true };
    let o = SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() };
    let out = doc.to_bytes(&o).unwrap();
    drop(o);
    assert!(!out.is_empty());
    WATCHING.store(false, Ordering::SeqCst);
    assert_eq!(FOUND.load(Ordering::SeqCst), 0, "blocks freed with a password still in them");
}
