//! The two uniform blocks the shader reads, mirrored in Rust.
//!
//! Every member is a `vec4` or a `mat4x4` so the blocks are valid under both WGSL's
//! uniform layout and WebGL2's std140: no `vec3` (it would carry hidden padding) and
//! nothing whose stride differs between the two. `tests/wgsl.rs` compares these
//! offsets with the offsets naga computes for the WGSL structs.

use bytemuck::{Pod, Zeroable};
use reader_3d::{Mat4, Plane, Vec3, Viewer3D};

/// Bytes of the frame block (group 0, one per render).
pub const FRAME_SIZE: usize = 368;
/// Bytes of one draw block (group 1).
pub const DRAW_SIZE: usize = 128;
/// The distance between draw blocks. 256 is the largest minimum uniform offset
/// alignment of the backends in use (WebGL2, Vulkan and D3D12 all require 256), so
/// one buffer with dynamic offsets serves every draw.
pub const DRAW_STRIDE: u64 = 256;

/// One distant light, as the shader consumes it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuLight {
    /// Direction the rays travel.
    pub dir: [f32; 4],
    /// RGB intensity; `w` unused.
    pub color: [f32; 4],
}

/// The per-frame block: camera, lights and the `/SA` planes, all in the
/// camera-relative space the model matrices produce.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct FrameUniforms {
    /// World-to-camera rotation.
    pub view: [[f32; 4]; 4],
    /// Camera-to-clip.
    pub projection: [[f32; 4]; 4],
    /// Eye; `w` unused.
    pub camera_pos: [f32; 4],
    /// Linear ambient RGB.
    pub ambient: [f32; 4],
    /// `/AC`: edges and points that follow the artwork.
    pub aux_color: [f32; 4],
    /// `/FC`: faces the mode paints flat.
    pub face_color: [f32; 4],
    /// `x` light count, `y` clip plane count, `z` `/O` override opacity
    /// (0 = none), `w` unused.
    pub params: [f32; 4],
    /// `/SA` half-spaces, camera-relative: `dot(p, xyz) + w <= 0` is kept.
    pub clip_planes: [[f32; 4]; 2],
    /// Up to four lights. A rig with more (Cube has six) is cut to its first four:
    /// each extra light costs every draw 32 bytes of the block WebGL2 caps.
    pub lights: [GpuLight; 4],
}

impl Default for FrameUniforms {
    fn default() -> Self {
        Self {
            view: Mat4::IDENTITY.to_cols_f32(),
            projection: Mat4::IDENTITY.to_cols_f32(),
            camera_pos: [0.0; 4],
            ambient: [0.0; 4],
            aux_color: [0.0, 0.0, 0.0, 1.0],
            face_color: [0.75, 0.75, 0.75, 1.0],
            params: [0.0; 4],
            clip_planes: [[0.0; 4]; 2],
            lights: [GpuLight::default(); 4],
        }
    }
}

impl FrameUniforms {
    /// Build the block for `viewer`, with `style` supplying `/AC`, `/FC` and `/O`.
    pub fn new(viewer: &Viewer3D, style: &Style) -> Self {
        let frame = viewer.frame_uniforms();
        let eye = Vec3::new(
            f64::from(frame.eye[0]),
            f64::from(frame.eye[1]),
            f64::from(frame.eye[2]),
        );
        let mut out = Self {
            view: frame.view,
            projection: frame.projection,
            camera_pos: [frame.eye[0], frame.eye[1], frame.eye[2], 1.0],
            ambient: [frame.ambient[0], frame.ambient[1], frame.ambient[2], 1.0],
            aux_color: style.aux_color,
            face_color: style.face_color,
            params: [
                frame.light_count.min(4) as f32,
                0.0,
                style.override_opacity,
                0.0,
            ],
            ..Self::default()
        };
        for (slot, light) in out.lights.iter_mut().zip(frame.lights.iter()) {
            *slot = GpuLight {
                dir: light.direction,
                color: light.color,
            };
        }
        // The model matrices are camera-relative (the eye is folded out), so a
        // world-space /SA plane moves with them: dot(n, p - eye) + d <= 0.
        let mut planes = 0.0;
        for section in viewer.cross_sections().iter().filter(|s| s.enabled) {
            if planes >= 2.0 {
                break;
            }
            let Some(plane) = section.plane() else {
                continue;
            };
            let Plane { normal, d } = plane;
            let offset = d + normal.dot(eye);
            out.clip_planes[planes as usize] = [
                normal.x as f32,
                normal.y as f32,
                normal.z as f32,
                offset as f32,
            ];
            planes += 1.0;
        }
        out.params[1] = planes;
        out
    }
}

/// One draw's block: its model matrix, its material and its mode flags.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable)]
pub struct DrawUniforms {
    /// Camera-relative model matrix.
    pub model: [[f32; 4]; 4],
    /// Straight (unpremultiplied) sRGB diffuse RGB and opacity.
    pub diffuse: [f32; 4],
    /// Straight sRGB specular RGB and the Phong exponent.
    pub specular: [f32; 4],
    /// Straight sRGB emissive RGB and the emissive lift (ShadedIllustration).
    pub emissive: [f32; 4],
    /// `x` lit (1) or flat (0), `y` vertex colour instead of `/AC` (lines and
    /// points) or drawn opaque (faces), `z` clip-space depth bias, `w` unused.
    pub mode: [f32; 4],
}

impl Default for DrawUniforms {
    fn default() -> Self {
        Self {
            model: Mat4::IDENTITY.to_cols_f32(),
            diffuse: [1.0; 4],
            specular: [0.0; 4],
            emissive: [0.0; 4],
            mode: [1.0, 0.0, 0.0, 0.0],
        }
    }
}

/// `/RM`'s `/AC`, `/FC` and `/O`: the colours and opacity a render mode paints
/// with, which the 3D viewer's own `FrameUniforms` does not carry yet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    /// `/AC` edges and points, straight sRGB.
    pub aux_color: [f32; 4],
    /// `/FC` flat faces, straight sRGB.
    pub face_color: [f32; 4],
    /// `/O`: pre-multiplied on top of the material opacity; 0 keeps the material's.
    pub override_opacity: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            aux_color: [0.0, 0.0, 0.0, 1.0],
            face_color: [0.75, 0.75, 0.75, 1.0],
            override_opacity: 0.0,
        }
    }
}
