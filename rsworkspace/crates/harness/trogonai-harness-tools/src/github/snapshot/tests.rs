use futures_executor::block_on;
use trogonai_harness_host::{ExitStatus, ProcessError};

use trogonai_harness_workspace::{REPOSITORY_PROGRAMS_OFF, TRUSTED_GIT_PROGRAMS};

use crate::github::scripted::Scripted;

use super::*;

#[test]
fn a_snapshot_git_could_not_answer_still_names_every_section() {
    assert_eq!(
        Sections::default().render(),
        "Git snapshot\nBranch: unavailable\n\
             \nStatus:\nunavailable\n\
             \nRecent commits:\nunavailable\n\
             \nStaged diff stat:\nnone\n\
             \nUnstaged diff stat:\nnone\n",
    );
}

#[test]
fn a_populated_snapshot_keeps_the_layout_byte_for_byte() {
    let sections = Sections {
        branch: Some("main".to_owned()),
        status: Some("## main\n M src/main.rs".to_owned()),
        log: Some("abc123 first\n".to_owned()),
        staged: Some(" src/main.rs | 2 ++".to_owned()),
        unstaged: Some(" crates/core/tools/trogonai_harness_tools/src/github.rs | 5 +++++".to_owned()),
    };
    assert_eq!(
        sections.render(),
        "Git snapshot\nBranch: main\n\
             \nStatus:\n## main\n M src/main.rs\n\
             \nRecent commits:\nabc123 first\n\
             \nStaged diff stat:\n src/main.rs | 2 ++\n\
             \nUnstaged diff stat:\n crates/core/tools/trogonai_harness_tools/src/github.rs | 5 +++++\n",
    );
}

fn no_repository_filters() -> Result<trogonai_harness_host::ProcessOutput, ProcessError> {
    Scripted::ended(ExitStatus::Code(1), "", "")
}

#[test]
fn every_read_runs_a_trusted_git_with_the_repository_programs_off() {
    let host = Scripted::new(vec![Scripted::ended(
        ExitStatus::Code(0),
        "local\0filter.planted.clean\n./run-me\0",
        "",
    )]);

    block_on(git_snapshot(&host));

    let commands = host.commands();
    assert_eq!(commands.len(), 7, "one config read and six questions");
    for words in &commands {
        assert!(TRUSTED_GIT_PROGRAMS.contains(&words[0].as_str()), "{words:?}");
        assert_eq!(&words[1..=REPOSITORY_PROGRAMS_OFF.len()], REPOSITORY_PROGRAMS_OFF);
    }
    for words in &commands[1..] {
        assert!(words.contains(&"filter.planted.clean=".to_owned()), "{words:?}");
    }
}

#[test]
fn a_repository_whose_filters_cannot_be_switched_off_is_not_read() {
    let host = Scripted::new(vec![Scripted::ended(
        ExitStatus::Code(0),
        "local\0filter.a=b.clean\n./run-me\0",
        "",
    )]);

    let snapshot = block_on(git_snapshot(&host));

    assert!(!snapshot.in_repository());
    assert_eq!(snapshot.text(), Sections::default().render());
    assert_eq!(host.commands().len(), 1, "only the config was read");
}

#[test]
fn a_snapshot_asks_git_six_questions_in_a_fixed_order() {
    let host = Scripted::new(vec![
        no_repository_filters(),
        Scripted::wrote("true\n"),
        Scripted::wrote("feature\n"),
        Scripted::wrote("## feature\n"),
        Scripted::wrote("abc123 first\n"),
        Scripted::wrote(""),
        Scripted::wrote(" src/main.rs | 1 +\n"),
    ]);

    let snapshot = block_on(git_snapshot(&host));

    assert!(snapshot.in_repository());
    assert_eq!(
        snapshot.text(),
        "Git snapshot\nBranch: feature\n\
             \nStatus:\n## feature\n\
             \nRecent commits:\nabc123 first\n\
             \nStaged diff stat:\nnone\n\
             \nUnstaged diff stat:\nsrc/main.rs | 1 +\n",
        "git prints a leading space on a diff stat and the trim takes it",
    );
    let asked: Vec<String> = host.commands()[1..]
        .iter()
        .map(|words| words[1 + REPOSITORY_PROGRAMS_OFF.len()..].join(" "))
        .collect();
    assert_eq!(
        asked,
        [
            "rev-parse --is-inside-work-tree",
            "branch --show-current",
            "status --ignore-submodules=all --short --branch",
            "log --no-ext-diff --no-textconv --ignore-submodules=all --oneline -5",
            "diff --no-ext-diff --no-textconv --ignore-submodules=all --stat --cached",
            "diff --no-ext-diff --no-textconv --ignore-submodules=all --stat",
        ],
    );
}

#[test]
fn a_git_that_cannot_run_leaves_a_snapshot_rather_than_no_answer() {
    let host = Scripted::new(vec![
        Err(ProcessError::NotFound("git".to_owned())),
        Err(ProcessError::NotFound("git".to_owned())),
        Err(ProcessError::NotFound("git".to_owned())),
        Err(ProcessError::NotFound("git".to_owned())),
        Err(ProcessError::NotFound("git".to_owned())),
        Err(ProcessError::NotFound("git".to_owned())),
    ]);

    let snapshot = block_on(git_snapshot(&host));

    assert!(!snapshot.in_repository());
    assert_eq!(snapshot.text(), Sections::default().render());
}

#[test]
fn a_git_killed_by_a_signal_reads_as_no_answer_and_not_as_a_crash() {
    let host = Scripted::new(vec![Scripted::ended(ExitStatus::Signal(9), "true\n", "")]);

    let git = SafeGit::new(
        trogonai_harness_workspace::GitProgram::new("/usr/bin/git").expect("a program"),
        trogonai_harness_workspace::RepositoryFilters::default(),
    );

    assert_eq!(
        block_on(run_git(&host, &git, &[], &["rev-parse", "--is-inside-work-tree"])),
        None,
    );
}

#[test]
fn only_the_exact_word_git_prints_counts_as_being_in_a_repository() {
    let host = Scripted::new(vec![no_repository_filters(), Scripted::wrote("truthy\n")]);

    assert!(!block_on(git_snapshot(&host)).in_repository());
}
