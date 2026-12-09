//! A link that switches layers (`/S /SetOCGState`): written into `/State`, read back as the
//! same steps, unchanged by an edit that only moves it, and applied to the document's state by
//! the reader. A link in a layer disappears with it.

use reader_core::layers::{LayerId, OcgStateOp as CoreOp};
use reader_core::outline::LinkTarget as CoreTarget;
use reader_core::Document;
use reader_ops::edit::links::{self, LinkSpec, LinkTarget, OcgStateOp};
use reader_ops::edit::{self, EditDoc, SaveOptions, layers};

fn save(d: &EditDoc) -> Vec<u8> {
    d.to_bytes(&SaveOptions::default()).unwrap()
}

#[test]
fn a_link_switches_layers_and_reads_back() {
    let mut d = edit::new_blank(1, [612.0, 792.0]).unwrap();
    let sea = layers::add_layer(&mut d, &layers::LayerSpec { name: "Sea".into(), visible: true, ..Default::default() }).unwrap();
    let fog = layers::add_layer(&mut d, &layers::LayerSpec { name: "Fog".into(), visible: false, ..Default::default() }).unwrap();
    let target = LinkTarget::SetOcgState { ops: vec![OcgStateOp::Toggle(vec![sea]), OcgStateOp::On(vec![fog])], preserve_rb: false };
    let mut spec = LinkSpec::new([72.0, 72.0, 200.0, 100.0], target.clone());
    spec.ocg = Some(sea);
    let link = links::add(&mut d, 0, &spec).unwrap();

    // Read back: the same steps and `/PreserveRB`.
    let read = links::spec_of(&d, 0, link).unwrap();
    assert_eq!(read.target, target, "the layer switch round-trips");

    // An edit that only moves the box keeps the switch.
    let mut moved = read.clone();
    moved.rect = [80.0, 90.0, 220.0, 120.0];
    links::edit(&mut d, 0, link, &moved).unwrap();
    assert_eq!(links::spec_of(&d, 0, link).unwrap().target, target, "a box edit keeps the switch");

    // One that names other layers changes it.
    let mut switched = links::spec_of(&d, 0, link).unwrap();
    switched.target = LinkTarget::SetOcgState { ops: vec![OcgStateOp::Off(vec![fog])], preserve_rb: true };
    links::edit(&mut d, 0, link, &switched).unwrap();
    assert_eq!(links::spec_of(&d, 0, link).unwrap().target, switched.target, "an edit changes the layers");

    // Put the intended switch back for the reader.
    switched.target = target.clone();
    links::edit(&mut d, 0, link, &switched).unwrap();
    let doc = Document::from_bytes(save(&d), None).unwrap();

    let snap = doc.layer_snapshot().expect("layers");
    let sea_id = snap.catalog.resolve_name_or_id("Sea").unwrap();
    let fog_id = snap.catalog.resolve_name_or_id("Fog").unwrap();
    assert!(snap.is_visible(sea_id) && !snap.is_visible(fog_id), "Sea starts shown and Fog hidden");

    let action = doc
        .links(0)
        .into_iter()
        .find_map(|l| match l.target {
            CoreTarget::SetOcgState(a) => Some(a),
            _ => None,
        })
        .expect("a layer-switch link");
    assert!(!action.preserve_rb);
    assert_eq!(action.ops, vec![CoreOp::Toggle(vec![LayerId::new(sea.num, sea.gn)]), CoreOp::On(vec![LayerId::new(fog.num, fog.gn)])]);

    assert!(doc.apply_set_ocg_state(&action));
    let snap = doc.layer_snapshot().unwrap();
    assert!(!snap.is_visible(sea_id) && snap.is_visible(fog_id), "toggle Sea hides it and on Fog shows it");
    // The link is in Sea (`/OC`): the layer it switched off hides it too.
    assert!(doc.links(0).iter().all(|l| !matches!(l.target, CoreTarget::SetOcgState(_))), "the link in the layer that turned off is hidden");
}
