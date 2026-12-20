// The renderer accepts only registered modules. Compile the full set here, including the
// shared lens, so a web build needn't carry a WGSL parser in its foreground module.
fn main() {
    for asset in [
        "contour/deposit",
        "contour/material",
        "reading-lens/lens",
        "handwriting/deposit",
        "handwriting/material",
    ] {
        let path = format!("../plugins/examples/{asset}.wgsl");
        println!("cargo:rerun-if-changed={path}");
        let source = std::fs::read_to_string(&path).unwrap();
        let module = naga::front::wgsl::parse_str(&source)
            .unwrap_or_else(|e| panic!("{}", e.emit_to_string(&source)));
        naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::empty(),
        )
        .validate(&module)
        .unwrap();
    }
}
