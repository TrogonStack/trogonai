use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{OutputCompleteness, ProcessOutput};

use super::*;
use crate::discovery::GitProgram;
use crate::safe_git::RepositoryFilters;

const BASE: &str = "0123456789abcdef0123456789abcdef01234567";

/// The process seam answering in order, recording what it was asked to run.
struct Scripted {
    replies: Mutex<Vec<Result<ProcessOutput, ProcessError>>>,
    commands: Mutex<Vec<Command>>,
}

impl Scripted {
    /// Every script starts with the filter-driver read [`SafeGit::prepare`]
    /// makes, answered with "no drivers".
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies),
            commands: Mutex::new(Vec::new()),
        }
    }

    fn commands(&self) -> Vec<Command> {
        self.commands.lock().expect("a test lock is never poisoned").clone()
    }

    /// The arguments of each git run after the hardening prelude, skipping the
    /// filter-driver reads.
    fn subcommands(&self) -> Vec<Vec<String>> {
        self.commands()
            .into_iter()
            .map(|command| command.args[REPOSITORY_PROGRAMS_OFF_LEN..].to_vec())
            .filter(|args| args.first().map(String::as_str) != Some("config"))
            .collect()
    }
}

const REPOSITORY_PROGRAMS_OFF_LEN: usize = crate::safe_git::REPOSITORY_PROGRAMS_OFF.len();

fn exited(code: i32, stdout: &[u8], stderr: &[u8]) -> Result<ProcessOutput, ProcessError> {
    Ok(ProcessOutput {
        completeness: OutputCompleteness::Complete,
        status: ExitStatus::Code(code),
        stdout: stdout.to_vec(),
        stderr: stderr.to_vec(),
    })
}

fn no_filters() -> Result<ProcessOutput, ProcessError> {
    exited(1, b"", b"")
}

#[async_trait]
impl ProcessSpawn for Scripted {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.commands
            .lock()
            .expect("a test lock is never poisoned")
            .push(command);
        let mut replies = self.replies.lock().expect("a test lock is never poisoned");
        assert!(!replies.is_empty(), "the script ran out of replies");
        replies.remove(0)
    }
}

fn child(id: &str) -> WorktreeChildId {
    WorktreeChildId::new(id).expect("a valid child id")
}

fn plan() -> WorktreePlan {
    WorktreePlan {
        parent_root: PathBuf::from("/work/repo"),
        subdirectory: PathBuf::new(),
        project_key: ProjectKey::from_common_dir(Path::new("/work/repo/.git")),
        base_commit: CommitId::new(BASE).expect("a commit id"),
        parent_dirty: Vec::new(),
        parent_dirty_truncated: false,
        git: SafeGit::new(
            GitProgram::new("/usr/bin/git").expect("a program"),
            RepositoryFilters::default(),
        ),
    }
}

fn provisioned() -> ProvisionedWorktree {
    ProvisionedWorktree {
        path: PathBuf::from("/home/agent/worktrees/repo-x/c1"),
        branch: WorktreeBranch::for_child(&child("c1")),
        base_commit: CommitId::new(BASE).expect("a commit id"),
        parent_root: PathBuf::from("/work/repo"),
    }
}

