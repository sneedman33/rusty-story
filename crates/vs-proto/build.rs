use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    std::env::set_var("PROTOC", protoc);

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR")?);
    let proto_dir = manifest_dir.join("../../docs/protocol");
    let proto = proto_dir.join("vintage_story_1.22.7.proto");

    println!("cargo:rerun-if-changed={}", proto.display());
    println!(
        "cargo:rerun-if-changed={}",
        proto_dir.join("README.md").display()
    );

    prost_build::Config::new().compile_protos(&[proto], &[proto_dir])?;

    Ok(())
}
