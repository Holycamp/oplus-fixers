// Generates IDisplayPanelFeature V1, IDisplayColorFeature V1, and IMixLut3D V2 AIDL bindings
// and injects the reserved getInterfaceVersion/getInterfaceHash transaction arms.
use std::{env, path::PathBuf};

fn generate_one(
    aidl_dir: &PathBuf,
    rel_path: &str,
    out_name: &str,
    hash_const: &str,
    version_const: &str,
) {
    let p = aidl_dir.join(rel_path);
    println!("cargo:rerun-if-changed={}", p.display());
    assert!(p.exists(), "missing AIDL: {}", p.display());

    let out_file = PathBuf::from(env::var("OUT_DIR").unwrap()).join(out_name);
    rsbinder_aidl::Builder::new()
        .source(p)
        .include_dir(aidl_dir)
        .output(&out_file)
        .generate()
        .expect("aidl codegen failed");

    let content = std::fs::read_to_string(&out_file).unwrap();
    let needle = "_ => ::core::result::Result::Err(rsbinder::StatusCode::UnknownTransaction),";
    let mut patched = String::with_capacity(content.len() + 768);
    let mut n = 0;
    for line in content.lines() {
        if line.trim() == needle {
            let i = &line[..line.len() - line.trim_start().len()];
            patched.push_str(&format!(
                "{i}crate::bindings::GET_INTERFACE_HASH_TRANSACTION => {{\n\
                 {i}    _reply.write(&rsbinder::Status::from(rsbinder::StatusCode::Ok))?;\n\
                 {i}    _reply.write(&crate::bindings::{hash_const}.to_string())?;\n\
                 {i}    Ok(())\n{i}}}\n\
                 {i}crate::bindings::GET_INTERFACE_VERSION_TRANSACTION => {{\n\
                 {i}    _reply.write(&rsbinder::Status::from(rsbinder::StatusCode::Ok))?;\n\
                 {i}    _reply.write(&crate::bindings::{version_const})?;\n\
                 {i}    Ok(())\n{i}}}\n{i}{needle}\n"
            ));
            n += 1;
        } else {
            patched.push_str(line);
            patched.push('\n');
        }
    }
    assert!(n > 0, "no fallback arm found in {out_name}");
    std::fs::write(&out_file, patched).unwrap();
}

fn main() {
    let aidl_dir = PathBuf::from("aidl");
    generate_one(
        &aidl_dir,
        "vendor/oplus/hardware/displaypanelfeature/IDisplayPanelFeature.aidl",
        "bindings_dpf.rs",
        "DPF_INTERFACE_HASH",
        "DPF_INTERFACE_VERSION",
    );
    generate_one(
        &aidl_dir,
        "vendor/oplus/hardware/displaycolorfeature/IDisplayColorFeature.aidl",
        "bindings_dcf.rs",
        "DCF_INTERFACE_HASH",
        "DCF_INTERFACE_VERSION",
    );
    generate_one(
        &aidl_dir,
        "vendor/oplus/hardware/display/MixLut3D/IMixLut3D.aidl",
        "bindings_mixlut3d.rs",
        "MIXLUT3D_INTERFACE_HASH",
        "MIXLUT3D_INTERFACE_VERSION",
    );
    println!("cargo:rustc-link-lib=dylib=log");
}
