//! U3D scene decoding and a UI-free 3D scene IR.
//!
//! The crate takes the decoded bytes of a 3D stream and returns a [`Scene`]: no
//! paths, URLs, threads, clocks, GPU or UI. A malformed stream is an [`Error`],
//! never a panic, and every count is charged to [`Limits`] before allocation.
//!
//! The camera and viewer implement ISO 32000 §13.6.4–13.6.5 (the `/C2W` camera,
//! `/P`, `/LS`, `/RM`, `/SA`, `/NA` and `GoTo3DView`), so the same state machine
//! is used by the desktop app, the CLI and the mobile apps.

#![forbid(unsafe_code)]

pub mod budget;
pub mod camera;
pub mod clip;
pub mod error;
pub mod lighting;
pub mod math;
pub mod scene;
pub mod u3d;
pub mod viewer;

pub use budget::{Budget, Limits, inflate_bounded};
pub use camera::{Camera, Clipping, OrthoBinding, Projection};
pub use clip::{CrossSection, Polygon, clip_triangle, clip_triangle_all};
pub use error::{Error, Result};
pub use lighting::{DirLight, LightingScheme, RenderMode, ResolvedLights};
pub use math::{Aabb, Mat3, Mat4, Plane, Quat, Vec2, Vec3, Vec4};
pub use scene::{
    Bounds, EmbeddedView, LightInfo, Material, MeshPart, Node, NodeKind, Scene, TextureData,
    TextureImage, Topology, Vertex3D, live_scenes,
};
pub use u3d::decode_u3d;
pub use viewer::{
    DrawBatch, FrameUniforms, GoTo3DViewTarget, GpuLight, NodeOverride, ViewSpec, Viewer3D,
};
