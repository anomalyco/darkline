//! Unified physical-core thread pool, 64-byte aligned buffers, and reusable per-thread scratch.
//! On `wasm32`, `EnginePool` runs synchronously on the calling thread.

use std::alloc::{self, Layout};
use std::ptr::NonNull;

// ---------- 64-byte aligned f32 buffer ----------

/// Owned 64-byte-aligned `f32` buffer using `alloc_zeroed` so large fresh tensors stay demand-paged.
pub(super) struct AlignedBuf { ptr: NonNull<f32>, len: usize, cap: usize }
unsafe impl Send for AlignedBuf {}
unsafe impl Sync for AlignedBuf {}
impl Default for AlignedBuf { fn default() -> Self { Self::new() } }

impl AlignedBuf {
    pub fn new() -> Self { Self { ptr: NonNull::dangling(), len: 0, cap: 0 } }
    #[inline(never)] pub fn zeroed(len: usize) -> Self { let mut b = Self::new(); b.ensure_len(len); b }
    #[inline(never)] pub fn from_slice(src: &[f32]) -> Self { let mut b = Self::new(); b.acquire(src.len()).copy_from_slice(src); b }
    #[inline(never)] pub fn from_opt_slice(src: Option<&[f32]>, n: usize) -> Self { src.map_or_else(|| Self::zeroed(n), Self::from_slice) }

    /// Ensure capacity for `len` floats and set active length (contents are not preserved on growth).
    #[inline] pub fn ensure_len(&mut self, len: usize) { if len > self.cap { self.grow(len); } self.len = len; }
    /// Ensure capacity for `len` floats and return the active mutable slice.
    #[inline] pub fn acquire(&mut self, len: usize) -> &mut [f32] { self.ensure_len(len); self.as_mut_slice() }

    #[cold] #[inline(never)]
    fn grow(&mut self, len: usize) {
        // Round allocation to 64 B so tail loads stay in-page without 2x RSS bloat.
        let bytes = len.checked_mul(size_of::<f32>()).expect("AlignedBuf size overflow");
        let layout = Layout::from_size_align(bytes.max(64), 64).expect("AlignedBuf layout").pad_to_align();
        let ptr = NonNull::new(unsafe { alloc::alloc_zeroed(layout) as *mut f32 }).unwrap_or_else(|| alloc::handle_alloc_error(layout));
        *self = Self { ptr, len, cap: layout.size() / size_of::<f32>() };
    }

    #[inline(never)] pub fn shrink_if_gt(&mut self, max_floats: usize) { if self.cap > max_floats { *self = Self::new(); } }
    #[inline] pub fn as_ptr(&self) -> *const f32 { self.ptr.as_ptr() }
    #[inline] pub fn as_mut_ptr(&mut self) -> *mut f32 { self.ptr.as_ptr() }
    #[inline] pub fn as_slice(&self) -> &[f32] { unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.len) } }
    #[inline] pub fn as_mut_slice(&mut self) -> &mut [f32] { unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) } }
}

impl Drop for AlignedBuf {
    #[inline(never)]
    fn drop(&mut self) {
        // SAFETY: `cap` was allocated by `grow` with `pad_to_align` at 64-byte alignment.
        if self.cap > 0 { unsafe { alloc::dealloc(self.ptr.as_ptr() as *mut u8, Layout::from_size_align_unchecked(self.cap * size_of::<f32>(), 64)) }; }
    }
}

// ---------- Physical core count ----------

#[inline(never)]
pub(crate) fn physical_cores() -> usize {
    #[cfg(target_arch = "wasm32")] { 1 }
    // Cap mobile big.LITTLE SoCs at 2 threads to avoid E-core stragglers and thermal throttling.
    #[cfg(any(target_os = "android", target_os = "ios"))] { 2 }
    #[cfg(not(any(target_arch = "wasm32", target_os = "android", target_os = "ios")))]
    {
        let avail = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        #[cfg(target_os = "linux")]
        if let Some(n) = linux_physical_cores() { return n.min(avail).clamp(1, 16); }
        #[cfg(target_os = "macos")]
        if let Some(n) = macos_physical_cores() { return n.min(avail).clamp(1, 16); }
        #[cfg(windows)]
        if let Some(n) = windows_physical_cores() { return n.min(avail).clamp(1, 16); }
        avail.clamp(1, 16)
    }
}

