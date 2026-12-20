//! A dedicated browser pad. Reuse Rune’s WebGPU device when available,
//! otherwise use the same two passes in WebGL2, then the software rasterizer.
//! The pad is its own transparent browser layer, with the same bounds as
//! Rune's pad. Ink animation never invalidates the surrounding PDF or copies
//! the live framebuffer back through WASM. Only Save reads the export FBO.
#![cfg(target_arch = "wasm32")]

use reader_ink::{Drawing, Frame, Material, SETTLE};
use std::cell::RefCell;
use wasm_bindgen::JsCast;
use wasm_bindgen::{JsValue, closure::Closure, prelude::wasm_bindgen};
use web_sys::{
    HtmlCanvasElement, WebGl2RenderingContext as Gl, WebGlFramebuffer, WebGlProgram, WebGlTexture,
};

macro_rules! shader {
    ($entry:literal) => {
        include_str!(concat!(env!("OUT_DIR"), "/", $entry))
    };
}

struct Target {
    texture: WebGlTexture,
    framebuffer: WebGlFramebuffer,
}

impl Target {
    fn new(gl: &Gl) -> Option<Self> {
        let texture = gl.create_texture()?;
        gl.bind_texture(Gl::TEXTURE_2D, Some(&texture));
        for parameter in [Gl::TEXTURE_MIN_FILTER, Gl::TEXTURE_MAG_FILTER] {
            gl.tex_parameteri(Gl::TEXTURE_2D, parameter, Gl::LINEAR as i32);
        }
        for parameter in [Gl::TEXTURE_WRAP_S, Gl::TEXTURE_WRAP_T] {
            gl.tex_parameteri(Gl::TEXTURE_2D, parameter, Gl::CLAMP_TO_EDGE as i32);
        }
        let framebuffer = gl.create_framebuffer()?;
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&framebuffer));
        gl.framebuffer_texture_2d(
            Gl::FRAMEBUFFER,
            Gl::COLOR_ATTACHMENT0,
            Gl::TEXTURE_2D,
            Some(&texture),
            0,
        );
        Some(Self {
            texture,
            framebuffer,
        })
    }

    fn resize(&self, gl: &Gl, w: i32, h: i32) -> Option<()> {
        gl.bind_texture(Gl::TEXTURE_2D, Some(&self.texture));
        gl.tex_image_2d_with_i32_and_i32_and_i32_and_format_and_type_and_opt_u8_array(
            Gl::TEXTURE_2D,
            0,
            Gl::RGBA8 as i32,
            w,
            h,
            0,
            Gl::RGBA,
            Gl::UNSIGNED_BYTE,
            None,
        )
        .ok()?;
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&self.framebuffer));
        (gl.check_framebuffer_status(Gl::FRAMEBUFFER) == Gl::FRAMEBUFFER_COMPLETE).then_some(())
    }
}

fn program(gl: &Gl, vs: &str, fs: &str) -> Option<WebGlProgram> {
    let program = gl.create_program()?;
    for (kind, src) in [(Gl::VERTEX_SHADER, vs), (Gl::FRAGMENT_SHADER, fs)] {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(&shader, src);
        gl.compile_shader(&shader);
        gl.attach_shader(&program, &shader);
        gl.delete_shader(Some(&shader));
    }
    gl.link_program(&program);
    gl.get_program_parameter(&program, Gl::LINK_STATUS)
        .as_bool()?
        .then_some(program)
}

struct Pad {
    gl: Gl,
    deposit: WebGlProgram,
    materials: [Option<WebGlProgram>; 4],
    field: Target,
    output: Target,
    size: [i32; 2],
}