#[test]
fn a_child_id_that_could_climb_out_or_break_a_ref_is_refused() {
    for accepted in ["c1", "agent_7", "0f3a-9b", "a.b"] {
        assert!(WorktreeChildId::new(accepted).is_ok(), "{accepted}");
    }
    let too_long = "a".repeat(129);
    for refused in [
        "",
        ".",
        "..",
        "a..b",
        "-flag",
        ".hidden",
        "a/b",
        "a b",
        "x.lock",
        "trailing.",
        "a~1",
        "a^",
        "a:b",
        too_long.as_str(),
    ] {
        assert!(WorktreeChildId::new(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn a_child_branch_is_named_under_the_runtime_prefix() {
    let branch = WorktreeBranch::for_child(&child("c1"));

    assert_eq!(branch.as_str(), "trogonai/agent-c1");
    assert_eq!(branch.full_ref(), "refs/heads/trogonai/agent-c1");
}

#[test]
fn only_a_full_lowercase_hex_id_is_a_commit() {
    assert!(CommitId::new(BASE).is_ok());
    assert!(CommitId::new("a".repeat(64)).is_ok());
    for refused in [
        "",
        "abc123",
        "HEAD",
        "0123456789ABCDEF0123456789ABCDEF01234567",
        "--0123456789abcdef0123456789abcdef012345",
        "g123456789abcdef0123456789abcdef01234567",
    ] {
        assert!(CommitId::new(refused).is_err(), "{refused:?}");
    }
}

#[test]
fn a_project_key_is_the_repository_name_and_a_hash_of_its_common_dir() {
    let key = ProjectKey::from_common_dir(Path::new("/src/my repo/.git"));
    let (name, hash) = key.as_str().rsplit_once('-').expect("a hash suffix");

    assert_eq!(name, "my-repo");
    assert_eq!(hash.len(), 16);
    assert!(hash.bytes().all(|byte| byte.is_ascii_hexdigit()));
}

#[test]
fn two_clones_that_share_a_name_get_different_keys() {
    let one = ProjectKey::from_common_dir(Path::new("/a/repo/.git"));
    let other = ProjectKey::from_common_dir(Path::new("/b/repo/.git"));

    assert_ne!(one, other);
    assert!(one.as_str().starts_with("repo-"));
    assert!(other.as_str().starts_with("repo-"));
}

#[test]
fn a_bare_repository_is_named_without_its_git_suffix() {
    let key = ProjectKey::from_common_dir(Path::new("/srv/project.git"));

    assert!(key.as_str().starts_with("project-"), "{key}");
}

#[test]
fn a_project_key_never_starts_with_a_dot() {
    let key = ProjectKey::from_common_dir(Path::new("/x/.hidden/.git"));

    assert!(!key.as_str().starts_with('.'), "{key}");
}

#[test]
fn an_agent_home_must_be_absolute_and_nests_worktrees_by_project_and_child() {
    assert!(AgentHome::new("relative/home").is_err());
    let home = AgentHome::new("/home/agent").expect("an absolute home");
    let key = ProjectKey::from_common_dir(Path::new("/work/repo/.git"));

    assert_eq!(
        home.worktree_path(&key, &child("c1")),
        Path::new("/home/agent/worktrees").join(key.as_str()).join("c1"),
    );
}

#[test]
fn git_stderr_is_bounded_on_a_character_boundary() {
    let long = "é".repeat(MAX_GIT_STDERR_BYTES);

    let kept = GitStderr::from_bytes(long.as_bytes());

    assert!(kept.as_str().len() <= MAX_GIT_STDERR_BYTES);
    assert!(kept.as_str().chars().all(|c| c == 'é'));
}

#[test]
fn every_refusal_has_a_stable_code_and_guidance() {
    let cases = [
        (IsolationUnavailableError::NoProcess, "no_process"),
        (IsolationUnavailableError::NoAgentHome, "no_agent_home"),
        (
            IsolationUnavailableError::Git(SafeGitRefusalError::NoTrustedGit),
            "git_unavailable",
        ),
        (
            IsolationUnavailableError::Git(SafeGitRefusalError::ConfigUnreadable),
            "git_refused",
        ),
        (IsolationUnavailableError::NotARepository, "not_a_repository"),
        (IsolationUnavailableError::NoCommits, "no_commits"),
        (
            IsolationUnavailableError::GitFailed {
                step: GitStep::AddWorktree,
                stderr: GitStderr::default(),
            },
            "add_failed",
        ),
        (
            IsolationUnavailableError::GitFailed {
                step: GitStep::ReadHead,
                stderr: GitStderr::default(),
            },
            "git_failed",
        ),
    ];
    for (refusal, code) in cases {
        assert_eq!(refusal.code(), code);
        assert!(refusal.guidance().ends_with('.'), "{code}");
    }
    assert_eq!(
        IsolationUnavailableError::NoCommits.guidance(),
        "Run without isolation, or initialize a git repository with at least one commit.",
    );
}

#[test]
fn a_directory_outside_any_repository_is_not_a_repository() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(
            128,
            b"--path-format=absolute\n",
            b"fatal: not a git repository (or any of the parent directories): .git\n",
        ),
    ]);

    let refused = block_on(preflight(&process, Path::new("/tmp/plain")));

    assert_eq!(refused, Err(IsolationUnavailableError::NotARepository));
}

#[test]
fn a_repository_whose_head_is_unborn_has_no_commits() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"/work/repo\n/work/repo/.git\n", b""),
        exited(1, b"", b""),
    ]);

    let refused = block_on(preflight(&process, Path::new("/work/repo")));

    assert_eq!(refused, Err(IsolationUnavailableError::NoCommits));
}

