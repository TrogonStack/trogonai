use futures_executor::block_on;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;

fn runtime(files: Arc<MemoryFileSystem>) -> StatuslineIdentityRuntime {
    let host_files: Arc<dyn FileSystem> = files;
    StatuslineIdentityRuntime::new(host_files, true)
}

#[test]
fn workspace_statusline_identity_refreshes_branch_and_detached_head() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_file("/workspace/.git/HEAD", "ref: refs/heads/main\n"),
        );
        let root = "/workspace";
        let mut runtime = runtime(files.clone());

        let snapshot = runtime.refresh(root).await;
        assert_eq!(snapshot.workspace_label, root);
        assert_eq!(snapshot.git_branch.as_deref(), Some("main"));

        files
            .write(Path::new("/workspace/.git/HEAD"), b"ref: refs/heads/refreshed-branch\n")
            .await
            .expect("rewrite head");
        let snapshot = runtime.refresh(root).await;
        assert_eq!(snapshot.git_branch.as_deref(), Some("refreshed-branch"));

        files
            .write(
                Path::new("/workspace/.git/HEAD"),
                b"0123456789abcdef0123456789abcdef01234567\n",
            )
            .await
            .expect("write detached head");
        let snapshot = runtime.refresh(root).await;
        assert_eq!(snapshot.git_branch.as_deref(), Some("detached:0123456789ab"));
    });
}

#[test]
fn workspace_statusline_identity_resolves_worktree_gitdir_files() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_file("/workspace/.git", "gitdir: ../git-data/worktrees/active\n")
                .with_directory("/git-data/worktrees/active")
                .with_file("/git-data/worktrees/active/HEAD", "ref: refs/heads/worktree-branch\n"),
        );
        let mut runtime = runtime(files);

        let snapshot = runtime.refresh("/workspace").await;
        assert_eq!(snapshot.git_branch.as_deref(), Some("worktree-branch"));
    });
}

#[test]
fn workspace_statusline_identity_finds_a_repository_above_the_working_directory() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/repo")
                .with_file("/repo/.git/HEAD", "ref: refs/heads/parent-repo\n")
                .with_directory("/repo/packages/app"),
        );
        let root = "/repo/packages/app";
        let mut runtime = runtime(files);

        let snapshot = runtime.refresh(root).await;
        assert_eq!(snapshot.workspace_label, root);
        assert_eq!(snapshot.git_branch.as_deref(), Some("parent-repo"));
    });
}

#[test]
fn workspace_statusline_identity_handles_non_git_and_hostile_paths() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/unsafe-\x1b[31m-workspace")
                .with_file("/unsafe-\x1b[31m-workspace/.git", "not a Git directory\n"),
        );
        let root = "/unsafe-\x1b[31m-workspace";
        let mut runtime = runtime(files);

        let snapshot = runtime.refresh(root).await;
        assert!(snapshot.git_branch.is_none());
        assert!(!snapshot.workspace_label.contains('\x1b'));
        assert!(snapshot.workspace_label.contains("\\x1b"));
    });
}

#[test]
fn workspace_statusline_identity_rejects_malformed_detached_head() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_file("/workspace/.git/HEAD", "not-a-commit\x1b[31m\n"),
        );
        let mut runtime = runtime(files);

        let snapshot = runtime.refresh("/workspace").await;
        assert!(snapshot.git_branch.is_none());
    });
}

#[test]
fn workspace_statusline_identity_represents_the_filesystem_root() {
    block_on(async {
        let files = Arc::new(MemoryFileSystem::new());
        let mut runtime = runtime(files);
        let root = Path::new("/").to_string_lossy().into_owned();

        let snapshot = runtime.refresh(&root).await;
        assert_eq!(snapshot.workspace_label, root);
    });
}

#[test]
fn workspace_statusline_disabled_refresh_preserves_cached_identity() {
    block_on(async {
        let files = Arc::new(
            MemoryFileSystem::new()
                .with_directory("/workspace")
                .with_file("/workspace/.git/HEAD", "ref: refs/heads/main\n"),
        );
        let root = "/workspace";
        let mut runtime = runtime(files.clone());

        let initial = runtime.refresh(root).await;
        assert_eq!(initial.git_branch.as_deref(), Some("main"));

        runtime.set_enabled(false);
        files
            .write(
                Path::new("/workspace/.git/HEAD"),
                b"ref: refs/heads/changed-while-disabled\n",
            )
            .await
            .expect("rewrite head");
        let disabled = runtime.refresh(root).await;
        assert!(disabled.workspace_label.is_empty());
        assert!(disabled.git_branch.is_none());
        assert_eq!(runtime.workspace_root, root);
        assert_eq!(runtime.branch_label, "main");

        runtime.set_enabled(true);
        let reenabled = runtime.refresh(root).await;
        assert_eq!(reenabled.git_branch.as_deref(), Some("changed-while-disabled"));
    });
}
