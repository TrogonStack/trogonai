use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    path::PathBuf,
    process::Command,
};

mod constants;

pub use constants::CONTRACT;

pub fn workflow_descriptor() -> io::Result<PathBuf> {
    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-env-changed=WORKFLOW_PROTO_DESCRIPTOR")?;
    let manifest = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let root = manifest.join("../../../..");
    if let Some(path) = cargo_var("WORKFLOW_PROTO_DESCRIPTOR") {
        let path = PathBuf::from(path);
        let path = if path.is_file() { path } else { root.join(path) };
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
        return Ok(path);
    }

    writeln!(directives, "cargo:rerun-if-env-changed=BUF")?;
    for source in [CONTRACT, "buf.yaml", "buf.lock"] {
        let path = root.join("proto").join(source);
        writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
    }

    let proto = format!("proto/{CONTRACT}");
    let descriptor = output_directory()?.join("workflow.binpb");
    let path = env::current_dir()?.join(descriptor);
    let buf = cargo_var("BUF").unwrap_or_else(|| "buf".into());
    let status = Command::new(buf)
        .current_dir(root)
        .args(["build", "proto", "--path", &proto, "--as-file-descriptor-set", "-o"])
        .arg(&path)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Buf could not build the Workflow descriptor"));
    }
    Ok(path)
}

pub fn output_directory() -> io::Result<PathBuf> {
    env_var("OUT_DIR").map(PathBuf::from)
}

fn env_var(name: &str) -> io::Result<OsString> {
    cargo_var(name).ok_or_else(|| io::Error::other(format!("{name} is required to build Workflow")))
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "Build scripts read the environment supplied by Cargo and Bazel."
    )
)]
fn cargo_var(name: &str) -> Option<OsString> {
    env::var_os(name)
}
