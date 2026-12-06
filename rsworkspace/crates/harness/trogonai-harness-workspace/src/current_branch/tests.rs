use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

#[test]
fn current_branch_parses_only_bounded_local_branch_refs() {
    assert_eq!(parse_head("ref: refs/heads/main\n"), Some("main".to_owned()));
    assert_eq!(
        parse_head("ref: refs/heads/feature/media-ui\n"),
        Some("feature/media-ui".to_owned())
    );
    assert!(parse_head("0123456789abcdef0123456789abcdef01234567\n").is_none());
    assert!(parse_head("ref: refs/tags/v1\n").is_none());
    assert!(parse_head("ref: refs/heads/bad\x1b[31m\n").is_none());
    assert!(parse_head(&format!("ref: refs/heads/{}\n", "x".repeat(256))).is_none());
}

#[test]
fn current_branch_reads_nested_worktree_head_without_spawning_git() {
    let files = MemoryFileSystem::new()
        .with_directory("/repo/src/nested")
        .with_file("/repo/.git/HEAD", "ref: refs/heads/feature/media-ui\n");
    let branch = block_on(read_current_branch(&files, Path::new("/repo/src/nested"))).expect("branch");
    assert_eq!(branch, "feature/media-ui");
}

#[test]
fn current_branch_follows_a_linked_worktree_gitdir_file() {
    let files = MemoryFileSystem::new()
        .with_file("/workspace/.git", "gitdir: ../git-data/worktrees/workspace\n")
        .with_file(
            "/git-data/worktrees/workspace/HEAD",
            "ref: refs/heads/worktree-branch\n",
        );
    let branch = block_on(read_current_branch(&files, Path::new("/workspace"))).expect("branch");
    assert_eq!(branch, "worktree-branch");
}

#[test]
fn current_branch_rejects_missing_detached_malformed_oversized_and_symlinked_metadata() {
    let files = MemoryFileSystem::new().with_directory("/repo/.git");
    assert!(block_on(read_current_branch(&files, Path::new("/repo"))).is_none());

    let files = MemoryFileSystem::new()
        .with_directory("/repo/.git")
        .with_file("/repo/.git/HEAD", "0123456789abcdef\n");
    assert!(block_on(read_current_branch(&files, Path::new("/repo"))).is_none());

    let files = MemoryFileSystem::new()
        .with_directory("/repo/.git")
        .with_file("/repo/.git/HEAD", "ref: refs/tags/v1\n");
    assert!(block_on(read_current_branch(&files, Path::new("/repo"))).is_none());

    let files = MemoryFileSystem::new().with_directory("/repo/.git").with_file(
        "/repo/.git/HEAD",
        format!("ref: refs/heads/{}", "x".repeat(GIT_METADATA_FILE_BYTES + 1)),
    );
    assert!(block_on(read_current_branch(&files, Path::new("/repo"))).is_none());

    let files = MemoryFileSystem::new()
        .with_directory("/linked/actual-git")
        .with_file("/linked/actual-git/HEAD", "ref: refs/heads/symlinked\n")
        .with_link("/linked/.git", "/linked/actual-git");
    assert!(block_on(read_current_branch(&files, Path::new("/linked"))).is_none());
}
