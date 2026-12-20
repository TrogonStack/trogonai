use std::{
    error::Error,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
};

fn main() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from("../../../../proto");
    let inputs = ["common", "proof", "lifecycle", "journal", "report", "target", "service"]
        .map(|name| root.join(format!("trogonai/verification/v1/{name}.proto")));
    for input in &inputs {
        writeln!(io::stdout().lock(), "cargo:rerun-if-changed={}", input.display())?;
    }
    prost_build::Config::new()
        .boxed(".trogonai.verification.v1.Decision.outcome.accepted")
        .boxed(".trogonai.verification.v1.ReportRecord.outcome.accepted")
        .type_attribute(".", "#[derive(serde::Serialize, serde::Deserialize)]")
        .message_attribute(".", "#[serde(default, deny_unknown_fields)]")
        .enum_attribute(".", "#[serde(rename_all = \"snake_case\")]")
        .file_descriptor_set_path(descriptor(&root)?)
        .skip_protoc_run()
        .compile_protos(&inputs, &[root])?;
    Ok(())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "Cargo supplies the output directory and Bazel supplies a descriptor file."
    )
)]
fn descriptor(root: &Path) -> io::Result<PathBuf> {
    writeln!(
        io::stdout().lock(),
        "cargo:rerun-if-env-changed=VERIFICATION_PROTO_DESCRIPTOR"
    )?;
    if let Some(path) = std::env::var_os("VERIFICATION_PROTO_DESCRIPTOR") {
        let path = PathBuf::from(path);
        let path = if path.is_file() {
            path
        } else {
            Path::new("../../../..").join(path)
        };
        writeln!(io::stdout().lock(), "cargo:rerun-if-changed={}", path.display())?;
        return Ok(path);
    }
    let out = std::env::var_os("OUT_DIR").ok_or_else(|| io::Error::other("Cargo did not set OUT_DIR"))?;
    let path = PathBuf::from(out).join("verification.binpb");
    for config in ["buf.yaml", "buf.lock"] {
        writeln!(
            io::stdout().lock(),
            "cargo:rerun-if-changed={}",
            root.join(config).display()
        )?;
    }
    let status = Command::new("buf")
        .current_dir(root)
        .args([
            "build",
            ".",
            "--path",
            "trogonai/verification/v1",
            "--as-file-descriptor-set",
            "-o",
        ])
        .arg(&path)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Buf could not build the verification descriptor"));
    }
    Ok(path)
}
