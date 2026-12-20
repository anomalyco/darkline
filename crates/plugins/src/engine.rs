//! Worker side only. There is no host dispatch function exposed to a script; the complete
//! proposal is checked before doing any work on its behalf.
use crate::canvas::Renderer;
use crate::{Capability, Event, Fault, Frame, Manifest, Package, Response, Storage, authorize, protocol};
use reader_js::plugin::{Failure, Program};

pub struct Engine {
    program: Program,
    manifest: Manifest,
    renderer: Option<Renderer>,
}

fn fault(error: Failure) -> Fault {
    match error {
        Failure::Script => Fault::Script,
        Failure::Limit => Fault::Limit,
    }
}

impl Engine {
    pub fn new(package: Package, grants: &[Capability]) -> Result<Self, Fault> {
        authorize(&package, grants)?;
        let manifest = package.manifest;
        let renderer = match package.shader {
            Some(source) if manifest.has(Capability::CanvasShader) => {
                Some(Renderer::new(&source, manifest.has(Capability::GpuOffscreen))?)
            }
            Some(_) => return Err(Fault::Denied),
            None => None,
        };
        let program = Program::compile(&package.source).map_err(fault)?;
        Ok(Self {
            program,
            manifest,
            renderer,
        })
    }

    pub fn run(&mut self, mut event: Event, storage: Storage) -> Result<Frame, Fault> {
        protocol::redact_event(&self.manifest, &mut event);
        protocol::validate_event(&event, &storage)?;
        let input = serde_json::json!({
            "action": event.action,
            "values": event.values,
            "points": event.strokes.iter().map(Vec::len).sum::<usize>(),
            "document": self.manifest.has(Capability::DocumentRead).then_some(event.document).flatten(),
            "storage": self.manifest.has(Capability::StorageLocal).then_some(storage),
            "context": event.context,
            "text": if self.manifest.has(Capability::DocumentEdit) {
                event.text
            } else {
                String::new()
            },
        });
        let output = self.program.run(input).map_err(fault)?;
        let response: Response = serde_json::from_value(output).map_err(|_| Fault::Protocol)?;
        protocol::validate_response(&self.manifest, &response)?;
        let texture = match response.canvas {
            Some(canvas) => {
                let renderer = self.renderer.as_mut().ok_or(Fault::Shader)?;
                if event.strokes.iter().all(Vec::is_empty) {
                    None
                } else {
                    Some(renderer.render(&canvas, &event.strokes)?)
                }
            }
            None => None,
        };
        let segments = if response.edit == Some(crate::Edit::Signature)
            && self
                .manifest
                .shader
                .as_ref()
                .is_some_and(|g| g.tabs.iter().any(|t| t == "draw"))
        {
            pack_strokes(&event.strokes)
        } else {
            Vec::new()
        };
        Ok(Frame {
            segments,
            controls: response.controls,
            texture,
            edit: response.edit,
            storage: response.storage,
            output: response.output,
            effects: response.effects,
        })
    }
}

/// The worker owns the allocation until the frame is transferred. A tap has one
/// zero-length capsule; a pen lift never connects two strokes.
fn pack_strokes(strokes: &[Vec<[f32; 2]>]) -> Vec<[f32; 8]> {
    let len: usize = strokes
        .iter()
        .filter(|s| !s.is_empty())
        .map(|s| s.len().saturating_sub(1).max(1))
        .sum();
    let mut result = Vec::with_capacity(len);
    for stroke in strokes {
        let Some(&first) = stroke.first() else { continue };
        let mut previous = first;
        for &next in &stroke[usize::from(stroke.len() > 1)..] {
            let i = result.len();
            result.push([
                previous[0] * 448.,
                previous[1] * 160.,
                1.55,
                i as f32 / len as f32,
                next[0] * 448.,
                next[1] * 160.,
                1.55,
                (i + 1) as f32 / len as f32,
            ]);
            previous = next;
        }
    }
    result
}
