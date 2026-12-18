//! Native GPU offscreen dispatch for the fixed 896x320 plugin ink surface.
//!
//! The plugin's WGSL is reduced to four linear coefficients before it reaches this module; the
//! fixed compute kernel is validated by naga at startup and compiled once. Any failure or device
//! loss makes `shade` return `None` so the caller can fall back to the CPU renderer.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};

const WIDTH: u32 = 896;
const HEIGHT: u32 = 320;
const PIXELS: usize = (WIDTH * HEIGHT) as usize;
const BYTES: u64 = (PIXELS * 4) as u64;
const WORKGROUP: u32 = 8;
// Leave room for a CPU retry inside the 250 ms transport deadline.
const WAIT_TIMEOUT: Duration = Duration::from_millis(40);
const WAIT_SLICE: Duration = Duration::from_millis(4);
const INIT_TIMEOUT: Duration = Duration::from_millis(20);

const KERNEL: &str = include_str!("shade.wgsl");

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    color_gloss: [f32; 4],
    coeff: [f32; 4],
}

pub struct Gpu {
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    pipeline: rune_gpu::ComputePipeline,
    bind: rune_gpu::BindGroup,
    uniforms: rune_gpu::Buffer,
    input: rune_gpu::Buffer,
    output: rune_gpu::Buffer,
    readback: rune_gpu::Buffer,
    dead: bool,
}

