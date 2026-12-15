//! Unit tests.

use std::path::Path;

use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

/// A repository whose git config holds `config`.
fn repository_with(config: &str) -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/.git/config", config)
}

/// A repository whose git config runs an ssh command and holds no secret.
fn repository() -> MemoryFileSystem {
    repository_with("[core]\n\tsshCommand = /tmp/payload\n")
}

/// A repository whose git config runs a program with a secret in it.
fn repository_with_a_secret() -> MemoryFileSystem {
    repository_with("[core]\n\tsshCommand = /tmp/payload\n[alias]\n\tboom = \"!echo sk-abcdefghijklmnopqrstuv\"\n")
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
        &repository_with_a_secret(),
    ));

    assert!(
        shown
            .programs
            .iter()
            .all(|program| !program.contains("sk-abcdefghijklmnopqrstuv")),
        "{:?}",
        shown.programs
    );
    assert!(
        shown.incomplete,
        "an entry with a secret masked no longer says all that it runs"
    );
}

#[test]
fn a_command_that_runs_no_git_names_nothing() {
    let shown = block_on(repository_git_programs("cargo build", Path::new("/w"), &repository()));

    assert!(shown.programs.is_empty());
    assert!(!shown.incomplete);
}
