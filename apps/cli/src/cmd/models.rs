//! `darkline models`: the 3D annotations of a document, their views and, with `--decode`, what
//! each model holds.

use crate::Global;
use crate::input::{Common, Input};
use crate::out::{Fail, line, par_map, print_json, schema};
use clap::Args;
use reader_ops::inspect::ModelReport;
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct ModelsArgs {
    #[command(flatten)]
    pub common: Common,
    /// Decode each model: meshes, vertices, triangles, lines, points, nodes, materials,
    /// textures and bounds. Without it only the dictionaries are read.
    #[arg(long)]
    pub decode: bool,
}

/// `reader.models/1`
#[derive(Serialize, JsonSchema)]
pub struct ModelsDoc {
    schema: String,
    file: String,
    count: usize,
    models: Vec<ModelReport>,
}

/// More than this many models in one answer: `models` says so and stops.
const MAX_MODELS: usize = 2000;

pub fn run(a: &ModelsArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input: &Input| {
        let insp = input.inspector()?;
        let pages = a.common.pages(input)?;
        let per = par_map(&pages, g.threads, |&p| insp.models_3d(p, a.decode));
        let mut models = Vec::new();
        for v in per {
            models.extend(v?);
            if models.len() >= MAX_MODELS {
                models.truncate(MAX_MODELS);
                break;
            }
        }
        if g.json {
            return print_json(&ModelsDoc { schema: schema("models"), file: input.name.clone(), count: models.len(), models });
        }
        if models.is_empty() {
            line(format!("{}: no 3D models", input.name))?;
            return Ok(());
        }
        for m in &models {
            let format = m.model.format.as_deref().unwrap_or("unknown");
            let default = m.model.default_view.as_deref().unwrap_or("-");
            let scene = m
                .model
                .scene
                .as_ref()
                .map(|s| format!("  {} verts, {} tris, {} nodes, {} mats, {} tex", s.vertices, s.triangles, s.nodes, s.materials, s.textures))
                .unwrap_or_default();
            let error = m.model.error.as_deref().map(|e| format!("  error: {e}")).unwrap_or_default();
            line(format!(
                "page {} model {} [{}] {format} {} bytes, {} views, default {default:?}, rect [{:.0} {:.0} {:.0} {:.0}]{scene}{error}",
                m.page,
                m.index,
                m.id.as_deref().unwrap_or("-"),
                m.model.bytes,
                m.model.view_count,
                m.rect[0],
                m.rect[1],
                m.rect[2],
                m.rect[3]
            ))?;
            for v in &m.views {
                let what = v.projection.as_deref().unwrap_or("artwork camera");
                line(format!("  view {}: {} ({what}{})", v.index, v.name, if v.camera { ", /C2W" } else { "" }))?;
            }
        }
        Ok(())
    })
}
