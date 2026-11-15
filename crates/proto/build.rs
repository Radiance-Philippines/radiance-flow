//! Generates the Rust types, the tonic stubs and the proto3 JSON (serde, via pbjson) for every .proto under
//! proto/radiance/flow/v1. protoc comes from protoc-bin-vendored, so ribs02 needs no system protoc.
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // protoc goes to the builder directly (Rust 2024 makes env::set_var unsafe).
    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../proto");
    let dir = root.join("radiance/flow/v1");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "proto"))
        .collect();
    files.sort();
    for f in &files {
        println!("cargo:rerun-if-changed={}", f.display());
    }
    let out = PathBuf::from(std::env::var("OUT_DIR")?);
    let descriptor = out.join("flow_descriptor.bin");
    let mut config = tonic_prost_build::Config::new();
    config.protoc_executable(protoc);
    tonic_prost_build::configure()
        .build_server(true)
        .build_client(true)
        .file_descriptor_set_path(&descriptor)
        .compile_with_config(config, &files, &[root])?;
    let set = std::fs::read(&descriptor)?;
    pbjson_build::Builder::new().register_descriptors(&set)?.build(&[".radiance.flow.v1"])?;
    Ok(())
}
