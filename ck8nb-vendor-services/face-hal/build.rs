use std::path::{Path, PathBuf};

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("read aidl dir") {
        let path = entry.expect("aidl entry").path();
        if path.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "aidl") {
            out.push(path);
        }
    }
}

fn main() {
    let out_dir = std::env::var("OUT_DIR").unwrap();
    let mut files = Vec::new();
    collect(Path::new("aidl"), &mut files);
    files.sort();

    // IFace and ISession must answer getInterfaceVersion() = 2 (matches the VINTF manifest);
    // the framework calls it before creating a session. version() only applies to single files.
    let mut builder = rsbinder_aidl::Builder::new().include_dir("aidl");
    for file in files {
        let versioned = file.ends_with("face/IFace.aidl") || file.ends_with("face/ISession.aidl");
        builder = builder.source(file);
        if versioned {
            builder = builder.version(2);
        }
    }
    builder
        .output(PathBuf::from(out_dir).join("face_aidl.rs"))
        .generate()
        .expect("failed to generate face AIDL bindings");
    println!("cargo:rerun-if-changed=aidl");
}