#[test]
fn a_preflight_reports_the_parents_uncommitted_paths() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"/work/repo\n/work/repo/.git\n", b""),
        exited(0, format!("{BASE}\n").as_bytes(), b""),
        exited(0, b" M src/lib.rs\0?? notes/new file.txt\0", b""),
    ]);

    let plan = block_on(preflight(&process, Path::new("/work/repo/src"))).expect("a plan");

    assert_eq!(plan.parent_root, Path::new("/work/repo"));
    assert_eq!(plan.base_commit.as_str(), BASE);
    assert_eq!(plan.parent_dirty, ["src/lib.rs", "notes/new file.txt"]);
    assert!(!plan.parent_dirty_truncated);
    assert_eq!(
        plan.project_key,
        ProjectKey::from_common_dir(Path::new("/work/repo/.git"))
    );
    let commands = process.commands();
    assert_eq!(commands[1].cwd.as_deref(), Some(Path::new("/work/repo/src")));
    assert_eq!(commands[2].cwd.as_deref(), Some(Path::new("/work/repo")));
}

#[test]
fn a_parent_in_a_subdirectory_is_planned_with_its_prefix_and_one_at_the_top_with_none() {
    let at = |stdout: &[u8], cwd: &str| {
        let process = Scripted::new(vec![
            no_filters(),
            exited(0, stdout, b""),
            exited(0, format!("{BASE}\n").as_bytes(), b""),
            exited(0, b"", b""),
        ]);
        block_on(preflight(&process, Path::new(cwd)))
    };

    let nested = at(b"/work/repo\n/work/repo/.git\nsvc/api/\n", "/work/repo/svc/api").expect("a plan");
    let top = at(b"/work/repo\n/work/repo/.git\n\n", "/work/repo").expect("a plan");

    assert_eq!(nested.parent_root, Path::new("/work/repo"));
    assert_eq!(nested.subdirectory, Path::new("svc/api"));
    assert_eq!(top.subdirectory, Path::new(""));
}

#[test]
fn a_prefix_that_climbs_out_of_the_repository_is_refused() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"/work/repo\n/work/repo/.git\n../elsewhere/\n", b""),
    ]);

    let refused = block_on(preflight(&process, Path::new("/work/repo")));

    assert!(
        matches!(
            refused,
            Err(IsolationUnavailableError::GitFailed {
                step: GitStep::LocateRepository,
                ..
            })
        ),
        "{refused:?}"
    );
}

#[test]
fn a_git_without_path_format_has_its_relative_common_dir_resolved_against_the_root() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"--path-format=absolute\n/work/repo\n../.git\n", b""),
        exited(0, format!("{BASE}\n").as_bytes(), b""),
        exited(0, b"", b""),
    ]);

    let plan = block_on(preflight(&process, Path::new("/work/repo/src"))).expect("a plan");

    assert_eq!(
        plan.project_key,
        ProjectKey::from_common_dir(Path::new("/work/repo/.git"))
    );
}

