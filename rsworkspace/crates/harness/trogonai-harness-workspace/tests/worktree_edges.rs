#![allow(clippy::expect_used, clippy::panic)]
//! Edge cases of child worktrees, run against the real git.
//!
//! The process seam is the same plain `std::process` runner `worktree.rs`
//! uses, for the same reason: the native host crate depends on this one, and
//! every claim here is about what git does with the commands this crate
//! builds. Git reads no configuration from the machine the test runs on.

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
    AgentHome, Cleanup, GitStep, IsolationUnavailableError, ProvisionedWorktree, WorktreeChildId, WorktreePlan,
    changes, preflight, provision, remove_if_unchanged, restore,
};

struct Fixture {
    root: PathBuf,
    work: PathBuf,
    home: PathBuf,
    agent_home: PathBuf,
    git: PathBuf,
}

impl Fixture {
    /// A fixture whose repository and agent home are called `work` and
    /// `agent`, or `None` on a machine with no trusted git.
    fn empty() -> Option<Self> {
        Self::named("work", "agent")
    }

    /// A fixture with the repository at `work_name` and the agent home at
    /// `agent_name`, so a test can put awkward characters in either.
    fn named(work_name: &str, agent_name: &str) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let git = TRUSTED_GIT_PROGRAMS
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_file())?;
        let root = std::env::temp_dir().join(format!(
            "trogonai-worktree-edges-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        for dir in [work_name, "home", agent_name] {
            fs::create_dir_all(root.join(dir)).expect("fixture directory");
        }
        let root = fs::canonicalize(root).expect("fixture root resolves");
        Some(Self {
            work: root.join(work_name),
            home: root.join("home"),
            agent_home: root.join(agent_name),
            root,
            git,
        })
    }

    /// A repository with one commit holding `tracked.txt`.
    fn committed() -> Option<Self> {
        Self::empty().map(Self::with_commit)
    }

    fn with_commit(self) -> Self {
        self.git_in(&self.work, &["init", "-q", "-b", "main"]);
        fs::write(self.work.join("tracked.txt"), "committed\n").expect("tracked file");
        self.git_in(&self.work, &["add", "."]);
        self.git_in(&self.work, &["commit", "-q", "-m", "initial"]);
        self
    }

    fn git_in(&self, dir: &Path, arguments: &[&str]) -> String {
        let output = self.git_output(dir, arguments);
        assert!(
            output.status.success(),
            "fixture git {arguments:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("utf-8 git output")
    }

    fn git_output(&self, dir: &Path, arguments: &[&str]) -> std::process::Output {
        std::process::Command::new(&self.git)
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
            .expect("fixture git runs")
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
fn a_repository_and_agent_home_with_spaces_and_non_ascii_names_round_trip() {
    let Some(fixture) = Fixture::named("my répo – ünïcode", "agent home 日本").map(Fixture::with_commit) else {
        return;
    };
    let plan = fixture.plan();
    assert_eq!(plan.parent_root, fixture.work);
    // The readable half of the key is ASCII only, whatever the repository
    // directory is called.
    assert!(plan.project_key.as_str().is_ascii());

    let worktree = fixture.provision(&plan, "c1");
    assert!(worktree.path.starts_with(&fixture.agent_home));
    assert_eq!(
        fs::read_to_string(worktree.path.join("tracked.txt")).expect("checked out"),
        "committed\n"
    );
    // Finding the same worktree again goes through `worktree list`, which
    // prints the awkward path back.
    assert_eq!(fixture.provision(&plan, "c1"), worktree);

    fs::write(worktree.path.join("ünïcode file.txt"), "new\n").expect("new file");
    let found = block_on(changes(&fixture.process(), &worktree)).expect("changes");
    assert_eq!(found.changed_files, ["ünïcode file.txt"]);
    fs::remove_file(worktree.path.join("ünïcode file.txt")).expect("removed");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");
    assert_eq!(cleanup, Cleanup::Removed);
    assert!(!worktree.path.exists());

    block_on(restore(&fixture.process(), &worktree)).expect("restored");
    assert!(worktree.path.join("tracked.txt").is_file());
}

#[test]
fn a_child_that_deletes_a_tracked_file_is_kept_and_names_it() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::remove_file(worktree.path.join("tracked.txt")).expect("deleted");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    let Cleanup::Kept(found) = cleanup else {
        panic!("a worktree missing a tracked file was removed");
    };
    assert_eq!(found.changed_files, ["tracked.txt"]);
    assert_eq!(found.commits_ahead, 0);
    assert!(worktree.path.is_dir());
    assert!(fixture.branches().contains("trogonai/agent-c1"));
}

#[test]
fn a_child_that_reverts_its_edit_is_treated_as_unchanged_and_removed() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let branches_before = fixture.branches();
    let worktree = fixture.provision(&fixture.plan(), "c1");
    let file = worktree.path.join("tracked.txt");
    fs::write(&file, "edited\n").expect("edit");
    fs::write(&file, "committed\n").expect("revert");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    assert_eq!(cleanup, Cleanup::Removed);
    assert!(!worktree.path.exists());
    assert_eq!(fixture.branches(), branches_before);
}

