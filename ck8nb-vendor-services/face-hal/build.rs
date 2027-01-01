// Generates the android.hardware.biometrics.face AIDL bindings (all packages
// under aidl/ are walked into one combined bindings.rs) and injects the
// reserved getInterfaceVersion/getInterfaceHash transaction arms before the
// UnknownTransaction fallback arm, mirroring perf-hal's build.rs.
use std::{env, path::PathBuf};

fn main() {
    let aidl_dir = PathBuf::from("aidl");
    let out_file = PathBuf::from(env::var("OUT_DIR").unwrap()).join("bindings.rs");

    rsbinder_aidl::Builder::new()
        .source(aidl_dir.clone())
        .output(&out_file)
        .generate()
        .expect("failed to generate face AIDL bindings");

    println!("cargo:rerun-if-changed=aidl");

    let content = std::fs::read_to_string(&out_file).unwrap();
    let needle = "_ => ::core::result::Result::Err(rsbinder::StatusCode::UnknownTransaction),";
    let mut patched = String::with_capacity(content.len() + 1024);
    let mut n = 0;
    for line in content.lines() {
        if line.trim() == needle {
            let i = &line[..line.len() - line.trim_start().len()];
            patched.push_str(&format!(
                "{i}crate::bindings::GET_INTERFACE_HASH_TRANSACTION => {{\n\
                 {i}    _reply.write(&rsbinder::Status::from(rsbinder::StatusCode::Ok))?;\n\
                 {i}    _reply.write(&crate::bindings::INTERFACE_HASH.to_string())?;\n\
                 {i}    Ok(())\n{i}}}\n\
                 {i}crate::bindings::GET_INTERFACE_VERSION_TRANSACTION => {{\n\
                 {i}    _reply.write(&rsbinder::Status::from(rsbinder::StatusCode::Ok))?;\n\
                 {i}    _reply.write(&crate::bindings::INTERFACE_VERSION)?;\n\
                 {i}    Ok(())\n{i}}}\n{i}{needle}\n"));
            n += 1;
        } else {
            patched.push_str(line);
            patched.push('\n');
        }
    }
    assert!(n > 0, "no fallback arm found in generated bindings");

    std::fs::write(&out_file, patched).unwrap();
    println!("cargo:rustc-link-lib=dylib=log");
}
