//! `cargo:rerun-if-changed` on `HEAD` and on the ref it points at is what
//! keeps the stamp honest across commits: without it a revision baked into
//! one build survives in a cached artifact long after the checkout moved on,
//! and the header would name a commit the binary is not built from, which is
//! worse than naming none.

#![allow(
    clippy::disallowed_types,
    reason = "wasm-host-guard bans processes in the component; this build script runs git on the build host"
)]

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the environment Cargo and Bazel hand it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();

    // The explicit release stamp takes precedence over the detected revision in BUILD_REVISION.
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_AGENT_GIT_COMMIT")?;
    writeln!(directives, "cargo:rerun-if-env-changed=TROGONAI_BAZEL_GIT_COMMIT")?;
    let revision = match std::env::var("TROGONAI_BAZEL_GIT_COMMIT") {
        // Bazel tracks the workspace status outside the sandbox.
        Ok(revision) => revision,
        Err(_) => {
            for path in git_watch_paths() {
                writeln!(directives, "cargo:rerun-if-changed={}", path.display())?;
            }
            read_git_commit()
        }
    };
    writeln!(
        directives,
        "cargo:rustc-env=TROGONAI_AGENT_GIT_COMMIT_DETECTED={revision}"
    )
}

fn read_git_commit() -> String {
    let Ok(output) = Command::new("git").args(["rev-parse", "--short=12", "HEAD"]).output() else {
        return "unknown".to_owned();
    };
    if !output.status.success() {
        return "unknown".to_owned();
    }
    let revision = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if revision.is_empty() {
        return "unknown".to_owned();
    }
    revision
}

fn git_watch_paths() -> Vec<PathBuf> {
    let Ok(output) = Command::new("git")
        .args(["rev-parse", "--git-dir", "--symbolic-full-name", "HEAD"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut lines = text.lines();
    let (Some(git_dir), Some(head_ref)) = (lines.next(), lines.next()) else {
        return Vec::new();
    };
    let git_dir = Path::new(git_dir.trim());
    let head = git_dir.join("HEAD");
    let mut paths = vec![head];
    let resolved = git_dir.join(head_ref.trim());
    if resolved.exists() {
        paths.push(resolved);
    }
    paths
}
