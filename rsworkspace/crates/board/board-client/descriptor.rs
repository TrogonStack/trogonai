use std::{env, io, path::PathBuf, process::Command};

pub const CONTRACT: &str = "board/v1/board.proto";

pub fn board_descriptor() -> io::Result<PathBuf> {
    println!("cargo:rerun-if-env-changed=BOARD_PROTO_DESCRIPTOR");
    let manifest = PathBuf::from(env_var("CARGO_MANIFEST_DIR")?);
    let root = manifest.join("../../../..");
    if let Some(path) = env::var_os("BOARD_PROTO_DESCRIPTOR") {
        let path = PathBuf::from(path);
        let path = if path.is_file() { path } else { root.join(path) };
        println!("cargo:rerun-if-changed={}", path.display());
        return Ok(path);
    }

    println!("cargo:rerun-if-env-changed=BUF");
    for source in [CONTRACT, "buf.yaml", "buf.lock"] {
        let path = root.join("proto").join(source);
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let proto = format!("proto/{CONTRACT}");
    let descriptor = PathBuf::from(env_var("OUT_DIR")?).join("board.binpb");
    let path = env::current_dir()?.join(descriptor);
    let buf = env::var_os("BUF").unwrap_or_else(|| "buf".into());
    let status = Command::new(buf)
        .current_dir(root)
        .args(["build", "proto", "--path", &proto, "--as-file-descriptor-set", "-o"])
        .arg(&path)
        .status()?;
    if !status.success() {
        return Err(io::Error::other("Buf could not build the Board descriptor"));
    }
    Ok(path)
}

fn env_var(name: &str) -> io::Result<std::ffi::OsString> {
    env::var_os(name).ok_or_else(|| io::Error::other(format!("{name} is required to build Board")))
}