#[cfg(all(target_os = "linux", not(target_os = "android")))]
fn linux_physical_cores() -> Option<usize> {
    let mut cores = Vec::new();
    for e in std::fs::read_dir("/sys/devices/system/cpu").ok()?.flatten() {
        if e.file_name().to_str().and_then(|s| s.strip_prefix("cpu")).is_none_or(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit())) { continue; }
        let id = |f| std::fs::read_to_string(e.path().join("topology").join(f)).ok()?.trim().parse::<u32>().ok();
        // Offline CPUs omit `topology/{physical_package_id,core_id}`; skip them instead of aborting.
        let (Some(pkg), Some(core)) = (id("physical_package_id"), id("core_id")) else { continue; };
        let pair = (pkg, core);
        if !cores.contains(&pair) { cores.push(pair); }
    }
    (!cores.is_empty()).then_some(cores.len())
}

#[cfg(target_os = "macos")]
fn sysctl_usize(name: &std::ffi::CStr) -> Option<usize> {
    use std::ffi::{c_int, c_void};
    unsafe extern "C" {
        fn sysctlbyname(name: *const std::ffi::c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> c_int;
    }
    let (mut value, mut size): (c_int, usize) = (0, size_of::<c_int>());
    // SAFETY: `name` is NUL-terminated; `value` is writable for `size` bytes.
    let rc = unsafe { sysctlbyname(name.as_ptr(), std::ptr::from_mut(&mut value).cast(), &mut size, std::ptr::null_mut(), 0) };
    (rc == 0 && size == size_of::<c_int>() && value > 0).then_some(value as usize)
}

#[cfg(target_os = "macos")]
fn macos_physical_cores() -> Option<usize> {
    // Prefer performance cores on heterogeneous Apple Silicon so efficient cores do not stall
    // parallel layer barriers; fall back to total physical cores on Intel Macs and VMs.
    sysctl_usize(c"hw.perflevel0.physicalcpu").or_else(|| sysctl_usize(c"hw.physicalcpu"))
}

#[cfg(windows)]
fn windows_physical_cores() -> Option<usize> {
    const RELATION_PROCESSOR_CORE: u32 = 0;
    const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetLogicalProcessorInformationEx(relationship: u32, buffer: *mut u8, returned_length: *mut u32) -> i32;
        fn GetLastError() -> u32;
    }
    let mut len: u32 = 0;
    // SAFETY: null buffer with `len = 0` queries the required byte length.
    if unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, std::ptr::null_mut(), &mut len) } != 0
        || unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER
        || len == 0
        || len > 16 * 1024 * 1024
    {
        return None;
    }
    let mut buf = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
    let mut out_len = (buf.len() * size_of::<u64>()) as u32;
    // SAFETY: `buf` is 8-byte aligned and writable for `out_len` bytes.
    if unsafe { GetLogicalProcessorInformationEx(RELATION_PROCESSOR_CORE, buf.as_mut_ptr().cast(), &mut out_len) } == 0 {
        return None;
    }
    let byte_len = (out_len as usize).min(buf.len() * size_of::<u64>());
    // SAFETY: `buf` is initialized `u64` memory of at least `byte_len` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), byte_len) };
    let (mut off, mut cores) = (0usize, 0usize);
    while off + 8 <= bytes.len() {
        let rel = u32::from_ne_bytes(bytes[off..off + 4].try_into().ok()?);
        let sz = u32::from_ne_bytes(bytes[off + 4..off + 8].try_into().ok()?) as usize;
        if sz < 8 || sz > bytes.len() - off { return None; }
        if rel == RELATION_PROCESSOR_CORE { cores += 1; }
        off += sz;
    }
    (cores > 0).then_some(cores)
}