#[test]
fn a_child_that_only_wrote_ignored_files_is_removed_and_the_ignored_files_are_deleted() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    fs::write(fixture.work.join(".gitignore"), "target/\n").expect("ignore file");
    fixture.git_in(&fixture.work, &["add", "."]);
    fixture.git_in(&fixture.work, &["commit", "-q", "-m", "ignore target"]);
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::create_dir_all(worktree.path.join("target/debug")).expect("build directory");
    fs::write(worktree.path.join("target/debug/out.bin"), "built\n").expect("build output");

    let found = block_on(changes(&fixture.process(), &worktree)).expect("changes");
    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree)).expect("cleanup");

    // Ignored paths are not changes, and `git worktree remove` without
    // `--force` does not count them as unclean either: the build output goes
    // with the worktree.
    assert!(found.is_empty());
    assert_eq!(cleanup, Cleanup::Removed);
    assert!(!worktree.path.join("target/debug/out.bin").exists());
    assert!(!worktree.path.exists());
}

#[test]
fn a_parent_on_a_detached_head_gives_children_that_head_as_their_base() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let first = fixture.git_in(&fixture.work, &["rev-parse", "HEAD"]);
    fs::write(fixture.work.join("later.txt"), "later\n").expect("later file");
    fixture.git_in(&fixture.work, &["add", "."]);
    fixture.git_in(&fixture.work, &["commit", "-q", "-m", "later"]);
    fixture.git_in(&fixture.work, &["checkout", "-q", "--detach", first.trim()]);

    let plan = fixture.plan();
    let worktree = fixture.provision(&plan, "c1");

    assert_eq!(plan.base_commit.as_str(), first.trim());
    assert_eq!(fixture.git_in(&worktree.path, &["rev-parse", "HEAD"]), first);
    assert!(!worktree.path.join("later.txt").exists());
    assert_eq!(
        fixture
            .git_in(&worktree.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "trogonai/agent-c1"
    );
}

#[test]
fn eight_children_provisioned_at_once_each_get_their_own_branch_and_path() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let plan = fixture.plan();
    let home = fixture.agent_home();

    let results: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|index| {
                let (fixture, plan, home) = (&fixture, &plan, &home);
                scope.spawn(move || {
                    let child = WorktreeChildId::new(format!("c{index}")).expect("a child id");
                    block_on(provision(&fixture.process(), plan, home, &child))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("no panic"))
            .collect()
    });

    let failures: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .map(ToString::to_string)
        .collect();
    assert!(failures.is_empty(), "concurrent provisions failed: {failures:#?}");
    let mut paths: Vec<_> = results.iter().flatten().map(|worktree| worktree.path.clone()).collect();
    let mut branches: Vec<_> = results
        .iter()
        .flatten()
        .map(|worktree| worktree.branch.as_str().to_owned())
        .collect();
    paths.sort();
    paths.dedup();
    branches.sort();
    branches.dedup();
    assert_eq!(paths.len(), 8);
    assert_eq!(branches.len(), 8);
    for path in &paths {
        assert!(path.join("tracked.txt").is_file());
    }
    let listed = fixture.worktree_list();
    for branch in &branches {
        assert!(listed.contains(&format!("branch refs/heads/{branch}")));
    }
}

