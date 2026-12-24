use std::sync::Mutex;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{OutputCompleteness, ProcessOutput};

use super::*;

fn drivers(filters: &RepositoryFilters) -> Vec<&str> {
    filters.drivers().iter().map(FilterDriver::as_str).collect()
}

#[test]
fn every_repository_driver_is_named_once_in_the_order_it_was_defined() {
    let listing = b"local\0filter.cleaner.clean\n/tmp/clean\0\
                    local\0filter.cleaner.smudge\n/tmp/smudge\0\
                    worktree\0filter.Mixed.Case.process\n/tmp/process\0\
                    local\0filter.cleaner.required\ntrue\0";

    let filters = RepositoryFilters::from_listing(ExitStatus::Code(0), listing).expect("a listing");

    assert_eq!(drivers(&filters), ["cleaner", "Mixed.Case"]);
}

#[test]
fn a_driver_from_the_users_or_the_machines_own_config_stays_trusted() {
    let listing = b"global\0filter.lfs.clean\ngit-lfs clean -- %f\0\
                    system\0filter.lfs.process\ngit-lfs filter-process\0\
                    command\0filter.passed.clean\ncat\0";

    let filters = RepositoryFilters::from_listing(ExitStatus::Code(0), listing).expect("a listing");

    assert_eq!(drivers(&filters), ["passed"]);
}

#[test]
fn a_key_with_no_driver_name_is_not_a_driver() {
    let filters =
        RepositoryFilters::from_listing(ExitStatus::Code(0), b"local\0filter.loose\nvalue\0").expect("a listing");

    assert!(filters.drivers().is_empty());
}

#[test]
fn git_finding_no_filter_key_is_an_answer_and_not_a_failure() {
    assert_eq!(
        RepositoryFilters::from_listing(ExitStatus::Code(1), b""),
        Ok(RepositoryFilters::default()),
    );
}

#[test]
fn a_git_that_could_not_list_the_config_refuses_the_command() {
    for status in [ExitStatus::Code(129), ExitStatus::Signal(9)] {
        assert_eq!(
            RepositoryFilters::from_listing(status, b""),
            Err(SafeGitRefusalError::ConfigUnreadable),
        );
    }
    assert_eq!(
        RepositoryFilters::from_listing(ExitStatus::Code(0), b"local\0"),
        Err(SafeGitRefusalError::ConfigUnreadable),
    );
}

#[test]
fn a_driver_name_an_override_cannot_carry_refuses_the_command() {
    for (listing, name) in [
        (&b"local\0filter.a=b.clean\nx\0"[..], "a=b"),
        (&b"local\0filter..clean\nx\0"[..], ""),
    ] {
        assert_eq!(
            RepositoryFilters::from_listing(ExitStatus::Code(0), listing),
            Err(SafeGitRefusalError::UnsupportedFilterName(name.to_owned())),
        );
    }
}

#[test]
fn every_driver_is_emptied_and_made_optional() {
    let filters = RepositoryFilters(vec![FilterDriver::new("evil.x").expect("a name")]);

    assert_eq!(
        filters.overrides(),
        [
            "-c",
            "filter.evil.x.clean=",
            "-c",
            "filter.evil.x.smudge=",
            "-c",
            "filter.evil.x.process=",
            "-c",
            "filter.evil.x.required=false",
        ],
    );
}

#[test]
fn a_command_switches_programs_off_before_its_own_arguments() {
    let git = SafeGit::new(
        GitProgram::new("/usr/bin/git").expect("a program"),
        RepositoryFilters(vec![FilterDriver::new("f").expect("a name")]),
    );

    let command = git.command(GitSubcommand::Diff.hardened().iter().copied());

    assert_eq!(command.program, "/usr/bin/git");
    let mut expected: Vec<&str> = REPOSITORY_PROGRAMS_OFF.to_vec();
    expected.extend([
        "-c",
        "filter.f.clean=",
        "-c",
        "filter.f.smudge=",
        "-c",
        "filter.f.process=",
        "-c",
        "filter.f.required=false",
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--ignore-submodules=all",
    ]);
    assert_eq!(command.args, expected);
}

#[test]
fn every_subcommand_runs_after_the_programs_are_switched_off() {
    let git = SafeGit::new(
        GitProgram::new("/usr/bin/git").expect("a program"),
        RepositoryFilters(vec![FilterDriver::new("f").expect("a name")]),
    );
    let switched_off = REPOSITORY_PROGRAMS_OFF.len() + 8;

    for subcommand in [
        GitSubcommand::Status,
        GitSubcommand::Diff,
        GitSubcommand::Log,
        GitSubcommand::StatusPorcelain,
        GitSubcommand::DiffNameOnly,
        GitSubcommand::RevParse,
        GitSubcommand::RevListCount,
        GitSubcommand::WorktreeAdd,
        GitSubcommand::WorktreeRemove,
        GitSubcommand::WorktreeList,
        GitSubcommand::WorktreeListLines,
        GitSubcommand::BranchDelete,
    ] {
        let command = git.command(subcommand.hardened().iter().copied());

        assert_eq!(
            &command.args[..REPOSITORY_PROGRAMS_OFF.len()],
            REPOSITORY_PROGRAMS_OFF,
            "{subcommand:?}"
        );
        assert_eq!(
            command.args[REPOSITORY_PROGRAMS_OFF.len()..switched_off]
                .iter()
                .filter(|argument| argument.starts_with("filter.f."))
                .count(),
            4,
            "{subcommand:?}"
        );
        assert_eq!(&command.args[switched_off..], subcommand.hardened(), "{subcommand:?}");
    }
}

#[test]
fn a_worktree_is_never_removed_by_force() {
    assert!(!GitSubcommand::WorktreeRemove.hardened().contains(&"--force"));
    assert!(!GitSubcommand::WorktreeRemove.hardened().contains(&"-f"));
}

