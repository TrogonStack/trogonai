use trogonai_harness_types::hash::ContentHash;

use super::*;
use crate::file_change::ChangedPath;

fn created(path: &str) -> FileChange {
    FileChange::Created {
        path: ChangedPath::new(path),
    }
}

fn write_tool() -> ToolName {
    ToolName::new("write_file").expect("a tool name")
}

fn started(log: &mut ChangeLog, ordinal: u32, path: &str) {
    log.start(Starting {
        ordinal,
        tool: write_tool(),
        change: created(path),
        said: None,
    });
}

fn made(log: &mut ChangeLog, ordinal: u32, path: &str) {
    started(log, ordinal, path);
    log.end(ordinal, Some(ChangeEnding::Made), None);
}

#[test]
fn a_log_with_nothing_in_it_says_nothing() {
    let mut log = ChangeLog::default();
    started(&mut log, 0, "a.txt");
    log.end(0, Some(ChangeEnding::NothingChanged), None);
    assert_eq!(log.tell(1_000), "");
    assert!(!log.may_have_changed());
}

#[test]
fn each_ending_is_told_apart() {
    let mut log = ChangeLog::default();
    made(&mut log, 0, "made.txt");
    started(&mut log, 1, "failed.txt");
    log.end(1, Some(ChangeEnding::Failed), Some("disk full\nreally".to_owned()));
    started(&mut log, 2, "unknown.txt");
    log.end(2, None, Some("cancelled".to_owned()));
    log.never_started(1);
    let told = log.tell(10_000);
    let lines: Vec<&str> = told.trim_start().lines().collect();
    assert_eq!(lines[1], "- created made.txt");
    assert!(
        lines[2].starts_with("- write_file failed on failed.txt: disk full"),
        "{told}"
    );
    assert!(lines[2].contains("really"), "a reason stays on its line: {told}");
    assert!(
        lines[3].starts_with("- write_file on unknown.txt was stopped partway"),
        "{told}"
    );
    assert_eq!(lines[4], "- 1 change it asked for never started");
}

#[test]
fn what_the_person_said_while_approving_reaches_the_model() {
    let mut log = ChangeLog::default();
    log.start(Starting {
        ordinal: 0,
        tool: write_tool(),
        change: created("a.txt"),
        said: Some("only this once".to_owned()),
    });
    log.end(0, Some(ChangeEnding::Made), None);
    assert!(log.tell(1_000).ends_with("- created a.txt (they said: only this once)"));
}

#[test]
fn a_list_that_does_not_fit_says_how_many_it_leaves_out() {
    let mut log = ChangeLog::default();
    for ordinal in 0..20 {
        made(&mut log, ordinal, &format!("{ordinal}-{}", "p".repeat(400)));
    }
    let told = log.tell(2_000);
    assert!(told.len() <= 2_000, "{} bytes", told.len());
    let listed = told.matches("\n- created").count();
    assert!(listed > 0);
    assert!(
        told.ends_with(&format!("\n- and {} more, too many to list here", 20 - listed)),
        "{told}"
    );
    // However little room there is, that there were changes is said.
    assert!(log.tell(0).contains("and 20 more"));
}

#[test]
fn a_run_dropped_before_it_could_say_anything_is_told_about_afterwards() {
    let mut log = ChangeLog::default();
    made(&mut log, 0, "a.txt");
    started(&mut log, 1, "b.txt");
    let (changes, untold) = log.into_parts("cancelled", 1_000);
    assert!(changes.may_have_changed);
    let untold = untold.expect("an account");
    assert!(
        untold.contains("- created a.txt") && untold.contains("b.txt was stopped partway"),
        "{untold}"
    );
}

#[test]
fn an_account_the_result_carries_is_not_told_twice_and_one_it_lost_is_told_again() {
    let log = || {
        let mut log = ChangeLog::default();
        made(&mut log, 0, "a.txt");
        log
    };
    let mut kept = log();
    let told = kept.tell(1_000);
    assert_eq!(kept.into_parts(&format!("1{told}"), 1_000).1, None);
    let mut lost = log();
    let told = lost.tell(1_000);
    assert_eq!(lost.into_parts("the worker lost its claim", 1_000).1, Some(told));
}

#[test]
fn a_change_that_was_not_made_after_all_leaves_the_interrupted_runs_alone() {
    let mut log = ChangeLog::default();
    log.carry_over(&[RecordedChange {
        ordinal: 0,
        request: ContentHash::of(b"request"),
        tool: write_tool(),
        change: created("earlier.txt"),
        ending: Some(ChangeEnding::Made),
    }]);
    started(&mut log, 0, "now.txt");
    log.withdraw(0);
    assert_eq!(
        log.tell(1_000).lines().last(),
        Some("- created earlier.txt (by the run that was interrupted)")
    );
}