#[test]
fn cleaning_up_a_worktree_deleted_by_hand_clears_it_and_deletes_its_branch_at_the_base() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let branches_before = fixture.branches();
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::remove_dir_all(&worktree.path).expect("deleted by hand");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree));

    assert_eq!(cleanup, Ok(Cleanup::Removed));
    assert_eq!(fixture.branches(), branches_before);
    assert!(!fixture.worktree_list().contains("trogonai/agent-c1"));
}

#[test]
fn cleaning_up_a_worktree_deleted_by_hand_keeps_a_branch_that_holds_commits() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::write(worktree.path.join("work.txt"), "the child's work\n").expect("child file");
    fixture.git_in(&worktree.path, &["add", "."]);
    fixture.git_in(&worktree.path, &["commit", "-q", "-m", "child work"]);
    fs::remove_dir_all(&worktree.path).expect("deleted by hand");

    let cleanup = block_on(remove_if_unchanged(&fixture.process(), &worktree));

    let Ok(Cleanup::BranchKept(found)) = cleanup else {
        panic!("a branch with commits was not kept: {cleanup:?}");
    };
    assert_eq!(found.commits_ahead, 1);
    assert_eq!(found.changed_files, ["work.txt"]);
    assert!(fixture.branches().contains("trogonai/agent-c1"));
    assert!(
        !fixture
            .worktree_list()
            .contains(&format!("worktree {}", worktree.path.display())),
        "git no longer lists the missing directory"
    );
    // The branch is still there to put a worktree back on.
    block_on(restore(&fixture.process(), &worktree)).expect("restored");
    assert!(worktree.path.join("work.txt").is_file());
}

#[test]
fn restoring_a_worktree_deleted_by_hand_recreates_it_on_its_branch() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    let worktree = fixture.provision(&fixture.plan(), "c1");
    fs::remove_dir_all(&worktree.path).expect("deleted by hand");

    let restored = block_on(restore(&fixture.process(), &worktree));

    assert_eq!(restored, Ok(()));
    assert!(worktree.path.join("tracked.txt").is_file());
    assert_eq!(
        fixture
            .git_in(&worktree.path, &["rev-parse", "--abbrev-ref", "HEAD"])
            .trim(),
        "trogonai/agent-c1"
    );
}

#[test]
fn provisioning_over_an_orphan_branch_at_the_base_takes_the_branch_over() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    // What a failed `git worktree add -b` leaves: the branch, and no worktree.
    fixture.git_in(&fixture.work, &["branch", "trogonai/agent-c1"]);
    let plan = fixture.plan();

    let worktree = fixture.provision(&plan, "c1");

    assert!(worktree.path.join("tracked.txt").is_file());
    assert_eq!(
        fixture.git_in(&worktree.path, &["rev-parse", "HEAD"]).trim(),
        plan.base_commit.as_str()
    );
    assert!(fixture.worktree_list().contains("branch refs/heads/trogonai/agent-c1"));
}

#[test]
fn provisioning_over_a_branch_of_the_same_name_holding_commits_is_refused_as_add_failed() {
    let Some(fixture) = Fixture::committed() else {
        return;
    };
    fixture.git_in(&fixture.work, &["checkout", "-q", "-b", "trogonai/agent-c1"]);
    fs::write(fixture.work.join("other.txt"), "other work\n").expect("other file");
    fixture.git_in(&fixture.work, &["add", "."]);
    fixture.git_in(&fixture.work, &["commit", "-q", "-m", "other work"]);
    fixture.git_in(&fixture.work, &["checkout", "-q", "main"]);
    let plan = fixture.plan();
    let child = WorktreeChildId::new("c1").expect("a child id");

    let refused =
        block_on(provision(&fixture.process(), &plan, &fixture.agent_home(), &child)).expect_err("the branch is taken");

    assert_eq!(refused.code(), "add_failed");
    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed { step: GitStep::AddWorktree, stderr }
                if stderr.as_str().contains("already exists")
        ),
        "{refused:?}"
    );
    assert!(fixture.branches().contains("trogonai/agent-c1"));
    assert!(
        !fixture
            .agent_home
            .join("worktrees")
            .join(plan.project_key.as_str())
            .join("c1")
            .exists()
    );
}