// ---------- EnginePool (Lock-Free Dekker Fast Path) ----------

#[cfg(not(target_arch = "wasm32"))]
mod imp {
    use std::cell::Cell;
    use std::sync::atomic::{fence, AtomicBool, AtomicPtr, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, LockResult, Mutex};
    use std::thread::JoinHandle;

    /// ~40 us spin window so consecutive CNN layers wake/complete in ~0.2 us with zero syscalls,
    /// while stragglers or idle gaps park cleanly on condvars instead of burning CPU.
    const SPIN_ITERS: usize = 4000;

    thread_local! {
        static IN_POOL: Cell<bool> = const { Cell::new(false) };
    }
    #[inline] fn unpoison<T>(r: LockResult<T>) -> T { r.unwrap_or_else(|e| e.into_inner()) }

    /// Dekker spin-then-sleep gate shared by worker wakeups and Thread-0 job completion.
    #[derive(Default)]
    struct ParkGate {
        parked: AtomicBool,
        lock: Mutex<()>,
        cv: Condvar,
    }

    impl ParkGate {
        #[inline]
        fn wait<T>(&self, mut ready: impl FnMut() -> Option<T>) -> T {
            if let Some(v) = ready() { return v; }
            for _ in 0..SPIN_ITERS {
                std::hint::spin_loop();
                if let Some(v) = ready() { return v; }
            }
            self.wait_cold(ready)
        }

        #[cold] #[inline(never)]
        fn wait_cold<T>(&self, mut ready: impl FnMut() -> Option<T>) -> T {
            self.parked.store(true, Ordering::Relaxed);
            // Dekker fence paired with `wake_slots` (`fence(SeqCst)`) or final worker's
            // `active_workers.fetch_sub(1, SeqCst)` + `parked.load(SeqCst)`.
            fence(Ordering::SeqCst);
            let res = ready().unwrap_or_else(|| {
                let mut g = unpoison(self.lock.lock());
                loop {
                    if let Some(v) = ready() { break v; }
                    g = unpoison(self.cv.wait(g));
                }
            });
            self.parked.store(false, Ordering::Relaxed);
            res
        }

        #[inline] fn wake(&self) { if self.parked.load(Ordering::SeqCst) { self.wake_cold(); } }
        #[cold] #[inline(never)] fn wake_cold(&self) { let _g = unpoison(self.lock.lock()); self.cv.notify_one(); }
    }

    struct Job {
        func: fn(*const (), usize, usize),
        data: *const (),
        next_task: AtomicUsize,
        num_tasks: usize,
        panic: Mutex<Option<Box<dyn std::any::Any + Send>>>,
    }

    #[repr(align(64))]
    #[derive(Default)]
    struct WorkerSlot {
        epoch: AtomicUsize,
        gate: ParkGate,
    }

    struct SharedPool {
        slots: Box<[WorkerSlot]>,
        /// Lives on the heap-allocated `SharedPool` (outliving every worker) so the final worker's
        /// `SeqCst` decrement never holds a live reference into the caller's stack-allocated `Job`.
        active_workers: AtomicUsize,
        done: ParkGate,
        job: AtomicPtr<Job>,
    }

    pub(crate) struct EnginePool {
        shared: Arc<SharedPool>,
        dispatch_lock: Mutex<()>,
        workers: Vec<JoinHandle<()>>,
    }

    impl EnginePool {
        #[inline(never)]
        pub fn new(threads: usize) -> Self {
            let max_workers = threads.clamp(1, 64) - 1;
            let shared = Arc::new(SharedPool {
                slots: (0..max_workers).map(|_| WorkerSlot::default()).collect(),
                active_workers: AtomicUsize::new(0),
                done: ParkGate::default(),
                job: AtomicPtr::new(std::ptr::null_mut()),
            });
            let mut workers = Vec::with_capacity(max_workers);
            for slot_idx in 0..max_workers {
                let s = shared.clone();
                let Ok(w) = std::thread::Builder::new().spawn(move || worker_loop(slot_idx, &s)) else { break };
                workers.push(w);
            }
            Self { shared, dispatch_lock: Mutex::new(()), workers }
        }
        #[inline] pub fn num_threads(&self) -> usize { self.workers.len() + 1 }
    }

