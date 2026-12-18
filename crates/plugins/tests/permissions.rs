//! Exercise the public worker boundary, including a healthy neighbour after each revocation.
#![cfg(all(feature = "engine", not(target_arch = "wasm32")))]

use reader_plugins::{Capability, Event, Fault, Frame, Instance, Package, bundled};

fn run(instance: &mut Instance, event: Event) -> Result<Frame, Fault> {
    instance.submit(event)?;
    loop {
        if let Some(result) = instance.poll() {
            return result;
        }
        std::thread::yield_now();
    }
}

fn open() -> Event {
    Event {
        action: "open".into(),
        ..Event::default()
    }
}

#[test]
fn an_unauthorized_effect_revokes_the_entire_reply() {
    let mut packages = bundled();
    let inspector = packages.pop().unwrap();
    let mut neighbour = Instance::start(inspector.clone(), &inspector.manifest.capabilities).unwrap();
    for effect in [
        "edit: 'signature'",
        "canvas: {color: 0, radius: 1, gloss: 0, drip: 0}",
        "storage: {remember: 'yes'}",
    ] {
        let package = Package {
            source: format!("return {{ controls: [{{kind:'label',text:'ok'}}], {effect} }};"),
            ..inspector.clone()
        };
        let mut instance = Instance::start(package, &[Capability::DocumentRead, Capability::UiSurface]).unwrap();
        assert_eq!(run(&mut instance, open()), Err(Fault::Denied));
        assert_eq!(instance.submit(open()), Err(Fault::Denied));
        assert!(instance.storage().is_empty());
        assert!(!run(&mut neighbour, open()).unwrap().controls.is_empty());
    }
}

#[test]
fn a_signature_is_a_host_generated_png_only_after_a_granted_stroke() {
    let ink = bundled().remove(0);
    assert!(matches!(Instance::start(ink.clone(), &[]), Err(Fault::Denied)));
    let mut instance = Instance::start(ink.clone(), &ink.manifest.capabilities).unwrap();
    assert!(run(&mut instance, open()).unwrap().texture.is_none());
    let event = Event {
        action: "draw".into(),
        strokes: vec![vec![[0.1, 0.8], [0.4, 0.2], [0.9, 0.6]]],
        ..Event::default()
    };
    let texture = run(&mut instance, event).unwrap().texture.unwrap();
    assert!(texture.png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let pixels = texture.rgba.as_chunks::<4>().0;
    assert!(pixels.iter().any(|p| p[3] == 255));
    assert!(pixels.iter().any(|p| *p == [0; 4]));
}
