//! M-4 (security audit): passwords given for encrypting, and every copy made of them on
//! the way to the keys, are wiped before their memory is freed. The `Watch` allocator is
//! installed on the `it` test binary; when `WATCHING` is false it forwards straight to `System`
//! with a single atomic load, and while `WATCHING` is true it scans freed blocks for the two
//! unique sentinel passwords below.

use reader_ops::edit::{EncryptOptions, SaveMode, SaveOptions};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

const USER: &str = "ZeroizeSentinelUser0123456789";
const OWNER: &str = "ZeroizeSentinelOwner987654321";

static WATCHING: AtomicBool = AtomicBool::new(false);
static FOUND: AtomicUsize = AtomicUsize::new(0);

struct Watch;

// SAFETY: `p` must be valid for reads of `len` bytes for the duration of the call.
#[allow(unsafe_code)]
unsafe fn scan_block(p: *const u8, len: usize) {
    if len < USER.len().min(OWNER.len()) {
        return;
    }
    let block = unsafe { std::slice::from_raw_parts(p, len) };
    if [USER, OWNER].iter().any(|s| block.windows(s.len()).any(|w| w == s.as_bytes())) {
        FOUND.fetch_add(1, Ordering::Relaxed);
    }
}

// SAFETY: every call is passed on to the system allocator; when watching, a block is only read
// while it is still allocated, before it is freed or reallocated.
#[allow(unsafe_code)]
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { System.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        unsafe { System.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if WATCHING.load(Ordering::Relaxed) {
            // SAFETY: `p` is still allocated for `l.size()` bytes until `System.dealloc` below.
            unsafe { scan_block(p, l.size()) };
        }
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new_size: usize) -> *mut u8 {
        if !WATCHING.load(Ordering::Relaxed) {
            return unsafe { System.realloc(p, l, new_size) };
        }
        // When watching, allocate fresh + copy + dealloc so any old buffer that held a password
        // is scanned on dealloc rather than silently moved or shrunk in place by System::realloc.
        let new_layout = match Layout::from_size_align(new_size, l.align()) {
            Ok(layout) => layout,
            Err(_) => return std::ptr::null_mut(),
        };
        let new_ptr = unsafe { self.alloc(new_layout) };
        if !new_ptr.is_null() {
            unsafe {
                std::ptr::copy_nonoverlapping(p, new_ptr, l.size().min(new_size));
                self.dealloc(p, l);
            }
        }
        new_ptr
    }
}

#[global_allocator]
static A: Watch = Watch;

struct WatchingGuard;
impl Drop for WatchingGuard {
    fn drop(&mut self) {
        WATCHING.store(false, Ordering::SeqCst);
    }
}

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
    FOUND.store(0, Ordering::SeqCst);
    WATCHING.store(true, Ordering::SeqCst);
    let _guard = WatchingGuard;
    let e = EncryptOptions { user_password: USER.into(), owner_password: OWNER.into(), print: true, print_high_quality: true, modify: true, copy: true, annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true };
    let o = SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() };
    let out = doc.to_bytes(&o).unwrap();
    drop(o);
    assert!(!out.is_empty());
    drop(_guard);
    assert_eq!(FOUND.load(Ordering::SeqCst), 0, "blocks freed with a password still in them");
}