#[test]
fn more_uncommitted_paths_than_the_cap_are_cut_and_marked() {
    let listing: Vec<u8> = (0..MAX_REPORTED_PATHS + 5)
        .flat_map(|index| format!("?? f{index}\0").into_bytes())
        .collect();
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"/work/repo\n/work/repo/.git\n", b""),
        exited(0, format!("{BASE}\n").as_bytes(), b""),
        exited(0, &listing, b""),
    ]);

    let plan = block_on(preflight(&process, Path::new("/work/repo"))).expect("a plan");

    assert_eq!(plan.parent_dirty.len(), MAX_REPORTED_PATHS);
    assert!(plan.parent_dirty_truncated);
}

#[test]
fn a_worktree_is_added_on_its_branch_at_the_base_commit_outside_the_repository() {
    let process = Scripted::new(vec![
        exited(0, b"worktree /work/repo\0HEAD 0123\0branch refs/heads/main\0\0", b""),
        exited(0, b"", b""),
    ]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");
    let plan = plan();

    let made = block_on(provision(&process, &plan, &home, &child("c1"))).expect("a worktree");

    let expected = home.worktree_path(&plan.project_key, &child("c1"));
    assert_eq!(made.path, expected);
    assert_eq!(made.branch.as_str(), "trogonai/agent-c1");
    let subcommands = process.subcommands();
    let add = subcommands.last().expect("an add");
    assert_eq!(
        add,
        &[
            "worktree",
            "add",
            "--quiet",
            "-b",
            "trogonai/agent-c1",
            "--",
            expected.to_str().expect("a utf-8 path"),
            BASE,
        ],
    );
    assert_eq!(
        process.commands().last().expect("an add").cwd.as_deref(),
        Some(Path::new("/work/repo"))
    );
}

#[test]
fn a_worktree_git_already_lists_for_the_child_is_returned_without_adding_another() {
    let plan = plan();
    let listed = format!(
        "worktree /work/repo\0HEAD {BASE}\0branch refs/heads/main\0\0\
         worktree /private/home/agent/worktrees/{}/c1\0HEAD {BASE}\0\
         branch refs/heads/trogonai/agent-c1\0\0",
        plan.project_key
    );
    let process = Scripted::new(vec![exited(0, listed.as_bytes(), b"")]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let found = block_on(provision(&process, &plan, &home, &child("c1"))).expect("a worktree");

    assert_eq!(
        found.path,
        Path::new("/private/home/agent/worktrees")
            .join(plan.project_key.as_str())
            .join("c1")
    );
    assert!(
        process
            .subcommands()
            .iter()
            .all(|args| args.get(1).map(String::as_str) != Some("add"))
    );
}

#[test]
fn an_add_refused_over_a_branch_holding_other_work_is_refused_with_what_git_said() {
    let elsewhere = "fedcba9876543210fedcba9876543210fedcba98";
    let process = Scripted::new(vec![
        exited(0, b"", b""),
        exited(128, b"", b"fatal: a branch named 'trogonai/agent-c1' already exists\n"),
        exited(0, format!("{elsewhere}\n").as_bytes(), b""),
    ]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let refused = block_on(provision(&process, &plan(), &home, &child("c1"))).expect_err("git refused the add");

    assert_eq!(refused.code(), "add_failed");
    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed { step: GitStep::AddWorktree, stderr }
                if stderr.as_str().contains("already exists")
        ),
        "{refused:?}"
    );
    assert!(
        process
            .subcommands()
            .iter()
            .all(|args| args.first().map(String::as_str) != Some("branch")),
        "a branch with other work on it is never deleted"
    );
}

#[test]
fn a_failed_add_that_left_its_branch_at_the_base_is_cleared_and_retried() {
    let process = Scripted::new(vec![
        exited(0, b"", b""),
        exited(128, b"", b"fatal: failed to read .git/worktrees/c0/commondir\n"),
        exited(0, format!("{BASE}\n").as_bytes(), b""),
        exited(0, b"Deleted branch trogonai/agent-c1\n", b""),
        exited(0, b"", b""),
        exited(0, b"", b""),
    ]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let made = block_on(provision(&process, &plan(), &home, &child("c1"))).expect("a worktree");

    assert_eq!(made.branch.as_str(), "trogonai/agent-c1");
    let subcommands = process.subcommands();
    assert!(
        subcommands.contains(&vec![
            "branch".to_owned(),
            "-D".to_owned(),
            "--".to_owned(),
            "trogonai/agent-c1".to_owned(),
        ]),
        "{subcommands:?}"
    );
    assert_eq!(
        subcommands
            .iter()
            .filter(|args| args.get(1).map(String::as_str) == Some("add"))
            .count(),
        2
    );
}

#[test]
fn an_add_that_keeps_failing_is_refused_after_a_bounded_number_of_attempts() {
    let mut replies = Vec::new();
    for _ in 0..ADD_ATTEMPTS {
        replies.push(exited(0, b"", b""));
        replies.push(exited(128, b"", b"fatal: could not create directory\n"));
        replies.push(exited(1, b"", b""));
    }
    let process = Scripted::new(replies);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let refused = block_on(provision(&process, &plan(), &home, &child("c1"))).expect_err("git kept refusing");

    assert_eq!(refused.code(), "add_failed");
    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed { step: GitStep::AddWorktree, stderr }
                if stderr.as_str().contains("could not create directory")
        ),
        "{refused:?}"
    );
}

