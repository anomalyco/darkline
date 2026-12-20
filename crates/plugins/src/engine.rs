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
        Ok(Frame {
            controls: response.controls,
            texture,
            edit: response.edit,
            storage: response.storage,
            output: response.output,
            effects: response.effects,
        })
    }
}
