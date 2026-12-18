//! Translate the same ink passes to GLSL ES at build time. Rune's compatibility
//! webgl feature is a no-op; browsers without WebGPU get an offscreen WebGL2
//! context without carrying a shader compiler in the download.
use naga::{back::glsl, front::wgsl, valid};
use std::{env, fs, path::PathBuf};

fn main() {
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    for files in [
        &["deposit"][..],
        &[
            "field",
            "blood",
            "watercolor",
            "fountain",
            "ballpoint",
            "present",
        ],
    ] {
        let mut source = String::new();
        for file in files {
            let path = format!("../ink-gpu/src/{file}.wgsl");
            println!("cargo:rerun-if-changed={path}");
            source.push_str(&fs::read_to_string(path).unwrap());
            source.push('\n');
        }
        let module =
            wgsl::parse_str(&source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        let info =
            valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
                .validate(&module)
                .unwrap();
        let options = glsl::Options {
            version: glsl::Version::Embedded {
                version: 300,
                is_webgl: true,
            },
            ..Default::default()
        };
        for entry in &module.entry_points {
            let pipeline = glsl::PipelineOptions {
                shader_stage: entry.stage,
                entry_point: entry.name.clone(),
                multiview: None,
            };
            let mut text = String::new();
            glsl::Writer::new(
                &mut text,
                &module,
                &info,
                &options,
                &pipeline,
                Default::default(),
            )
            .unwrap()
            .write()
            .unwrap();
            fs::write(out.join(&entry.name), text).unwrap();
        }
    }
}
