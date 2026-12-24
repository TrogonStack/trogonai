#![allow(clippy::expect_used, clippy::panic)]
//! Child worktrees made, inspected and removed by the real git.
//!
//! The process seam here is a plain `std::process` runner rather than the
//! native host: the native host crate depends on this one, and every claim
//! below is about what git does with the commands this crate builds, not
//! about how a host spawns them. Git reads no configuration from the machine
//! the test runs on, so only the fixture repository's own config is in play.

#![cfg(all(unix, not(target_arch = "wasm32")))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{
    Command, ExitStatus, OutputCompleteness, ParentEnvironment, ProcessError, ProcessOutput, ProcessSpawn,
};
use trogonai_harness_workspace::TRUSTED_GIT_PROGRAMS;
use trogonai_harness_workspace::worktree::{
    AgentHome, Cleanup, ProvisionedWorktree, WorktreeChildId, WorktreePlan, changes, preflight, provision,
    remove_if_unchanged, restore,
};

struct Fixture {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
    agent_home: PathBuf,
    git: PathBuf,
}

impl Fixture {
    /// A fixture with an empty `work` directory, or `None` on a machine with
    /// no trusted git.
    fn empty() -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-worktree-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let work = root.join("work");
        let home = root.join("home");
        let agent_home = root.join("agent");
        for dir in [&work, &home, &agent_home] {
            fs::create_dir_all(dir).expect("fixture directory");
        }
        let root = fs::canonicalize(root).expect("fixture root resolves");
        Some(Self {
            work: root.join("work"),
            home: root.join("home"),
            agent_home: root.join("agent"),
            root,
            git,
        })
    }

    /// A repository with one commit holding `tracked.txt`.
    fn committed() -> Option<Self> {
        let fixture = Self::empty()?;
        fixture.git_in(&fixture.work, &["init", "-q", "-b", "main"]);
        fs::write(fixture.work.join("tracked.txt"), "committed\n").expect("tracked file");
        fixture.git_in(&fixture.work, &["add", "."]);
        fixture.git_in(&fixture.work, &["commit", "-q", "-m", "initial"]);
        Some(fixture)
    }

    fn git_in(&self, dir: &Path, arguments: &[&str]) -> String {
        let output = std::process::Command::new(&self.git)
            .args([
                "-c",
                "user.name=trogonai",
                "-c",
                "user.email=trogonai@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(arguments)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .stdin(Stdio::null())
            .output()
            .expect("fixture git runs");
        assert!(
            output.status.success(),
            "fixture git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 git output")
    }

    fn process(&self) -> Isolated {
        Isolated {
            home: self.home.clone(),
        }
    }

    fn agent_home(&self) -> AgentHome {
        AgentHome::new(&self.agent_home).expect("an absolute agent home")
    }

    fn plan(&self) -> WorktreePlan {
        block_on(preflight(&self.process(), &self.work)).expect("a repository with a commit")
    }

    fn provision(&self, plan: &WorktreePlan, child: &str) -> ProvisionedWorktree {
        let child = WorktreeChildId::new(child).expect("a child id");
        block_on(provision(&self.process(), plan, &self.agent_home(), &child)).expect("a worktree")
    }

    fn worktree_list(&self) -> String {
        self.git_in(&self.work, &["worktree", "list", "--porcelain"])
    }

    fn branches(&self) -> String {
        self.git_in(&self.work, &["branch", "--format=%(refname:short)"])
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Runs a command as written, with git kept off the machine's own config.
struct Isolated {
    home: PathBuf,
}

#[async_trait]
impl ProcessSpawn for Isolated {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        let mut child = std::process::Command::new(&command.program);
        child.args(&command.args);
        if let Some(cwd) = &command.cwd {
            child.current_dir(cwd);
        }
        if command.parent_environment == ParentEnvironment::Cleared {
            child.env_clear();
        }
        child
            .envs(&command.env)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .stdin(Stdio::null());
        let output = child.output().map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ProcessError::NotFound(command.program.clone())
            } else {
                ProcessError::SpawnFailed(error.to_string())
            }
        })?;
        let status = output.status.code().map_or(ExitStatus::Signal(9), ExitStatus::Code);
        Ok(ProcessOutput {
            status,
            stdout: output.stdout,
            stderr: output.stderr,
            completeness: OutputCompleteness::Complete,
        })
    }
}

