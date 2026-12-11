fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files = [
        "proto/sbis_invoice_create.proto",
        "proto/service.proto",
        "proto/sbis_contract_create.proto",
    ];
    for f in files {
        println!("cargo:rerun-if-changed={f}");
    }
    std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?);
    let mut c = prost_build::Config::new();
    c.file_descriptor_set_path(
        std::path::PathBuf::from(std::env::var("OUT_DIR")?).join("schema.bin"),
    );
    c.compile_protos(&files, &["proto"])?;
    Ok(())
}