impl Pad {
    fn new(canvas: &HtmlCanvasElement) -> Option<Self> {
        let gl: Gl = context(canvas).ok()?.dyn_into().ok()?;
        let deposit = program(&gl, shader!("vs_deposit"), shader!("fs_deposit"))?;
        let field = Target::new(&gl)?;
        let output = Target::new(&gl)?;
        // The generated std140 blocks all use the default binding zero.
        let params = gl.create_buffer()?;
        gl.bind_buffer_base(Gl::UNIFORM_BUFFER, 0, Some(&params));
        gl.bind_buffer(Gl::ARRAY_BUFFER, Some(&gl.create_buffer()?));
        for i in 0..2 {
            gl.enable_vertex_attrib_array(i);
            gl.vertex_attrib_pointer_with_i32(i, 4, Gl::FLOAT, false, 32, i as i32 * 16);
            gl.vertex_attrib_divisor(i, 1);
        }
        gl.disable(Gl::DITHER);
        gl.blend_equation(Gl::MAX);
        Some(Self {
            gl,
            deposit,
            materials: Default::default(),
            field,
            output,
            size: [0; 2],
        })
    }

    fn paint(&mut self, frame: &Frame, w: i32, h: i32, export: bool) -> Option<()> {
        let gl = &self.gl;
        if gl.is_context_lost() {
            return None;
        }
        let index = frame.material as usize;
        if self.materials[index].is_none() {
            let sources = [
                shader!("fs_blood"),
                shader!("fs_watercolor"),
                shader!("fs_fountain"),
                shader!("fs_ballpoint"),
            ];
            self.materials[index] = Some(program(gl, shader!("vs_present"), sources[index])?);
        }
        if self.size != [w, h] {
            self.field.resize(gl, w, h)?;
            if export {
                self.output.resize(gl, w, h)?;
            }
            gl.viewport(0, 0, w, h);
            self.size = [w, h];
        }
        let [r, g, b] = frame.color;
        let params = [
            448.0 / w as f32,
            (frame.seed & 255) as f32,
            ((frame.seed >> 8) & 255) as f32,
            0.,
            r,
            g,
            b,
            1.,
        ];
        gl.buffer_data_with_u8_array(
            Gl::UNIFORM_BUFFER,
            bytemuck::cast_slice(&params),
            Gl::STREAM_DRAW,
        );
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&self.field.framebuffer));
        gl.clear(Gl::COLOR_BUFFER_BIT);
        if !frame.segments.is_empty() {
            gl.buffer_data_with_u8_array(
                Gl::ARRAY_BUFFER,
                bytemuck::cast_slice(&frame.segments),
                Gl::STREAM_DRAW,
            );
            gl.use_program(Some(&self.deposit));
            gl.enable(Gl::BLEND);
            gl.draw_arrays_instanced(Gl::TRIANGLE_STRIP, 0, 4, frame.segments.len() as i32);
            gl.disable(Gl::BLEND);
        }
        gl.bind_framebuffer(Gl::FRAMEBUFFER, export.then_some(&self.output.framebuffer));
        gl.bind_texture(Gl::TEXTURE_2D, Some(&self.field.texture));
        gl.use_program(self.materials[index].as_ref());
        gl.draw_arrays(Gl::TRIANGLES, 0, 3);
        Some(())
    }

    fn export(&mut self, frame: &Frame, w: i32, h: i32) -> Option<Vec<u8>> {
        self.paint(frame, w, h, true)?;
        let gl = &self.gl;
        // Naga flips clip-space Y. Row zero of the GL target is therefore
        // already row zero of the pad; no CPU flip or colour conversion.
        let mut bytes = vec![0; (w * h * 4) as usize];
        gl.read_pixels_with_opt_u8_array(0, 0, w, h, Gl::RGBA, Gl::UNSIGNED_BYTE, Some(&mut bytes))
            .ok()?;
        (gl.get_error() == Gl::NO_ERROR && !gl.is_context_lost()).then_some(bytes)
    }
}