#[test]
fn a_listed_worktree_whose_directory_is_gone_is_read_as_prunable() {
    let branch = WorktreeBranch::for_child(&child("c1"));
    let listing = b"worktree /work/repo\0HEAD 0123\0branch refs/heads/main\0\0\
        worktree /home/agent/worktrees/repo-x/c1\0HEAD 0123\0branch refs/heads/trogonai/agent-c1\0\
        prunable gitdir file points to non-existent location\0\0";

    let listed = find_worktree(listing, &branch, Path::new("repo-x/c1")).expect("listed");

    assert!(listed.prunable);
    assert_eq!(listed.path, Path::new("/home/agent/worktrees/repo-x/c1"));
}

/// What git 2.34.1 printed for `worktree list --porcelain -z`.
const GIT_2_34_NO_NUL_SWITCH: &[u8] = b"error: unknown switch `z'\n\
    usage: git worktree add [<options>] <path> [<commit-ish>]\n";

#[test]
fn a_git_without_a_nul_worktree_list_is_asked_for_its_newline_listing_instead() {
    let plan = plan();
    let listed = format!(
        "worktree /work/repo\nHEAD {BASE}\nbranch refs/heads/main\n\n\
         worktree /home/agent/worktrees/{}/c1\nHEAD {BASE}\n\
         branch refs/heads/trogonai/agent-c1\n\n",
        plan.project_key
    );
    let process = Scripted::new(vec![
        exited(129, b"", GIT_2_34_NO_NUL_SWITCH),
        exited(0, listed.as_bytes(), b""),
    ]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let found = block_on(provision(&process, &plan, &home, &child("c1"))).expect("a worktree");

    assert_eq!(
        found.path,
        Path::new("/home/agent/worktrees")
            .join(plan.project_key.as_str())
            .join("c1")
    );
    let subcommands = process.subcommands();
    assert_eq!(subcommands[0], GitSubcommand::WorktreeList.hardened());
    assert_eq!(subcommands[1], GitSubcommand::WorktreeListLines.hardened());
    assert!(
        subcommands
            .iter()
            .all(|args| args.get(1).map(String::as_str) != Some("add"))
    );
}

#[test]
fn an_old_git_listing_the_child_somewhere_else_is_refused_rather_than_followed() {
    // What git 2.34.1 prints for a worktree on another branch whose path is
    // "/elsewhere/a\nbare\n\nworktree /evil/<key>/c1\nHEAD ..\nbranch <child>\n\nworktree /elsewhere/b":
    // every record is well formed, and one claims the child's branch.
    let plan = plan();
    let listed = format!(
        "worktree /work/repo\nHEAD {BASE}\nbranch refs/heads/main\n\n\
         worktree /elsewhere/a\nbare\n\n\
         worktree /evil/{}/c1\nHEAD {BASE}\nbranch refs/heads/trogonai/agent-c1\n\n\
         worktree /elsewhere/b\nHEAD {BASE}\nbranch refs/heads/other\n\n",
        plan.project_key
    );
    let process = Scripted::new(vec![
        exited(129, b"", GIT_2_34_NO_NUL_SWITCH),
        exited(0, listed.as_bytes(), b""),
    ]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let refused = block_on(provision(&process, &plan, &home, &child("c1"))).expect_err("refused");

    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed { step: GitStep::ListWorktrees, stderr }
                if stderr.as_str().contains("older than 2.36")
        ),
        "{refused:?}"
    );
}