impl Gpu {
    pub fn new() -> Option<Self> {
        // Custom WGSL compilation on Rune's device requires the process-wide compiler hooks the
        // native desktop installs. Without them the CPU renderer stays in charge.
        if std::env::var_os("READER_GPU").as_deref() == Some(std::ffi::OsStr::new("0")) {
            return None;
        }
        rune_gpu::wgsl_hooks::get()?;
        rune_gpu::register_wgsl_compiler();
        validate_kernel()?;

        let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
        let adapter = block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions {
            power_preference: rune_gpu::PowerPreference::LowPower,
            force_fallback_adapter: false,
            compatible_surface: None,
            apply_limit_buckets: false,
        }))?
        .ok()?;
        let (device, queue) = block_on(adapter.request_device(&rune_gpu::DeviceDescriptor {
            label: Some("reader-plugins-shade"),
            ..Default::default()
        }))?
        .ok()?;

        let oom = device.push_error_scope(rune_gpu::ErrorFilter::OutOfMemory);
        let validation = device.push_error_scope(rune_gpu::ErrorFilter::Validation);
        let internal = device.push_error_scope(rune_gpu::ErrorFilter::Internal);

        let shader = device.create_shader_module(rune_gpu::ShaderModuleDescriptor {
            label: Some("reader-plugins-shade"),
            source: rune_gpu::ShaderSource::Wgsl(KERNEL.into()),
        });
        let bgl = device.create_bind_group_layout(&rune_gpu::BindGroupLayoutDescriptor {
            label: Some("reader-plugins-shade"),
            entries: &[
                buffer_entry(0, rune_gpu::BufferBindingType::Uniform),
                buffer_entry(1, rune_gpu::BufferBindingType::Storage { read_only: true }),
                buffer_entry(2, rune_gpu::BufferBindingType::Storage { read_only: false }),
            ],
        });
        let uniforms = create_buffer(
            &device,
            "reader-plugins-shade-uniforms",
            32,
            rune_gpu::BufferUsages::UNIFORM | rune_gpu::BufferUsages::COPY_DST,
        );
        let input = create_buffer(
            &device,
            "reader-plugins-shade-input",
            BYTES,
            rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_DST,
        );
        let output = create_buffer(
            &device,
            "reader-plugins-shade-output",
            BYTES,
            rune_gpu::BufferUsages::STORAGE | rune_gpu::BufferUsages::COPY_SRC,
        );
        let readback = create_buffer(
            &device,
            "reader-plugins-shade-readback",
            BYTES,
            rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        );
        let bind = device.create_bind_group(&rune_gpu::BindGroupDescriptor {
            label: Some("reader-plugins-shade"),
            layout: &bgl,
            entries: &[
                rune_gpu::BindGroupEntry {
                    binding: 0,
                    resource: uniforms.as_entire_binding(),
                },
                rune_gpu::BindGroupEntry {
                    binding: 1,
                    resource: input.as_entire_binding(),
                },
                rune_gpu::BindGroupEntry {
                    binding: 2,
                    resource: output.as_entire_binding(),
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&rune_gpu::PipelineLayoutDescriptor {
            label: Some("reader-plugins-shade"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_compute_pipeline(&rune_gpu::ComputePipelineDescriptor {
            label: Some("reader-plugins-shade"),
            layout: Some(&pipeline_layout),
            module: &shader,
            entry_point: Some("main"),
            compilation_options: Default::default(),
            cache: None,
        });

        let internal = block_on(internal.pop())?;
        let validation = block_on(validation.pop())?;
        let oom = block_on(oom.pop())?;
        if internal.is_some() || validation.is_some() || oom.is_some() || device.is_lost() {
            return None;
        }

        Some(Self {
            device,
            queue,
            pipeline,
            bind,
            uniforms,
            input,
            output,
            readback,
            dead: false,
        })
    }

    /// Dispatch the fixed surface. `packed` holds 286720 words of coverage, height, specular and
    /// diffuse bytes; `color_gloss` is normalized RGB plus gloss; `coeff` is the validated
    /// shader's `[base, h, d, s*g]`. Returns straight-alpha RGBA 896x320, or `None` on failure.
    pub fn shade(&mut self, packed: &[u32], color_gloss: [f32; 4], coeff: [f32; 4]) -> Option<Vec<u8>> {
        if self.dead || self.device.is_lost() {
            self.dead = true;
            return None;
        }
        if packed.len() != PIXELS || !color_gloss.iter().chain(coeff.iter()).all(|v| v.is_finite()) {
            return None;
        }

        let uniforms = Uniforms { color_gloss, coeff };
        self.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));
        self.queue.write_buffer(&self.input, 0, bytemuck::cast_slice(packed));

        let mut encoder = self.device.create_command_encoder(&rune_gpu::CommandEncoderDescriptor {
            label: Some("reader-plugins-shade"),
        });
        {
            let mut pass = encoder.begin_compute_pass(&rune_gpu::ComputePassDescriptor {
                label: Some("reader-plugins-shade"),
                ..Default::default()
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind, &[]);
            pass.dispatch_workgroups(WIDTH.div_ceil(WORKGROUP), HEIGHT.div_ceil(WORKGROUP), 1);
        }
        encoder.copy_buffer_to_buffer(&self.output, 0, &self.readback, 0, BYTES);
        self.queue.submit([encoder.finish()]);

        let done = Arc::new(AtomicBool::new(false));
        let ok = Arc::new(AtomicBool::new(false));
        let done_cb = Arc::clone(&done);
        let ok_cb = Arc::clone(&ok);
        self.readback
            .slice(..)
            .map_async(rune_gpu::MapMode::Read, move |result| {
                ok_cb.store(result.is_ok(), Ordering::Release);
                done_cb.store(true, Ordering::Release);
            });

        let deadline = Instant::now() + WAIT_TIMEOUT;
        let mut mapped = false;
        while Instant::now() < deadline {
            if done.load(Ordering::Acquire) {
                mapped = ok.load(Ordering::Acquire);
                break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let result = self.device.poll(rune_gpu::PollType::Wait {
                submission_index: None,
                timeout: Some(left.min(WAIT_SLICE)),
            });
            let _ = self.device.poll(rune_gpu::PollType::Poll);
            if done.load(Ordering::Acquire) {
                mapped = ok.load(Ordering::Acquire);
                break;
            }
            match result {
                Ok(_) => std::thread::sleep(Duration::from_millis(1).min(left)),
                Err(rune_gpu::PollError::Timeout) => {}
                Err(_) => break,
            }
        }
        if !mapped {
            self.readback.unmap();
            self.dead = true;
            return None;
        }

        let bytes = match self.readback.slice(..).get_mapped_range() {
            Ok(view) => view.to_vec(),
            Err(_) => {
                self.readback.unmap();
                self.dead = true;
                return None;
            }
        };
        self.readback.unmap();
        if self.device.is_lost() {
            self.dead = true;
            return None;
        }
        Some(bytes)
    }
}

fn buffer_entry(binding: u32, ty: rune_gpu::BufferBindingType) -> rune_gpu::BindGroupLayoutEntry {
    rune_gpu::BindGroupLayoutEntry {
        binding,
        visibility: rune_gpu::ShaderStages::COMPUTE,
        ty: rune_gpu::BindingType::Buffer {
            ty,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }
}

fn create_buffer(device: &rune_gpu::Device, label: &str, size: u64, usage: rune_gpu::BufferUsages) -> rune_gpu::Buffer {
    device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some(label),
        size,
        usage,
        mapped_at_creation: false,
    })
}

fn validate_kernel() -> Option<()> {
    let module = naga::front::wgsl::parse_str(KERNEL).ok()?;
    let mut validator =
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty());
    validator.validate(&module).ok()?;
    Some(())
}

/// Poll a ready future with a bounded wait so device setup can never hang a worker.
fn block_on<F: Future>(future: F) -> Option<F::Output> {
    struct ThreadWaker(std::thread::Thread);
    impl Wake for ThreadWaker {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(ThreadWaker(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = std::pin::pin!(future);
    let deadline = Instant::now() + INIT_TIMEOUT;
    loop {
        match future.as_mut().poll(&mut cx) {
            Poll::Ready(output) => return Some(output),
            Poll::Pending => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return None;
                }
                std::thread::park_timeout(left.min(Duration::from_millis(10)));
            }
        }
    }
}

// Device creation can spend hundreds of milliseconds inside the driver, before a future
// even becomes pollable. Keep that work (and device teardown) off the reducer worker too.
// A GPU serves only its own plugin. Count retiring devices until their threads actually exit.
type Drivers = Vec<std::thread::JoinHandle<()>>;
static DRIVERS: std::sync::Mutex<Option<Drivers>> = std::sync::Mutex::new(Some(Vec::new()));

/// At process exit only, after unloading instances: close admission and hand off the last
/// driver threads to the application's GPU shutdown barrier. Vulkan can crash if its exit
/// handlers run while another thread is still destroying a device. No plugin drop waits.
pub fn retire_gpu_workers() -> Vec<std::thread::JoinHandle<()>> {
    DRIVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
        .unwrap_or_default()
}

struct Dispatch {
    packed: Vec<u32>,
    color_gloss: [f32; 4],
    coeff: [f32; 4],
}

pub(super) struct Offscreen {
    ready: Arc<AtomicBool>,
    send: crossbeam_channel::Sender<Dispatch>,
    receive: crossbeam_channel::Receiver<Vec<u8>>,
}

impl Offscreen {
    pub fn start() -> Option<Self> {
        rune_gpu::wgsl_hooks::get()?;
        if std::env::var_os("READER_GPU").as_deref() == Some(std::ffi::OsStr::new("0")) {
            return None;
        }
        // Registration only runs on a reducer thread. Contention chooses the CPU path.
        let mut registry = DRIVERS.try_lock().ok()?;
        let workers = registry.as_mut()?;
        if workers.len() == 2 {
            let retired = workers.iter().position(std::thread::JoinHandle::is_finished)?;
            let _ = workers.swap_remove(retired).join();
        }
        let (send, jobs) = crossbeam_channel::bounded::<Dispatch>(1);
        let (results, receive) = crossbeam_channel::bounded(1);
        let ready = Arc::new(AtomicBool::new(false));
        let started = ready.clone();
        let driver = std::thread::Builder::new()
            .name("plugin-offscreen".into())
            .stack_size(4 << 20)
            .spawn(move || {
                let Some(mut gpu) = Gpu::new() else { return };
                started.store(true, Ordering::Release);
                while let Ok(job) = jobs.recv() {
                    let Some(rgba) = gpu.shade(&job.packed, job.color_gloss, job.coeff) else {
                        break;
                    };
                    if results.try_send(rgba).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        workers.push(driver);
        Some(Self { ready, send, receive })
    }

    // None: warming up. Err: retire the endpoint so a late reply cannot ever be used for
    // another frame. This short wait occurs only on the plugin's own background thread.
    pub fn shade(&self, packed: &[u32], color_gloss: [f32; 4], coeff: [f32; 4]) -> Result<Option<Vec<u8>>, ()> {
        if !self.ready.load(Ordering::Acquire) {
            return Ok(None);
        }
        self.send
            .try_send(Dispatch {
                packed: packed.to_vec(),
                color_gloss,
                coeff,
            })
            .map_err(|_| ())?;
        self.receive
            .recv_timeout(Duration::from_millis(12))
            .map(Some)
            .map_err(|_| ())
    }
}
