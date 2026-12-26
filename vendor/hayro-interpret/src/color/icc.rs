use super::{ToLuma, ToRgb};
use moxcms::{
    ColorProfile, DataColorSpace, InPlaceTransformExecutor, Layout, Transform8BitExecutor,
    TransformOptions,
};
use std::cell::Cell;
use std::fmt::{Debug, Formatter};
use std::sync::{Arc, Mutex, OnceLock, Weak};

thread_local! {
    static COLOR_WORKERS: Cell<usize> = const { Cell::new(1) };
}

/// Run `f` allowing large ICC image conversions on the calling thread to split
/// work across up to `workers` scoped threads. Defaults to 1 (single-threaded)
/// outside this scope so callers managing their own worker pool do not
/// oversubscribe.
pub fn with_color_workers<R>(workers: usize, f: impl FnOnce() -> R) -> R {
    struct Reset(usize);
    impl Drop for Reset {
        fn drop(&mut self) {
            COLOR_WORKERS.set(self.0);
        }
    }
    let _reset = Reset(COLOR_WORKERS.replace(workers.max(1)));
    f()
}

/// Minimum pixel count before splitting an ICC transform across scoped threads.
#[cfg(not(target_arch = "wasm32"))]
const PARALLEL_ICC_MIN_PIXELS: usize = 262_144;

struct ICCColorRepr {
    number_components: usize,
    is_srgb: bool,
    is_lab: bool,
    src_profile: Option<ColorProfile>,
    src_layout: Layout,
    transform_u8: OnceLock<Option<Arc<Transform8BitExecutor>>>,
    transform_in_place_u8: Option<Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>>,
    transform_in_place_luma_u8: Option<Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>>,
}

#[derive(Clone)]
pub(crate) struct ICCProfile(Arc<ICCColorRepr>);

impl Debug for ICCProfile {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "ICCColor {{..}}")
    }
}

/// Patched: profiles in use, by their bytes and component count, across every document and
/// thread. The interpreter's cache holds a colour space per ICC stream object on each rendering
/// thread, and a transform from a CMYK profile holds about 660 KB of tables: a document whose
/// every image embeds its own copy of the same profile (hundreds a page) built one per image per
/// thread, gigabytes after a dozen pages. Now each distinct profile is built once and shared; it
/// goes when the last cache holding it does.
static SHARED: Mutex<Vec<(u128, Weak<ICCColorRepr>)>> = Mutex::new(Vec::new());

impl ICCProfile {
    pub(super) fn new(profile: &[u8], number_components: usize) -> Option<Self> {
        let key = crate::util::hash128(&(profile, number_components));
        let shared = |list: &[(u128, Weak<ICCColorRepr>)]| {
            list.iter()
                .find(|(k, _)| *k == key)
                .and_then(|(_, w)| w.upgrade())
        };
        if let Some(repr) = shared(&SHARED.lock().unwrap_or_else(|e| e.into_inner())) {
            return Some(Self(repr));
        }

        let src_profile = ColorProfile::new_from_slice(profile).ok()?;

        const SRGB_MARKER: &[u8] = b"sRGB";

        let is_srgb = profile
            .get(52..56)
            .map(|device_model| device_model == SRGB_MARKER)
            .unwrap_or(false);
        let built = Self::new_from_src_profile(src_profile, is_srgb, number_components)?;

        // Another thread may have built the same profile meanwhile: keep the first.
        let mut list = SHARED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(repr) = shared(&list) {
            return Some(Self(repr));
        }
        list.retain(|(_, w)| w.strong_count() > 0);
        list.push((key, Arc::downgrade(&built.0)));
        Some(built)
    }

    pub(super) fn new_from_src_profile(
        src_profile: ColorProfile,
        is_srgb: bool,
        number_components: usize,
    ) -> Option<Self> {
        let is_lab = src_profile.color_space == DataColorSpace::Lab;
        let src_layout = match number_components {
            1 => Layout::Gray,
            3 => Layout::Rgb,
            4 => Layout::Rgba,
            _ => {
                return None;
            }
        };

        let dest_profile = ColorProfile::new_srgb();
        let transform_in_place_luma_u8 = if src_layout == Layout::Gray {
            let mut dest_luma_profile = ColorProfile::new_gray_with_gamma(1.0);
            dest_luma_profile.gray_trc = dest_profile.red_trc.clone();
            src_profile
                .create_in_place_transform_8bit(
                    src_layout,
                    &dest_luma_profile,
                    TransformOptions::default(),
                )
                .ok()
        } else {
            None
        };
        // `convert_in_place` is a no-op for sRGB profiles, so avoid building the
        // in-place transform when `is_srgb` is true; keep `src_profile` for the
        // lazy `transform_u8` path in case `convert` is called.
        let transform_in_place_u8 = if src_layout == Layout::Rgb && !is_srgb {
            src_profile
                .create_in_place_transform_8bit(
                    src_layout,
                    &dest_profile,
                    TransformOptions::default(),
                )
                .ok()
        } else {
            None
        };
        let (src_profile, transform_u8) = if transform_in_place_u8.is_some()
            || (src_layout == Layout::Rgb && is_srgb)
        {
            (Some(src_profile), OnceLock::new())
        } else {
            let transform_u8 = src_profile
                .create_transform_8bit(
                    src_layout,
                    &dest_profile,
                    Layout::Rgb,
                    TransformOptions::default(),
                )
                .ok()?;
            (None, OnceLock::from(Some(transform_u8)))
        };

        Some(Self(Arc::new(ICCColorRepr {
            number_components,
            is_srgb,
            is_lab,
            src_profile,
            src_layout,
            transform_u8,
            transform_in_place_u8,
            transform_in_place_luma_u8,
        })))
    }

