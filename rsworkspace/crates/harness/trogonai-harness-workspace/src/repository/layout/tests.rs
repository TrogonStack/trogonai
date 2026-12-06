use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::fixture::with_git_dir;
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InvalidGitFile;

fn found(files: &MemoryFileSystem, start: &str) -> Result<Option<Layout>, InvalidGitFile> {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = crate::DiscoveryCoverage::default();
    let cancel = trogonai_harness_host::CancelToken::new();
    let result = block_on(super::discover(
        &mut ReadContext::new(files, &mut budget, &mut coverage, &cancel),
        Path::new(start),
    ))
    .map_err(|_| InvalidGitFile)?;
    if result.is_none() && coverage.incomplete() {
        Err(InvalidGitFile)
    } else {
        Ok(result)
    }
}

async fn has_own_repository(files: &MemoryFileSystem, path: &Path) -> bool {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = crate::DiscoveryCoverage::default();
    let cancel = trogonai_harness_host::CancelToken::new();
    super::has_own_repository(&mut ReadContext::new(files, &mut budget, &mut coverage, &cancel), path)
        .await
        .unwrap()
}

#[test]
fn discovery_finds_the_innermost_repository_and_the_workspace_prefix() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git").with_directory("/t/repo/a/b");

    let layout = found(&files, "/t/repo/a/b").expect("valid").expect("a repository");
    assert_eq!(layout.worktree_root, Path::new("/t/repo"));
    assert_eq!(layout.git_dir, Path::new("/t/repo/.git"));
    assert_eq!(layout.common_dir, Path::new("/t/repo/.git"));
    assert_eq!(layout.prefix, "a/b");

    let at_root = found(&files, "/t/repo").expect("valid").expect("a repository");
    assert_eq!(at_root.prefix, "");

    assert_eq!(found(&files, "/t"), Ok(None));
}

#[test]
fn discovery_follows_gitdir_files_and_commondir_for_linked_worktrees() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/main/.git")
        .with_file("/t/main/.git/worktrees/wt/HEAD", "ref: refs/heads/feature\n")
        .with_file("/t/main/.git/worktrees/wt/commondir", "../..\n")
        .with_file("/t/wt/.git", "gitdir: ../main/.git/worktrees/wt\n");

    let layout = found(&files, "/t/wt").expect("valid").expect("a repository");
    assert_eq!(layout.worktree_root, Path::new("/t/wt"));
    assert_eq!(layout.git_dir, Path::new("/t/main/.git/worktrees/wt"));
    assert_eq!(layout.common_dir, Path::new("/t/main/.git"));
}

#[test]
fn bad_gitdir_files_are_refused_and_non_git_directories_are_walked_past() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/outer/.git")
        .with_file("/t/bad/.git", "not a pointer\n")
        .with_file("/t/dangling/.git", "gitdir: /t/nowhere\n")
        .with_file("/t/empty/.git", "gitdir:   \n")
        .with_directory("/t/outer/inner/.git");

    assert_eq!(found(&files, "/t/bad"), Err(InvalidGitFile));
    assert_eq!(found(&files, "/t/dangling"), Err(InvalidGitFile));
    assert_eq!(found(&files, "/t/empty"), Err(InvalidGitFile));
    assert!(!block_on(has_own_repository(&files, Path::new("/t/bad"))));

    let layout = found(&files, "/t/outer/inner").expect("valid").expect("a repository");
    assert_eq!(layout.worktree_root, Path::new("/t/outer"));
    assert_eq!(layout.prefix, "inner");
    assert!(block_on(has_own_repository(&files, Path::new("/t/outer"))));
    assert!(!block_on(has_own_repository(&files, Path::new("/t/outer/inner"))));
}

#[test]
fn discovery_accepts_exactly_the_git_directories_git_accepts() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/outer/.git")
        .with_file("/t/outer/no-refs/.git/HEAD", "ref: refs/heads/main\n")
        .with_directory("/t/outer/no-refs/.git/objects")
        .with_file("/t/outer/bad-head/.git/HEAD", "ref: heads/main\n")
        .with_directory("/t/outer/bad-head/.git/objects")
        .with_directory("/t/outer/bad-head/.git/refs");
    let files =
        with_git_dir(files, "/t/detached/.git").with_file("/t/detached/.git/HEAD", format!("{}\n", "a".repeat(40)));
    let files = with_git_dir(files, "/t/spaced/.git").with_file("/t/spaced/.git/HEAD", "ref:\t refs/heads/main\n");

    for start in ["/t/outer/no-refs", "/t/outer/bad-head"] {
        let layout = found(&files, start).expect("valid").expect("a repository");
        assert_eq!(layout.worktree_root, Path::new("/t/outer"), "{start}");
    }
    for start in ["/t/detached", "/t/spaced"] {
        let layout = found(&files, start).expect("valid").expect("a repository");
        assert_eq!(layout.worktree_root, Path::new(start));
    }
}