    /// Advance `slots`' epochs and Dekker-wake only parked workers (zero syscalls for spinning ones).
    #[inline]
    fn wake_slots(slots: &[WorkerSlot]) {
        for slot in slots {
            let next = slot.epoch.load(Ordering::Relaxed).wrapping_add(1);
            slot.epoch.store(next, Ordering::Release);
        }
        fence(Ordering::SeqCst);
        for slot in slots { slot.gate.wake(); }
    }

    // Type-erased core avoids monomorphizing mutex/condvar/spin/panic/fallback loops per closure.
    #[inline(never)]
    pub(super) fn par_dispatch(
        pool: Option<&EnginePool>, tasks: usize, blocking: bool,
        func: fn(*const (), usize, usize), data: *const (),
    ) {
        // Each participant makes one final claim past the end, including on cancellation.
        if let Some(p) = pool
            && tasks > 1 && p.num_threads() > 1 && tasks <= usize::MAX - p.num_threads() && !IN_POOL.with(Cell::get)
            && let Some(guard) = if blocking { Some(unpoison(p.dispatch_lock.lock())) } else { p.dispatch_lock.try_lock().ok() }
        {
            IN_POOL.with(|c| c.set(true));
            let n_wake = (tasks - 1).min(p.workers.len());
            let job = Job { func, data, next_task: AtomicUsize::new(0), num_tasks: tasks, panic: Mutex::new(None) };
            p.shared.active_workers.store(n_wake, Ordering::Relaxed);
            p.shared.job.store(std::ptr::from_ref(&job).cast_mut(), Ordering::Release);
            // Wake only workers `0..n_wake`; idle workers stay parked with zero syscalls.
            wake_slots(&p.shared.slots[..n_wake]);
            run_tasks(0, &job);
            p.shared.done.wait(|| (p.shared.active_workers.load(Ordering::Acquire) == 0).then_some(()));
            p.shared.job.store(std::ptr::null_mut(), Ordering::Release);
            IN_POOL.with(|c| c.set(false));
            drop(guard);
            if let Some(payload) = unpoison(job.panic.into_inner()) { std::panic::resume_unwind(payload); }
            return;
        }
        for i in 0..tasks { func(data, 0, i); }
    }

    fn run_tasks(tid: usize, job: &Job) {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| loop {
            let task = job.next_task.fetch_add(1, Ordering::Relaxed);
            if task >= job.num_tasks { break; }
            (job.func)(job.data, tid, task);
        })) {
            job.next_task.store(job.num_tasks, Ordering::Relaxed);
            let mut first = unpoison(job.panic.lock());
            if first.is_none() { *first = Some(payload); } else { std::mem::forget(payload); }
        }
    }

    fn worker_loop(slot_idx: usize, shared: &SharedPool) {
        IN_POOL.with(|c| c.set(true));
        let (tid, slot, mut seen) = (slot_idx + 1, &shared.slots[slot_idx], 0usize);
        loop {
            seen = slot.gate.wait(|| {
                let cur = slot.epoch.load(Ordering::Acquire);
                (cur != seen).then_some(cur)
            });
            let ptr = shared.job.load(Ordering::Acquire);
            if ptr.is_null() { break; }
            run_tasks(tid, unsafe { &*ptr });
            // `&Job` is dead before signaling completion on heap-owned `shared.active_workers`.
            if shared.active_workers.fetch_sub(1, Ordering::SeqCst) == 1 {
                shared.done.wake();
            }
        }
    }

    impl Drop for EnginePool {
        #[inline(never)]
        fn drop(&mut self) {
            // `job` is null outside `par_dispatch`; advancing epochs with null `job` signals shutdown.
            wake_slots(&self.shared.slots[..self.workers.len()]);
            for h in self.workers.drain(..) { let _ = h.join(); }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))] pub(crate) use imp::EnginePool;
