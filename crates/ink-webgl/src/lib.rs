//! A WebGL2 pad for a browser that could not acquire a WebGPU surface.
//! The page is CPU-composited in this case, so read the small preview back
//! into the same straight-alpha pixel buffer as the software renderer.
#![cfg(target_arch = "wasm32")]

use reader_ink::Frame;
use std::cell::RefCell;
use wasm_bindgen::JsCast;
use web_sys::{
    OffscreenCanvas, WebGl2RenderingContext as Gl, WebGlFramebuffer, WebGlProgram, WebGlTexture,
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
    fn new() -> Option<Self> {
        let gl: Gl = OffscreenCanvas::new(1, 1)
            .ok()?
            .get_context("webgl2")
            .ok()??
            .dyn_into()
            .ok()?;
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

    fn paint(&mut self, frame: &Frame, w: i32, h: i32) -> Option<Vec<u8>> {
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
            self.output.resize(gl, w, h)?;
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
        gl.bind_framebuffer(Gl::FRAMEBUFFER, Some(&self.output.framebuffer));
        gl.bind_texture(Gl::TEXTURE_2D, Some(&self.field.texture));
        gl.use_program(self.materials[index].as_ref());
        gl.draw_arrays(Gl::TRIANGLES, 0, 3);
        // Naga flips clip-space Y. Row zero of the GL target is therefore
        // already row zero of the pad; no CPU flip or colour conversion.
        let mut bytes = vec![0; (w * h * 4) as usize];
        gl.read_pixels_with_opt_u8_array(0, 0, w, h, Gl::RGBA, Gl::UNSIGNED_BYTE, Some(&mut bytes))
            .ok()?;
        (gl.get_error() == Gl::NO_ERROR && !gl.is_context_lost()).then_some(bytes)
    }
}

pub fn raster(frame: &Frame, width: u32, height: u32) -> Option<Vec<u8>> {
    thread_local! { static PAD: RefCell<Option<Pad>> = RefCell::new(Pad::new()); }
    if width == 0 || height == 0 || width > 1792 || height > 640 {
        return None;
    }
    PAD.with_borrow_mut(|pad| {
        let pixels = pad.as_mut()?.paint(frame, width as i32, height as i32);
        if pixels.is_none() {
            *pad = None;
        }
        pixels
    })
}