#[test]
fn an_old_git_is_not_asked_to_list_a_worktree_whose_path_holds_a_newline() {
    let process = Scripted::new(vec![exited(129, b"", GIT_2_34_NO_NUL_SWITCH)]);
    let home = AgentHome::new("/home/age\nnt").expect("an absolute home");

    let refused = block_on(provision(&process, &plan(), &home, &child("c1"))).expect_err("refused");

    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed { step: GitStep::ListWorktrees, stderr }
                if stderr.as_str().contains("older than 2.36")
        ),
        "{refused:?}"
    );
    assert_eq!(process.subcommands().len(), 1);
}

#[test]
fn an_unknown_switch_other_than_the_nul_one_is_a_failure_and_not_retried() {
    let process = Scripted::new(vec![exited(129, b"", b"error: unknown switch `q'\n")]);
    let home = AgentHome::new("/home/agent").expect("an absolute home");

    let refused = block_on(provision(&process, &plan(), &home, &child("c1"))).expect_err("refused");

    assert!(
        matches!(
            &refused,
            IsolationUnavailableError::GitFailed {
                step: GitStep::ListWorktrees,
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(process.subcommands().len(), 1);
}

#[test]
fn an_old_git_listing_is_read_as_the_records_a_nul_listing_holds() {
    let lines = b"worktree /work/repo\nHEAD 0123\nbranch refs/heads/main\n\n\
        worktree /work/bare.git\nbare\n\n\
        worktree /work/detached\nHEAD 0123\ndetached\nlocked \"two\\nlines\"\n\n\
        worktree /home/agent/worktrees/repo-x/c1\nHEAD 0123\nbranch refs/heads/trogonai/agent-c1\n\
        prunable gitdir file points to non-existent location\n\n";

    let records = worktree_lines_as_records(lines).expect("readable");

    assert_eq!(
        records,
        b"worktree /work/repo\0HEAD 0123\0branch refs/heads/main\0\0\
        worktree /work/bare.git\0bare\0\0\
        worktree /work/detached\0HEAD 0123\0detached\0locked \"two\\nlines\"\0\0\
        worktree /home/agent/worktrees/repo-x/c1\0HEAD 0123\0branch refs/heads/trogonai/agent-c1\0\
        prunable gitdir file points to non-existent location\0\0"
    );
    let branch = WorktreeBranch::for_child(&child("c1"));
    let listed = find_worktree(&records, &branch, Path::new("repo-x/c1")).expect("listed");
    assert!(listed.prunable);
    assert_eq!(listed.path, Path::new("/home/agent/worktrees/repo-x/c1"));
}

#[test]
fn an_old_git_listing_split_by_a_newline_in_a_path_is_refused_not_misread() {
    // Git 2.34.1's answer for a worktree made at "<dir>/wt\nbranch refs/heads/child".
    let spoofed = b"worktree /work/repo\nHEAD 0123\nbranch refs/heads/main\n\n\
        worktree /work/wt\nbranch refs/heads/trogonai/agent-c1\nHEAD 0123\nbranch refs/heads/child\n\n";
    let tail_alone = b"worktree /work/a\n\nworktree b\nHEAD 0123\nbranch refs/heads/other\n\n";
    let unknown_field = b"worktree /work/a\nHEAD 0123\nbranch refs/heads/other\nextra\n\n";
    let unterminated = b"worktree /work/a\nHEAD 0123\nbranch refs/heads/other\n";
    let doubled_blank = b"worktree /work/a\nHEAD 0123\nbranch refs/heads/other\n\n\n";

    for listing in [&spoofed[..], tail_alone, unknown_field, unterminated, doubled_blank] {
        assert_eq!(
            worktree_lines_as_records(listing),
            None,
            "{}",
            String::from_utf8_lossy(listing)
        );
    }
}

#[test]
fn changes_join_committed_and_uncommitted_paths_once_each() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"2\n", b""),
        exited(0, b"src/a.rs\0src/b.rs\0", b""),
        exited(0, b" M src/a.rs\0?? new.txt\0", b""),
    ]);

    let found = block_on(changes(&process, &provisioned())).expect("changes");

    assert_eq!(found.commits_ahead, 2);
    assert_eq!(found.changed_files, ["src/a.rs", "src/b.rs", "new.txt"]);
    assert!(!found.truncated);
    let subcommands = process.subcommands();
    assert_eq!(subcommands[0], ["rev-list", "--count", &format!("{BASE}..HEAD")]);
}