    pub(super) fn number_components(&self) -> usize {
        self.0.number_components
    }

    pub(super) fn is_srgb(&self) -> bool {
        self.0.is_srgb
    }

    pub(super) fn is_lab(&self) -> bool {
        self.0.is_lab
    }

    fn transform_u8(&self) -> Option<&Arc<Transform8BitExecutor>> {
        self.0
            .transform_u8
            .get_or_init(|| {
                self.0
                    .src_profile
                    .as_ref()?
                    .create_transform_8bit(
                        self.0.src_layout,
                        &ColorProfile::new_srgb(),
                        Layout::Rgb,
                        TransformOptions::default(),
                    )
                    .ok()
            })
            .as_ref()
    }

    fn transform_in_place_u8(
        &self,
    ) -> Option<&Arc<dyn InPlaceTransformExecutor<u8> + Send + Sync>> {
        self.0.transform_in_place_u8.as_ref()
    }
}

impl ToRgb for ICCProfile {
    fn convert(&self, input: &[u8], output: &mut [u8]) -> Option<()> {
        let transform = self.transform_u8()?;
        #[cfg(not(target_arch = "wasm32"))]
        {
            let in_bpp = self.0.number_components;
            let workers = COLOR_WORKERS.get().min(8);
            if workers > 1
                && in_bpp > 0
                && input.len().is_multiple_of(in_bpp)
                && output.len().is_multiple_of(3)
            {
                let pixels = input.len() / in_bpp;
                if pixels == output.len() / 3 && pixels >= PARALLEL_ICC_MIN_PIXELS {
                    let threads = workers.min(pixels / (PARALLEL_ICC_MIN_PIXELS / 4)).max(1);
                    if threads > 1 {
                        let chunk_px = pixels.div_ceil(threads);
                        let ok = std::sync::atomic::AtomicBool::new(true);
                        let mut in_chunks = input.chunks(chunk_px * in_bpp);
                        let mut out_chunks = output.chunks_mut(chunk_px * 3);
                        let first = in_chunks.next().zip(out_chunks.next());
                        std::thread::scope(|s| {
                            for (src, dst) in in_chunks.zip(out_chunks) {
                                let ok = &ok;
                                s.spawn(move || {
                                    if transform.transform(src, dst).is_err() {
                                        ok.store(false, std::sync::atomic::Ordering::Relaxed);
                                    }
                                });
                            }
                            if let Some((src, dst)) = first
                                && transform.transform(src, dst).is_err()
                            {
                                ok.store(false, std::sync::atomic::Ordering::Relaxed);
                            }
                        });
                        return ok.load(std::sync::atomic::Ordering::Relaxed).then_some(());
                    }
                }
            }
        }
        transform.transform(input, output).ok()?;

        Some(())
    }

    fn convert_in_place(&self, input: &mut [u8]) -> Option<()> {
        if !self.is_srgb() {
            let transform = self.transform_in_place_u8()?;
            #[cfg(not(target_arch = "wasm32"))]
            {
                let bpp = self.0.number_components;
                let workers = COLOR_WORKERS.get().min(8);
                if workers > 1 && bpp > 0 && input.len().is_multiple_of(bpp) {
                    let pixels = input.len() / bpp;
                    if pixels >= PARALLEL_ICC_MIN_PIXELS {
                        let threads = workers.min(pixels / (PARALLEL_ICC_MIN_PIXELS / 4)).max(1);
                        if threads > 1 {
                            let chunk_px = pixels.div_ceil(threads);
                            let ok = std::sync::atomic::AtomicBool::new(true);
                            let mut chunks = input.chunks_mut(chunk_px * bpp);
                            let first = chunks.next();
                            std::thread::scope(|s| {
                                for buf in chunks {
                                    let ok = &ok;
                                    s.spawn(move || {
                                        if transform.transform(buf).is_err() {
                                            ok.store(false, std::sync::atomic::Ordering::Relaxed);
                                        }
                                    });
                                }
                                if let Some(buf) = first
                                    && transform.transform(buf).is_err()
                                {
                                    ok.store(false, std::sync::atomic::Ordering::Relaxed);
                                }
                            });
                            return ok.load(std::sync::atomic::Ordering::Relaxed).then_some(());
                        }
                    }
                }
            }
            transform.transform(input).ok()?;
        }

        Some(())
    }
}

impl ToLuma for ICCProfile {
    fn to_luma(&self, input: &mut [u8]) -> Option<()> {
        if self.number_components() != 1 {
            return None;
        }

        self.0
            .transform_in_place_luma_u8
            .as_ref()?
            .transform(input)
            .ok()?;

        Some(())
    }
}
