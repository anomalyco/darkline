//! CPU readback of an `Rgba8Unorm` ink texture.

use std::sync::{Arc, Mutex};

/// The completion callback, stored in a mutex so the map callback can satisfy Vulkan's
/// `Send + Sync` bound and so whichever path delivers first consumes it exactly once.
type Done = Box<dyn FnOnce(Option<Vec<u8>>) + Send + 'static>;

fn take_done(slot: &Mutex<Option<Done>>) -> Option<Done> {
    slot.lock().unwrap_or_else(|e| e.into_inner()).take()
}

fn deliver(slot: &Mutex<Option<Done>>, pixels: Option<Vec<u8>>) {
    if let Some(done) = take_done(slot) {
        done(pixels);
    }
}

#[derive(Clone, Copy)]
struct Layout {
    row_bytes: usize,
    bytes_per_row: u32,
    height: usize,
    packed_len: usize,
    buffer_size: u64,
}

impl Layout {
    fn new(width: u32, height: u32, max_buffer_size: u64) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let row_bytes = width.checked_mul(4)?;
        let bytes_per_row = row_bytes.checked_add(align - 1)? / align * align;
        let buffer_size = u64::from(bytes_per_row).checked_mul(u64::from(height))?;
        let row_bytes = usize::try_from(row_bytes).ok()?;
        let height = usize::try_from(height).ok()?;
        let packed_len = row_bytes.checked_mul(height)?;
        if buffer_size > max_buffer_size || usize::try_from(buffer_size).is_err() {
            return None;
        }
        Some(Self {
            row_bytes,
            bytes_per_row,
            height,
            packed_len,
            buffer_size,
        })
    }
}

/// Copy `texture` to packed, straight RGBA8 bytes in a submission of its own and pass them to
/// `done` once: `None` when the texture is not a copyable `Rgba8Unorm` target, the buffer
/// cannot map, or the device is lost. Native polls on a dedicated worker; the browser
/// resolves it through the event loop, so `done` may run before or after this returns.
pub fn capture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    texture: &wgpu::Texture,
    done: impl FnOnce(Option<Vec<u8>>) + Send + 'static,
) {
    if device.is_lost()
        || texture.format() != wgpu::TextureFormat::Rgba8Unorm
        || !texture.usage().contains(wgpu::TextureUsages::COPY_SRC)
    {
        done(None);
        return;
    }
    let size = texture.size();
    let Some(layout) = Layout::new(size.width, size.height, device.limits().max_buffer_size) else {
        done(None);
        return;
    };
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ink readback"),
        size: layout.buffer_size,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let done: Done = Box::new(done);
    let slot = Arc::new(Mutex::new(Some(done)));
    let map_slot = Arc::clone(&slot);
    let map_buffer = buffer.clone();
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
        label: Some("ink readback"),
    });
    encoder.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(layout.bytes_per_row),
                rows_per_image: Some(size.height),
            },
        },
        wgpu::Extent3d {
            width: size.width,
            height: size.height,
            depth_or_array_layers: 1,
        },
    );
    encoder.map_buffer_on_submit(&buffer, wgpu::MapMode::Read, .., move |res| {
        let pixels = res.ok().and_then(|()| {
            let pixels = match map_buffer.slice(..).get_mapped_range() {
                Ok(view) => {
                    let mut pixels = Vec::with_capacity(layout.packed_len);
                    for row in view
                        .chunks_exact(layout.bytes_per_row as usize)
                        .take(layout.height)
                    {
                        pixels.extend_from_slice(&row[..layout.row_bytes]);
                    }
                    (pixels.len() == layout.packed_len).then_some(pixels)
                }
                Err(_) => None,
            };
            map_buffer.unmap();
            pixels
        });
        deliver(&map_slot, pixels);
    });
    queue.submit(Some(encoder.finish()));
    #[cfg(not(target_arch = "wasm32"))]
    {
        // A lost device must not hold the compositor or leave a late callback
        // attached to another dialog. The bounded waiter owns its device reference.
        let gpu = device.clone();
        let pending = Arc::clone(&slot);
        if std::thread::Builder::new()
            .name("signature-export".into())
            .spawn(move || {
                let _ = wgpu::health::poll(
                    &gpu,
                    wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: Some(std::time::Duration::from_secs(2)),
                    },
                );
                deliver(&pending, None);
            })
            .is_err()
        {
            deliver(&slot, None);
        }
    }
}