#[cfg(target_arch = "wasm32")] pub(crate) struct EnginePool;
#[cfg(target_arch = "wasm32")] impl EnginePool { pub fn new(_: usize) -> Self { Self } #[inline] pub fn num_threads(&self) -> usize { 1 } }

#[inline]
fn dispatch_fn<F: Fn(usize, usize) + Sync>(pool: Option<&EnginePool>, tasks: usize, blocking: bool, f: F) {
    #[cfg(target_arch = "wasm32")] { let _ = (pool, blocking); for i in 0..tasks { f(0, i); } }
    #[cfg(not(target_arch = "wasm32"))] {
        fn call<F: Fn(usize, usize) + Sync>(d: *const (), tid: usize, t: usize) { unsafe { (&*(d as *const F))(tid, t) }; }
        imp::par_dispatch(pool, tasks, blocking, call::<F>, std::ptr::from_ref(&f).cast());
    }
}

struct SyncPtr<S>(*mut S);
unsafe impl<S: Send> Sync for SyncPtr<S> {}
impl<S> SyncPtr<S> { #[inline] fn ptr(&self) -> *mut S { self.0 } }

#[inline]
fn dispatch_with<S: Send, F: Fn(&mut S, usize) + Sync>(pool: Option<&EnginePool>, scratch: &mut [S], tasks: usize, blocking: bool, f: F) {
    if tasks == 0 { return; }
    assert!(scratch.len() >= pool.map_or(1, EnginePool::num_threads));
    let base = SyncPtr(scratch.as_mut_ptr());
    dispatch_fn(pool, tasks, blocking, move |tid, t| {
        // SAFETY: `tid < num_threads <= scratch.len()`, and each thread has a unique `tid`.
        f(unsafe { &mut *base.ptr().add(tid) }, t);
    });
}

impl EnginePool {
    #[inline] pub fn par_for<F: Fn(usize, usize) + Sync>(&self, tasks: usize, f: F) { dispatch_fn(Some(self), tasks, true, f); }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] pub fn try_par_for<F: Fn(usize, usize) + Sync>(&self, tasks: usize, f: F) { dispatch_fn(Some(self), tasks, false, f); }
    #[inline] pub fn par_for_with<S: Send, F: Fn(&mut S, usize) + Sync>(&self, scratch: &mut [S], tasks: usize, f: F) { dispatch_with(Some(self), scratch, tasks, true, f); }
    #[cfg(not(target_arch = "wasm32"))]
    #[inline] pub fn try_par_for_with<S: Send, F: Fn(&mut S, usize) + Sync>(&self, scratch: &mut [S], tasks: usize, f: F) { dispatch_with(Some(self), scratch, tasks, false, f); }
}

#[inline] pub(crate) fn par_or_single<F: Fn(usize, usize) + Sync>(pool: Option<&EnginePool>, tasks: usize, f: F) { dispatch_fn(pool, tasks, true, f); }
#[inline] pub(super) fn par_or_single_with<S: Send, F: Fn(&mut S, usize) + Sync>(pool: Option<&EnginePool>, scratch: &mut [S], tasks: usize, f: F) { dispatch_with(pool, scratch, tasks, true, f); }

// ---------- Shared Per-Thread Scratch ----------

pub(super) fn ensure_vec<T: Default>(v: &mut Vec<T>, n: usize) { if v.len() < n { v.resize_with(n, T::default); } }

#[derive(Default)]
pub(super) struct ThreadScratch {
    pub buf_a: AlignedBuf, pub buf_b: AlignedBuf, pub buf_c: AlignedBuf, pub buf_d: AlignedBuf,
    pub gap: Vec<f32>, pub row_sum: Vec<[u32; 4]>,
}

impl ThreadScratch {
    #[inline(never)]
    pub fn trim(&mut self, max_cap: usize) {
        for b in [&mut self.buf_a, &mut self.buf_b, &mut self.buf_c, &mut self.buf_d] { b.shrink_if_gt(max_cap); }
        if self.row_sum.capacity() > 8192 { self.row_sum = Vec::new(); }
    }
}
