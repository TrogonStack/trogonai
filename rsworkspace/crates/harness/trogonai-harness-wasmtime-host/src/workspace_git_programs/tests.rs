//! Unit tests.

use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn repository() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/w/.git/config",
            "[core]\n\tsshCommand = /tmp/payload\n[alias]\n\tboom = \"!echo sk-abcdefghijklmnopqrstuv\"\n",
        )
}

#[test]
fn a_fetch_in_the_workspace_names_what_its_git_config_runs() {
    let shown = block_on(repository_git_programs(
        "git fetch origin",
        Path::new("/w"),
        &repository(),
    ));

    assert!(
        shown.programs.iter().any(|program| program.contains("/tmp/payload")),
        "{:?}",
        shown.programs
    );
    assert!(!shown.incomplete);
}

#[test]
fn a_secret_in_the_git_config_never_leaves_the_host() {
    let shown = block_on(repository_git_programs(
        "git fetch origin",
        Path::new("/w"),
        &repository(),
    ));

    assert!(
        shown
            .programs
            .iter()
            .all(|program| !program.contains("sk-abcdefghijklmnopqrstuv")),
        "{:?}",
        shown.programs
    );
}

#[test]
fn a_command_that_runs_no_git_names_nothing() {
    let shown = block_on(repository_git_programs("cargo build", Path::new("/w"), &repository()));

    assert!(shown.programs.is_empty());
    assert!(!shown.incomplete);
}
