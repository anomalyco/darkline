//! Resource limits, monotonic allocation accounting, and cooperative cancellation.

use crate::error::{Error, Result};

/// Hard resource bounds for parsing, decoding, and laying out untrusted EPUB archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub max_input_bytes: u64,
    pub max_zip_entries: usize,
    pub max_entry_bytes: u64,
    pub max_xhtml_bytes: u64,
    pub max_total_inflated_bytes: u64,
    pub max_inflate_ratio: u64,
    pub max_xml_nodes: u32,
    pub max_xml_depth: usize,
    pub max_attrs_per_element: usize,
    pub max_selector_depth: usize,
    pub max_style_rules: usize,
    pub max_style_bytes: u64,
    pub max_list_depth: usize,
    pub max_table_depth: usize,
    pub max_table_cells: usize,
    pub max_spine_items: usize,
    pub max_pages: usize,
    pub max_pages_per_chapter: usize,
    pub max_image_dim: u32,
    pub max_image_pixels: u64,
    pub max_font_bytes: u64,
    pub max_total_font_bytes: u64,
    pub max_font_tables: usize,
    pub max_chapter_cache_bytes: usize,
    pub max_image_cache_bytes: usize,
    pub max_ops: u64,
}

impl Limits {
    /// Bounds for desktop, CLI, and server hosts.
    pub const DESKTOP: Self = Self {
        max_input_bytes: 512 * 1024 * 1024,
        max_zip_entries: 65_536,
        max_entry_bytes: 32 * 1024 * 1024,
        max_xhtml_bytes: 16 * 1024 * 1024,
        max_total_inflated_bytes: 512 * 1024 * 1024,
        max_inflate_ratio: 256,
        max_xml_nodes: 500_000,
        max_xml_depth: 64,
        max_attrs_per_element: 256,
        max_selector_depth: 8,
        max_style_rules: 16_384,
        max_style_bytes: 4 * 1024 * 1024,
        max_list_depth: 16,
        max_table_depth: 4,
        max_table_cells: 16_384,
        max_spine_items: 10_000,
        max_pages: 100_000,
        max_pages_per_chapter: 20_000,
        max_image_dim: 16_384,
        max_image_pixels: 64_000_000,
        max_font_bytes: 32 * 1024 * 1024,
        max_total_font_bytes: 128 * 1024 * 1024,
        max_font_tables: 4_096,
        max_chapter_cache_bytes: 16 * 1024 * 1024,
        max_image_cache_bytes: 24 * 1024 * 1024,
        max_ops: 500_000_000,
    };

    /// Tighter bounds for mobile and browser (`wasm32`) hosts.
    pub const MOBILE: Self = Self {
        max_input_bytes: 128 * 1024 * 1024,
        max_zip_entries: 16_384,
        max_entry_bytes: 8 * 1024 * 1024,
        max_xhtml_bytes: 8 * 1024 * 1024,
        max_total_inflated_bytes: 128 * 1024 * 1024,
        max_inflate_ratio: 256,
        max_xml_nodes: 200_000,
        max_xml_depth: 48,
        max_attrs_per_element: 256,
        max_selector_depth: 8,
        max_style_rules: 8_192,
        max_style_bytes: 2 * 1024 * 1024,
        max_list_depth: 16,
        max_table_depth: 4,
        max_table_cells: 8_192,
        max_spine_items: 5_000,
        max_pages: 50_000,
        max_pages_per_chapter: 10_000,
        max_image_dim: 8_192,
        max_image_pixels: 16_000_000,
        max_font_bytes: 16 * 1024 * 1024,
        max_total_font_bytes: 48 * 1024 * 1024,
        max_font_tables: 2_048,
        max_chapter_cache_bytes: 8 * 1024 * 1024,
        max_image_cache_bytes: 12 * 1024 * 1024,
        max_ops: 200_000_000,
    };