#[test]
fn the_worktree_list_for_an_older_git_differs_only_by_dropping_its_nul_switch() {
    let nul = GitSubcommand::WorktreeList.hardened();
    let lines = GitSubcommand::WorktreeListLines.hardened();

    assert_eq!(nul.last(), Some(&"-z"));
    assert_eq!(&nul[..nul.len() - 1], lines);
}

#[test]
fn a_diff_or_status_the_runtime_parses_runs_no_driver_and_names_one_path_per_record() {
    for argument in ["--no-ext-diff", "--no-textconv", "--no-renames", "-z"] {
        assert!(GitSubcommand::DiffNameOnly.hardened().contains(&argument));
    }
    for argument in ["--porcelain=v1", "-z", "--untracked-files=all", "--no-renames"] {
        assert!(GitSubcommand::StatusPorcelain.hardened().contains(&argument));
    }
}

#[test]
fn the_config_read_runs_with_the_fixed_switches_on() {
    let arguments = RepositoryFilters::query_arguments();

    assert_eq!(&arguments[..REPOSITORY_PROGRAMS_OFF.len()], REPOSITORY_PROGRAMS_OFF);
    assert_eq!(
        &arguments[REPOSITORY_PROGRAMS_OFF.len()..],
        ["config", "--null", "--show-scope", "--get-regexp", "^filter\\."],
    );
}

struct Answers {
    replies: Mutex<Vec<Result<ProcessOutput, ProcessError>>>,
    programs: Mutex<Vec<String>>,
}

impl Answers {
    fn new(replies: Vec<Result<ProcessOutput, ProcessError>>) -> Self {
        Self {
            replies: Mutex::new(replies),
            programs: Mutex::new(Vec::new()),
        }
    }

    fn exited(code: i32, stdout: &[u8]) -> Result<ProcessOutput, ProcessError> {
        Ok(ProcessOutput {
            completeness: OutputCompleteness::Complete,
            status: ExitStatus::Code(code),
            stdout: stdout.to_vec(),
            stderr: Vec::new(),
        })
    }
}

#[async_trait]
impl ProcessSpawn for Answers {
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError> {
        self.programs
            .lock()
            .expect("a test lock is never poisoned")
            .push(command.program);
        let mut replies = self.replies.lock().expect("a test lock is never poisoned");
        if replies.is_empty() {
            return Err(ProcessError::NotFound("git".to_owned()));
        }
        replies.remove(0)
    }
}

#[test]
fn only_a_missing_git_moves_on_to_the_next_trusted_one() {
    let process = Answers::new(vec![
        Err(ProcessError::NotFound("git".to_owned())),
        Answers::exited(0, b"local\0filter.f.clean\nx\0"),
    ]);

    let git = block_on(SafeGit::prepare(&process, None)).expect("the second git answered");

    assert_eq!(git.program().as_str(), TRUSTED_GIT_PROGRAMS[1]);
    assert_eq!(git.filters.drivers().len(), 1);
}

#[test]
fn a_git_that_failed_to_start_for_any_other_reason_refuses_the_command() {
    let process = Answers::new(vec![Err(ProcessError::SpawnFailed("busy".to_owned()))]);

    assert_eq!(
        block_on(SafeGit::prepare(&process, None)),
        Err(SafeGitRefusalError::ConfigUnreadable),
    );
}

#[test]
fn a_host_with_no_trusted_git_runs_none() {
    let process = Answers::new(Vec::new());

    assert_eq!(
        block_on(SafeGit::prepare(&process, None)),
        Err(SafeGitRefusalError::NoTrustedGit),
    );
    assert_eq!(
        process
            .programs
            .lock()
            .expect("a test lock is never poisoned")
            .as_slice(),
        TRUSTED_GIT_PROGRAMS,
    );
}

#[test]
fn a_held_command_tells_the_model_what_to_do_instead() {
    let message = SafeGitRefusalError::ConfigUnreadable.hold_message();

    assert!(message.starts_with("trogonai-agent did not run this git command"));
    assert!(message.contains("read_file, glob_files or grep_files"));
}

#[test]
fn a_clone_switches_repository_programs_and_untrusted_transports_off() {
    let program = GitProgram::new("/usr/bin/git").expect("a program");
    let url = CloneUrl::new("https://github.com/acme/skills.git").expect("an https url");

    let command = clone_command(&program, &url, Path::new("/tmp/trogonai-skills"));

    assert_eq!(command.program, "/usr/bin/git");
    let mut expected: Vec<String> = CLONE_PROGRAMS_OFF
        .iter()
        .map(|argument| (*argument).to_owned())
        .collect();
    expected.extend(
        [
            "clone",
            "--no-local",
            "--no-hardlinks",
            "--no-recurse-submodules",
            "--depth",
            "1",
            "https://github.com/acme/skills.git",
            "/tmp/trogonai-skills",
        ]
        .map(str::to_owned),
    );
    assert_eq!(command.args, expected);
}

#[test]
fn a_clone_source_must_be_https_or_git_ssh_shorthand() {
    for accepted in ["https://github.com/acme/skills.git", "git@github.com:acme/skills.git"] {
        assert!(CloneUrl::new(accepted).is_ok(), "{accepted} is trusted");
    }
    for refused in [
        "/etc/passwd",
        "./local-repo",
        "../local-repo",
        "file:///etc/passwd",
        "http://example.test/acme/skills.git",
        "git://example.test/acme/skills.git",
        "ext::sh -c touch /tmp/pwned",
        "github.com:acme/skills.git",
    ] {
        assert!(CloneUrl::new(refused).is_err(), "{refused} is not trusted");
    }
}
