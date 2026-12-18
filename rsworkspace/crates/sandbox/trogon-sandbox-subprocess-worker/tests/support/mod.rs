#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    reason = "test support may fail loudly"
)]

use std::path::PathBuf;
use std::sync::OnceLock;

use trogon_std::env::{ReadEnv as _, SystemEnv};

/// Set (to any value) to make a missing `bwrap` fail the real-bubblewrap tests
/// instead of skipping them, as `TROGONAI_REQUIRE_TOOL_COMPONENTS` does for the
/// harness tool components.
const REQUIRE_BWRAP: &str = "TROGONAI_REQUIRE_BWRAP";

/// The host's `bwrap`. A host without it skips the calling test with a message
/// on stderr, or fails it when `TROGONAI_REQUIRE_BWRAP` is set, so a run that
/// was meant to exercise the sandbox cannot pass without doing so.
#[allow(dead_code)]
pub fn bwrap() -> Option<PathBuf> {
    resolve_bwrap(which::which("bwrap").ok(), SystemEnv.var(REQUIRE_BWRAP).is_ok())
}

/// `bwrap()` with the host lookup and the requirement passed in.
#[allow(dead_code)]
pub fn resolve_bwrap(found: Option<PathBuf>, required: bool) -> Option<PathBuf> {
    if found.is_none() {
        if required {
            panic!("{REQUIRE_BWRAP} is set but `bwrap` is not on PATH");
        }
        eprintln!("skipping: no `bwrap` on PATH (set {REQUIRE_BWRAP}=1 to fail instead)");
    }
    found
}

/// The host's `python3`, only from a directory every lease mounts. `PATH` can
/// name one under a home directory, which a lease cannot see.
#[allow(dead_code)]
pub fn guest_visible_python() -> Option<PathBuf> {
    which::which_in("python3", Some("/usr/bin:/bin"), "/").ok()
}

/// An absolute path for a binary Cargo or Bazel names. Bazel hands tests a
/// path relative to the runfiles root, which a child started from another
/// directory cannot resolve.
#[allow(dead_code)]
pub fn absolute(path: &str) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(path)
}

/// The egress proxy binary: `SANDBOX_EGRESS_PROXYD` when set, the one Bazel
/// names, or else the one Cargo builds and reports, built once per test binary.
#[allow(dead_code)]
pub fn proxy_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    static PROXY: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    Ok(PROXY
        .get_or_init(|| find_proxy_binary().map_err(|error| error.to_string()))
        .clone()?)
}

#[allow(dead_code)]
fn find_proxy_binary() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Ok(path) = SystemEnv.var("SANDBOX_EGRESS_PROXYD") {
        return Ok(PathBuf::from(path));
    }
    if let Some(path) = option_env!("EGRESS_PROXYD_BIN") {
        return Ok(absolute(path)?);
    }
    // Only Cargo reaches this, and Bazel does not set CARGO at compile time.
    // Cargo names the executable it built, since where the test binary sits
    // says nothing about where the other binaries go.
    let output = std::process::Command::new(option_env!("CARGO").unwrap_or("cargo"))
        .args([
            "build",
            "--message-format=json-render-diagnostics",
            "-p",
            "trogon-sandbox-egress-proxy",
            "--bin",
            "trogon-sandbox-egress-proxyd",
        ])
        .stderr(std::process::Stdio::inherit())
        .output()?;
    if !output.status.success() {
        return Err("building trogon-sandbox-egress-proxyd failed".into());
    }
    String::from_utf8(output.stdout)?
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|message| message["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| "cargo reported no trogon-sandbox-egress-proxyd executable".into())
}