// The GL drawing buffer is straight-alpha. The Y flip happens in CSS on
// presentation only, keeping the texture's row order correct for PNG export.
#[wasm_bindgen(inline_js = "
export function layer() {
    const c = document.createElement('canvas');
    c.setAttribute('aria-hidden', 'true');
    c.style.cssText = 'position:fixed;pointer-events:none;display:none;contain:strict;z-index:1;';
    c.width = 896; c.height = 320;
    document.body.appendChild(c);
    return c;
}
export function context(c) {
    const gl = c.getContext('webgl2', {alpha:true,antialias:false,depth:false,stencil:false,premultipliedAlpha:false});
    if (gl) c.style.transform = 'scaleY(-1)';
    return gl;
}
export function place(c,x,y,w,h) {
    c.style.display = w>0 ? 'block' : 'none';
    if (w>0) Object.assign(c.style,{left:x+'px',top:y+'px',width:w+'px',height:h+'px'});
}
export function paint(c,bytes) {
    if(c.width!==448){ c.width=448; c.height=160; }
    c.getContext('2d').putImageData(new ImageData(new Uint8ClampedArray(bytes.buffer, bytes.byteOffset, bytes.length),448,160),0,0);
}
export function detach(c){c.remove()}
export function clock(){return performance.now()}
export function schedule(f){requestAnimationFrame(f)}
")]
extern "C" {
    fn layer() -> HtmlCanvasElement;
    #[wasm_bindgen(catch)]
    fn context(canvas: &HtmlCanvasElement) -> Result<JsValue, JsValue>;
    fn place(canvas: &HtmlCanvasElement, x: f32, y: f32, w: f32, h: f32);
    fn paint(canvas: &HtmlCanvasElement, bytes: &[u8]);
    fn detach(canvas: &HtmlCanvasElement);
    fn clock() -> f64;
    fn schedule(callback: &Closure<dyn FnMut()>);
}

struct Take {
    drawing: Drawing,
    material: Material,
    color: [f32; 3],
    origin: f64,
}

struct WebGpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    renderer: reader_ink_gpu::Renderer,
}

impl WebGpu {
    fn new(canvas: &HtmlCanvasElement) -> Option<Self> {
        let (device, queue) = DEVICE.with_borrow(Clone::clone)?;
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let surface = instance
            .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
            .ok()?;
        surface.configure(
            &device,
            &wgpu::SurfaceConfiguration {
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                format: wgpu::TextureFormat::Rgba8Unorm,
                color_space: wgpu::SurfaceColorSpace::Auto,
                width: 896,
                height: 320,
                present_mode: wgpu::PresentMode::Fifo,
                desired_maximum_frame_latency: 2,
                alpha_mode: wgpu::CompositeAlphaMode::PreMultiplied,
                view_formats: Vec::new(),
            },
        );
        let renderer = reader_ink_gpu::Renderer::new(&device);
        Some(Self {
            device,
            queue,
            surface,
            renderer,
        })
    }

    fn draw(&mut self, frame: &Frame) -> Option<()> {
        use wgpu::CurrentSurfaceTexture as Surface;
        let target = match self.surface.get_current_texture() {
            Surface::Success(t) | Surface::Suboptimal(t) => t,
            _ => return None,
        };
        let view = target.texture.create_view(&Default::default());
        self.renderer
            .present(&self.device, &self.queue, frame, &view, [896, 320]);
        target.present();
        Some(())
    }
}

/// Keep the device only while a signing dialog can use it. A replacement
/// device after loss gets a new canvas and pipelines.
pub fn attach(device: &wgpu::Device, queue: &wgpu::Queue) {
    DEVICE.with_borrow_mut(|slot| {
        slot.get_or_insert_with(|| (device.clone(), queue.clone()));
    });
}

pub fn release() {
    DEVICE.with_borrow_mut(|slot| *slot = None);
    PREVIEW.with_borrow_mut(|slot| {
        if let Some(p) = slot.take() {
            detach(&p.canvas)
        }
    });
}

struct Preview {
    canvas: HtmlCanvasElement,
    gpu: Option<Pad>,
    web: Option<WebGpu>,
    rect: [f32; 4],
    take: Option<Take>,
    queued: bool,
    reduced: bool,
}

thread_local! {
    static DEVICE: RefCell<Option<(wgpu::Device,wgpu::Queue)>> = const {RefCell::new(None)};
    static PREVIEW: RefCell<Option<Preview>> = const { RefCell::new(None) };
    static CALLBACK: Closure<dyn FnMut()> = Closure::new(|| {
        PREVIEW.with_borrow_mut(|state| {
            if let Some(view) = state {
                view.queued = false;
                view.draw();
            }
        });
    });
}

