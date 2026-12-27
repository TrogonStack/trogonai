//! The two hosts a test can give its worker.

use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use trogon_std::env::{ReadEnv as _, SystemEnv};

use crate::constants::{FAKE_HOST_ARGS, FAKE_MAX_RUNNING, KERNELS_ENV_VAR};
use crate::support::TestResult;

/// Options of a worker that starts `fake_host_tests::fake_host` as its host. `prepare` tells it how to behave.
///
/// A host gets no environment, so a script sets the one variable that turns the test binary into a host. The binary
/// prints to stdout on its own, so the protocol goes over descriptor 3.
pub(crate) fn fake(folder: &Path, prepare: &str) -> TestResult<Vec<OsString>> {
    let script = folder.join("host");
    let this = std::env::current_exe()?;
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n{FAKE_HOST_ARGS}=\"$*\" exec '{}' --exact fake_host_tests::fake_host --nocapture 3>&1 1>/dev/null\n",
            this.display()
        ),
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
    let digest = format!("sha256:{}", "0".repeat(64));
    Ok(vec![
        "--host-binary".into(),
        script.into(),
        "--kernels".into(),
        folder.into(),
        "--kernels-sha256".into(),
        digest.into(),
        "--cache-dir".into(),
        folder.join("cache").into(),
        format!("--prepare={prepare}").into(),
        "--max-running-per-sandbox".into(),
        FAKE_MAX_RUNNING.to_string().into(),
    ])
}

/// Options of a worker with the real host, which Cargo puts next to the worker, and the operator's kernel set. All
/// tests share one cache, so the base is built once.
pub(crate) fn real() -> TestResult<Vec<OsString>> {
    let kernels = SystemEnv
        .var_os(KERNELS_ENV_VAR)
        .map(PathBuf::from)
        .ok_or_else(|| format!("set {KERNELS_ENV_VAR} to a kernel set folder"))?;
    let worker = Path::new(env!("CARGO_BIN_EXE_trogon-sandbox-wasmkernel-worker"));
    let host = worker.with_file_name("trogon-sandbox-wasmkernel-host");
    if !host.exists() {
        return Err("build it first: cargo build -p trogon-sandbox-wasmkernel-host".into());
    }
    let sums = Command::new("sh")
        .args(["-c", "sha256sum <\"$1\" 2>/dev/null || shasum -a 256 <\"$1\"", "sh"])
        .arg(kernels.join("SHA256SUMS"))
        .output()?;
    let digest = String::from_utf8(sums.stdout)?;
    let digest = digest.split(' ').next().ok_or("no digest")?;
    let cache = worker.with_file_name("wasmkernel-worker-test-cache");
    Ok(vec![
        "--host-binary".into(),
        host.into(),
        "--kernels".into(),
        kernels.into(),
        "--kernels-sha256".into(),
        format!("sha256:{digest}").into(),
        "--cache-dir".into(),
        cache.into(),
    ])
}