#[test]
fn an_unchanged_worktree_is_removed_from_the_parent_then_its_branch_deleted() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"0\n", b""),
        exited(0, b"", b""),
        exited(0, b"", b""),
        no_filters(),
        exited(0, b"", b""),
        exited(0, b"Deleted branch trogonai/agent-c1\n", b""),
    ]);
    let worktree = provisioned();

    let cleanup = block_on(remove_if_unchanged(&process, &worktree)).expect("a cleanup");

    assert_eq!(cleanup, Cleanup::Removed);
    let commands = process.commands();
    let removal = &commands[commands.len() - 2..];
    assert_eq!(
        removal[0].args[REPOSITORY_PROGRAMS_OFF_LEN..],
        ["worktree", "remove", "--", "/home/agent/worktrees/repo-x/c1"]
    );
    assert_eq!(
        removal[1].args[REPOSITORY_PROGRAMS_OFF_LEN..],
        ["branch", "-D", "--", "trogonai/agent-c1"]
    );
    for command in removal {
        assert_eq!(command.cwd.as_deref(), Some(Path::new("/work/repo")));
    }
}

#[test]
fn a_worktree_with_an_untracked_file_is_kept_and_nothing_is_removed() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"0\n", b""),
        exited(0, b"", b""),
        exited(0, b"?? scratch.txt\0", b""),
    ]);

    let cleanup = block_on(remove_if_unchanged(&process, &provisioned())).expect("a cleanup");

    assert_eq!(
        cleanup,
        Cleanup::Kept(WorktreeChanges {
            changed_files: vec!["scratch.txt".to_owned()],
            commits_ahead: 0,
            truncated: false,
        })
    );
    assert_eq!(process.commands().len(), 4);
}

#[test]
fn a_removal_git_refuses_is_reported_with_its_step() {
    let process = Scripted::new(vec![
        no_filters(),
        exited(0, b"0\n", b""),
        exited(0, b"", b""),
        exited(0, b"", b""),
        no_filters(),
        exited(128, b"", b"fatal: '/x' contains modified or untracked files\n"),
    ]);

    let failed = block_on(remove_if_unchanged(&process, &provisioned()));

    assert!(matches!(
        failed,
        Err(WorktreeError::GitFailed {
            step: GitStep::RemoveWorktree,
            ..
        })
    ));
}