#[test]
fn a_child_worktree_is_checked_out_at_head_on_its_own_branch_outside_the_repository() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let head = fixture.git_in(&fixture.work, &["rev-parse", "HEAD"]);
    let plan = fixture.plan();

    let worktree = fixture.provision(&plan, "c1");

    assert_eq!(plan.base_commit.as_str(), head.trim());
    assert_eq!(plan.parent_root, fixture.work);
    assert!(!worktree.path.starts_with(&fixture.work));
    assert_eq!(
        worktree.path,
        fixture
            .agent_home
            .join("worktrees")
            .join(plan.project_key.as_str())
            .join("c1")
    );
    assert_eq!(
        fs::read_to_string(worktree.path.join("tracked.txt")).expect("checked out"),
        "committed\n"
    );
    assert_eq!(
        fixture
            .git_in(&worktree.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "trogonai/agent-c1"
    );
    assert_eq!(fixture.git_in(&worktree.path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn the_parents_uncommitted_work_is_reported_and_neither_copied_nor_touched() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    fs::write(fixture.work.join("tracked.txt"), "edited by the parent\n").expect("edit");
    fs::write(fixture.work.join("draft.txt"), "untracked\n").expect("new file");
    let status_before = fixture.git_in(&fixture.work, &["status", "--porcelain"]);

    let plan = fixture.plan();
    let worktree = fixture.provision(&plan, "c1");

    let mut dirty = plan.parent_dirty.clone();
    dirty.sort();
    assert_eq!(dirty, ["draft.txt", "tracked.txt"]);
    assert!(!worktree.path.join("draft.txt").exists());
    assert_eq!(
        fs::read_to_string(worktree.path.join("tracked.txt")).expect("checked out"),
        "committed\n"
    );
    assert_eq!(
        fs::read_to_string(fixture.work.join("tracked.txt")).expect("parent file"),
        "edited by the parent\n"
    );
    assert_eq!(fixture.git_in(&fixture.work, &["status", "--porcelain"]), status_before);
}

#[test]
fn an_unchanged_worktree_is_removed_and_its_branch_deleted() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktrees_before = fixture.worktree_list();
    let branches_before = fixture.branches();
    let worktree = fixture.provision(&fixture.plan(), "c1");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    assert_eq!(cleanup, Cleanup::Removed);
    assert!(!worktree.path.exists());
    assert_eq!(fixture.worktree_list(), worktrees_before);
    assert_eq!(fixture.branches(), branches_before);
}

#[test]
fn a_worktree_holding_a_new_uncommitted_file_is_kept_and_names_it() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::create_dir_all(worktree.path.join("notes")).expect("a directory");
    fs::write(worktree.path.join("notes/result.txt"), "found it\n").expect("new file");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    let Cleanup::Kept(found) = cleanup else {
        panic!("a worktree with a new file was removed");
    };
    assert_eq!(found.changed_files, ["notes/result.txt"]);
    assert_eq!(found.commits_ahead, 0);
    assert!(worktree.path.join("notes/result.txt").exists());
    assert!(fixture.branches().contains("trogonai/agent-c1"));
}

#[test]
fn a_worktree_with_a_commit_is_kept_with_that_commit_counted() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::write(worktree.path.join("tracked.txt"), "changed by the child\n").expect("edit");
    fixture.git_in(&worktree.path, &["commit", "-q", "-am", "child work"]);

    let found = block_on(changes(&fixture.process(), &worktree)).expect("changes");
    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    assert_eq!(found.commits_ahead, 1);
    assert_eq!(found.changed_files, ["tracked.txt"]);
    assert_eq!(cleanup, Cleanup::Kept(found));
    assert!(worktree.path.exists());
}

#[test]
fn a_directory_outside_any_repository_is_refused_as_not_a_repository() {
    let Some(fixture) = Fixture::empty() else {
        return;
    };

    let refused = block_on(preflight(&fixture.process(), &fixture.work)).expect_err("no repository to isolate from");

    assert_eq!(refused.code(), "not_a_repository");
}

#[test]
fn a_repository_with_no_commits_is_refused_as_having_none() {
    let Some(fixture) = Fixture::empty() else {
        return;
    };
    fixture.git_in(&fixture.work, &["init", "-q", "-b", "main"]);

    let refused = block_on(preflight(&fixture.process(), &fixture.work)).expect_err("no commit to start from");

    assert_eq!(refused.code(), "no_commits");
}

#[test]
fn provisioning_the_same_child_twice_returns_the_same_worktree() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let plan = fixture.plan();
    let first = fixture.provision(&plan, "c1");
    let worktrees = fixture.worktree_list();

    let second = fixture.provision(&plan, "c1");

    assert_eq!(second, first);
    assert_eq!(fixture.worktree_list(), worktrees);
}

#[test]
fn a_preflight_from_a_subdirectory_or_a_worktree_names_the_same_project() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    fs::create_dir_all(fixture.work.join("src")).expect("a subdirectory");
    let plan = fixture.plan();
    let worktree = fixture.provision(&plan, "c1");

    let from_subdirectory = block_on(preflight(&fixture.process(), &fixture.work.join("src"))).expect("a plan");
    let from_worktree = block_on(preflight(&fixture.process(), &worktree.path)).expect("a plan");

    assert_eq!(from_subdirectory.project_key, plan.project_key);
    assert_eq!(from_subdirectory.parent_root, fixture.work);
    assert_eq!(from_worktree.project_key, plan.project_key);
}

#[test]
fn a_removed_worktree_is_restored_at_its_path_on_its_branch_from_its_base() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let plan = fixture.plan();
    let worktree = fixture.provision(&plan, "c1");
    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");
    assert_eq!(cleanup, Cleanup::Removed);
    // The parent moves on; the restored child must still start where it did.
    fs::write(fixture.work.join("later.txt"), "later\n").expect("later file");
    fixture.git_in(&fixture.work, &["add", "."]);
    fixture.git_in(&fixture.work, &["commit", "-q", "-m", "later"]);

    block_on(restore(&fixture.process(), &worktree)).expect("restored");

    assert!(worktree.path.join("tracked.txt").is_file());
    assert!(!worktree.path.join("later.txt").exists());
    assert_eq!(
        fixture
            .git_in(&worktree.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "trogonai/agent-c1"
    );
    assert_eq!(
        fixture.git_in(&worktree.path, &["rev-parse", "HEAD"]).trim(),
        plan.base_commit.as_str()
    );
}

#[test]
fn restoring_a_worktree_that_still_exists_leaves_it_alone() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::write(worktree.path.join("work.txt"), "in progress\n").expect("child work");

    block_on(restore(&fixture.process(), &worktree)).expect("nothing to restore");

    assert_eq!(
        fs::read_to_string(worktree.path.join("work.txt")).expect("still there"),
        "in progress\n"
    );
}
