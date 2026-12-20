//! The built tool components, for the tests that start the agent with them.

use std::path::{Path, PathBuf};

#[path = "../../tool_components/constants.rs"]
mod constants;

/// The directory holding the built components, the one the build script
/// checked: the one `TROGONAI_HARNESS_COMPONENTS_DIR` names, or else the
/// workspace's `target/components`.
///
/// The path is absolute because Bazel names the directory relative to the one
/// the test starts in, and the agent starts in its own workspace.
///
/// # Panics
///
/// When a component is missing. Mark each test that calls this
/// `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`, so a build
/// without them reports it ignored instead.
pub fn directory() -> PathBuf {
    let directory = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
        PathBuf::from,
    );
    let directory = std::path::absolute(directory).expect("the components path resolves");
    let missing = constants::missing_tool_components(&directory);
    assert!(
        missing.is_empty(),
        "{} has no {}; run mise run harness:components",
        directory.display(),
        missing.join(", ")
    );
    directory
}
