fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=proto/eunomia.proto");
    tonic_prost_build::compile_protos("proto/eunomia.proto")?;
    Ok(())
}
