//! The one way a test in this crate names the `trogonai-tui` binary it launches.
//!
//! A binary built without the file-tool components exits at start-up, so a
//! test that launches it waits out its screen timeout and reports a dead pane
//! instead of the missing prerequisite. The tests that launch it carry
//! `#[cfg_attr(trogonai_missing_tool_components, ignore = "..")]`, which turns
//! that into a skip; one that also needs a controlling terminal names
//! `trogonai_ignore_terminal_tests` instead, which covers both. A launching test
//! that lacks the attribute reaches [`path`] (or
//! `terminal_acceptance::agent_binary`, which makes the same check) and fails at
//! once with the reason and the fix. `launch_entry_point.rs` fails any test file
//! that names the binary some other way.

#![allow(clippy::expect_used)]

use std::sync::LazyLock;

/// The absolute path of the binary under test, or a panic naming the missing
/// components.
///
/// Bazel names it relative to the directory the test starts in, which does not
/// resolve for a child given another working directory.
pub fn path() -> &'static str {
    static PATH: LazyLock<String> = LazyLock::new(|| {
        std::path::absolute(env!("CARGO_BIN_EXE_trogonai-tui"))
            .expect("the binary path resolves against the working directory")
            .into_os_string()
            .into_string()
            .expect("the binary path is UTF-8")
    });
    if cfg!(trogonai_missing_tool_components) {
        panic!(
            "this test launches trogonai-tui, which needs the file-tool components: run \
             `mise run harness:file-tool-components`, and mark the test \
             `#[cfg_attr(trogonai_missing_tool_components, ignore = \"needs the tool components\")]` \
             so a build without them skips it"
        );
    }
    &PATH
}
