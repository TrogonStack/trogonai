use std::{
    error::Error,
    io::{self, Write},
    path::{Path, PathBuf},
};

fn main() -> Result<(), Box<dyn Error>> {
    let root = PathBuf::from("../../../../proto");
    let inputs = ["common", "lifecycle", "proof", "journal", "report", "service", "target"]
        .map(|name| root.join(format!("trogonai/verification/v1alpha1/{name}.proto")));
    for input in &inputs {
        writeln!(io::stdout().lock(), "cargo:rerun-if-changed={}", input.display())?;
    }
    let mut config = prost_build::Config::new();
    config
        .boxed(".trogonai.verification.v1alpha1.Decision.outcome.accepted")
        .boxed(".trogonai.verification.v1alpha1.ReportRecord.outcome.accepted")
        .type_attribute(".", "#[derive(serde::Serialize, serde::Deserialize)]")
        .message_attribute(".", "#[serde(default, deny_unknown_fields)]")
        .enum_attribute(".", "#[serde(rename_all = \"snake_case\")]");
    let descriptors = if let Some(path) = descriptor()? {
        config
            .file_descriptor_set_path(path)
            .skip_protoc_run()
            .load_fds(&inputs, &[root])?
    } else {
        protox::compile(inputs, [root])?
    };
    config.compile_fds(descriptors)?;
    Ok(())
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(std_env_access, reason = "Bazel supplies the descriptor file to the build script.")
)]
fn descriptor() -> io::Result<Option<PathBuf>> {
    writeln!(
        io::stdout().lock(),
        "cargo:rerun-if-env-changed=VERIFICATION_PROTO_DESCRIPTOR"
    )?;
    let Some(path) = std::env::var_os("VERIFICATION_PROTO_DESCRIPTOR") else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let path = if path.is_file() {
        path
    } else {
        Path::new("../../../..").join(path)
    };
    writeln!(io::stdout().lock(), "cargo:rerun-if-changed={}", path.display())?;
    Ok(Some(path))
}
