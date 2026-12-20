//! Names a file under this crate's `tests/fixtures` for a server the agent starts.
#![allow(clippy::expect_used)]

use std::path::{Path, PathBuf};

/// The fixture `name`, as an absolute path.
///
/// Bazel names the manifest directory relative to the runfiles root, which does
/// not resolve for a server the agent starts from its own workspace. Every crate
/// that includes this sits beside trogonai-harness-cli.
pub fn path(name: &str) -> PathBuf {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate sits in a crates directory");
    std::path::absolute(crates.join("trogonai-harness-cli/tests/fixtures").join(name))
        .expect("the fixture path resolves against the working directory")
}