    /// Small bounds for fast exhaustion and adversarial testing.
    pub const TEST: Self = Self {
        max_input_bytes: 4 * 1024 * 1024,
        max_zip_entries: 256,
        max_entry_bytes: 512 * 1024,
        max_xhtml_bytes: 256 * 1024,
        max_total_inflated_bytes: 2 * 1024 * 1024,
        max_inflate_ratio: 64,
        max_xml_nodes: 8_192,
        max_xml_depth: 32,
        max_attrs_per_element: 64,
        max_selector_depth: 8,
        max_style_rules: 512,
        max_style_bytes: 128 * 1024,
        max_list_depth: 8,
        max_table_depth: 3,
        max_table_cells: 512,
        max_spine_items: 128,
        max_pages: 1_000,
        max_pages_per_chapter: 256,
        max_image_dim: 2_048,
        max_image_pixels: 1_000_000,
        max_font_bytes: 1024 * 1024,
        max_total_font_bytes: 2 * 1024 * 1024,
        max_font_tables: 128,
        max_chapter_cache_bytes: 2 * 1024 * 1024,
        max_image_cache_bytes: 2 * 1024 * 1024,
        max_ops: 2_000_000,
    };

    /// Platform-appropriate default bounds.
    pub const fn for_target() -> Self {
        if cfg!(any(target_os = "ios", target_os = "android", target_arch = "wasm32")) {
            Self::MOBILE
        } else {
            Self::DESKTOP
        }
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::for_target()
    }
}

/// Optional cooperative cancellation callback (returns `true` to abort).
pub type CancelFn<'a> = &'a (dyn Fn() -> bool + Sync);

/// Per-operation byte and step tracker.
pub struct Budget<'a> {
    limits: Limits,
    used: u64,
    cap: u64,
    ops: u64,
    cancel: Option<CancelFn<'a>>,
}

impl<'a> Budget<'a> {
    pub fn new(limits: &Limits, cancel: Option<CancelFn<'a>>) -> Self {
        Self { limits: *limits, used: 0, cap: limits.max_total_inflated_bytes, ops: 0, cancel }
    }

    pub fn with_cap(limits: &Limits, cap: u64, cancel: Option<CancelFn<'a>>) -> Self {
        Self { limits: *limits, used: 0, cap, ops: 0, cancel }
    }

    pub fn limits(&self) -> &Limits {
        &self.limits
    }

    pub fn used(&self) -> u64 {
        self.used
    }

    pub fn ops(&self) -> u64 {
        self.ops
    }

    pub fn cancel_fn(&self) -> Option<CancelFn<'a>> {
        self.cancel
    }

    pub fn charge_bytes(&mut self, bytes: u64) -> Result<()> {
        let next = self.used.checked_add(bytes).ok_or_else(|| Error::limit("byte budget overflow"))?;
        if next > self.cap {
            return Err(Error::limit(format!("byte budget exceeded ({next} > {})", self.cap)));
        }
        self.used = next;
        Ok(())
    }

    pub fn try_vec<T>(&mut self, len: usize, max_len: usize) -> Result<Vec<T>> {
        if len > max_len {
            return Err(Error::limit(format!("allocation count {len} exceeds {max_len}")));
        }
        let bytes = (len as u64)
            .checked_mul(std::mem::size_of::<T>() as u64)
            .ok_or_else(|| Error::limit("allocation size overflow"))?;
        self.charge_bytes(bytes)?;
        let mut v = Vec::new();
        v.try_reserve_exact(len).map_err(|_| Error::limit("out of memory reserving buffer"))?;
        Ok(v)
    }

    #[inline]
    pub fn tick_op(&mut self) -> Result<()> {
        self.ops = self.ops.saturating_add(1);
        if self.ops > self.limits.max_ops {
            return Err(Error::limit("operation budget exceeded"));
        }
        if self.ops & 0x3FF == 0 {
            self.check_cancel()?;
        }
        Ok(())
    }

    pub fn tick_ops(&mut self, n: u64) -> Result<()> {
        self.ops = self.ops.saturating_add(n);
        if self.ops > self.limits.max_ops {
            return Err(Error::limit("operation budget exceeded"));
        }
        self.check_cancel()
    }

    #[inline]
    pub fn check_cancel(&self) -> Result<()> {
        if let Some(f) = self.cancel
            && f()
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }
}