impl Preview {
    fn new() -> Self {
        let canvas = layer();
        let web = WebGpu::new(&canvas);
        let gpu = if web.is_none() {
            Pad::new(&canvas)
        } else {
            None
        };
        let canvas = if gpu.is_some() || web.is_some() {
            canvas
        } else {
            // A canvas that acquired a GL context cannot become a 2D canvas.
            detach(&canvas);
            layer()
        };
        Self {
            canvas,
            gpu,
            web,
            rect: [0.; 4],
            take: None,
            queued: false,
            reduced: false,
        }
    }

    fn queue(&mut self) {
        if !self.queued {
            self.queued = true;
            CALLBACK.with(schedule);
        }
    }

    fn draw(&mut self) {
        let Some(take) = &self.take else { return };
        let end = take.drawing.duration + SETTLE;
        let time = if self.reduced {
            end
        } else {
            ((clock() - take.origin) * 0.001) as f32
        };
        let frame = take.drawing.frame(take.material, take.color, time);
        let lost = if let Some(web) = &mut self.web {
            web.draw(&frame).is_none()
        } else {
            self.gpu
                .as_mut()
                .is_some_and(|gpu| gpu.paint(&frame, 896, 320, false).is_none())
        };
        if lost {
            self.web = None;
            self.gpu = None;
            detach(&self.canvas);
            self.canvas = layer();
            let [x, y, w, h] = self.rect;
            place(&self.canvas, x, y, w, h);
        }
        if self.web.is_none() && self.gpu.is_none() {
            paint(&self.canvas, &reader_ink::raster(&frame, 448, 160));
        }
        if time < end {
            self.queue()
        }
    }
}

/// Submit the changed type run in the input turn. Waiting for another rAF
/// here costs up to one refresh interval. Coalesce pointer samples and the
/// more expensive software paint; the drying animation shares one callback.
pub fn animate(drawing: &Drawing, material: Material, color: [f32; 3], offset: f32) {
    PREVIEW.with_borrow_mut(|state| {
        let view = state.get_or_insert_with(Preview::new);
        if drawing.strokes.is_empty() {
            view.take = None;
            // Compile this material while it is being selected. Clear the last
            // stroke without scheduling drying frames for an empty signature.
            let blank = drawing.frame(material, color, 0.);
            if let Some(web) = view.web.as_mut() {
                let _ = web.draw(&blank);
            } else if let Some(gl) = view.gpu.as_mut() {
                let _ = gl.paint(&blank, 896, 320, false);
            }
            return;
        }
        view.take = Some(Take {
            drawing: drawing.clone(),
            material,
            color,
            origin: clock() - 1000. * f64::from(offset),
        });
        if drawing.is_typed() && (view.web.is_some() || view.gpu.is_some()) {
            view.draw();
        } else {
            view.queue();
        }
    });
}

pub fn needs_preview() -> bool {
    PREVIEW.with_borrow(|state| state.as_ref().is_none_or(|p| p.take.is_none()))
}

pub fn position(rect: Option<[f32; 4]>, reduced: bool) {
    PREVIEW.with_borrow_mut(|state| {
        let Some(view) = state else { return };
        let [x, y, w, h] = rect.unwrap_or_default();
        view.rect = [x, y, w, h];
        place(&view.canvas, x, y, w, h);
        view.reduced = reduced;
        if rect.is_none() {
            view.take = None;
        }
    });
}

/// Exactly one GPU-to-host copy, from the settled 4x texture on Save.
pub fn export(frame: &Frame, done: impl FnOnce(Option<Vec<u8>>) + Send + 'static) {
    PREVIEW.with_borrow_mut(|state| {
        if let Some(web) = state.as_mut().and_then(|p| p.web.as_mut()) {
            let mut encoder = web.device.create_command_encoder(&Default::default());
            let texture =
                web.renderer
                    .render(&web.device, &web.queue, &mut encoder, frame, 1792, 640);
            web.queue.submit([encoder.finish()]);
            reader_ink_gpu::readback::capture(&web.device, &web.queue, texture, done);
        } else {
            done(
                state
                    .as_mut()
                    .and_then(|p| p.gpu.as_mut())
                    .and_then(|gl| gl.export(frame, 1792, 640)),
            );
        }
    })
}
