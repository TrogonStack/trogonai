//! A turn shows the agent the notes it keeps and asks for them when it changed files without them.

use super::*;

use std::path::Path;
use std::sync::Arc;

use super::finish_review_acceptance_tests::{changed, done, run};
use crate::project_notes::{NOTES_PATH, ProjectNotes, update_note};
use trogonai_harness_host::memory::MemoryFileSystem;

fn keeping(files: &MemoryFileSystem) -> RuntimeConfig {
    let mut config = a_config();
    config.project_notes = Some(ProjectNotes::under(Arc::new(files.clone()), Path::new("/w")));
    config
}

/// The requests whose messages contain `text`, one count per request.
fn mentions(requests: &[ProviderRequest], text: &str) -> Vec<usize> {
    requests
        .iter()
        .map(|request| {
            request
                .messages
                .iter()
                .filter(|message| message.content().is_some_and(|content| content.contains(text)))
                .count()
        })
        .collect()
}

#[test]
fn a_turn_opens_with_the_notes_earlier_sessions_kept() {
    let files = MemoryFileSystem::new().with_file(Path::new("/w").join(NOTES_PATH), "exit 3 on user errors");
    let (_, requests) = run(&keeping(&files), vec![done("hello")]);

    assert_eq!(mentions(&requests, "exit 3 on user errors"), [1]);
}

#[test]
fn an_answer_after_changes_that_left_the_notes_alone_goes_back_once() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let (rig, requests) = run(&keeping(&files), vec![changed(), done("all done"), done("still done")]);

    assert_eq!(mentions(&requests, &update_note()), [0, 0, 1]);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("still done"));
    assert!(rig.traced().contains("project_notes_update_requested"));
}

#[test]
fn a_turn_that_changed_nothing_is_not_asked_for_notes() {
    let files = MemoryFileSystem::new().with_directory("/w");
    let (rig, requests) = run(&keeping(&files), vec![done("hello")]);

    assert_eq!(requests.len(), 1);
    assert!(!rig.traced().contains("project_notes_update_requested"));
}

#[test]
fn a_runtime_that_keeps_no_notes_says_nothing_about_them() {
    let (_, requests) = run(&a_config(), vec![changed(), done("all done")]);

    assert_eq!(requests.len(), 2);
    assert_eq!(mentions(&requests, NOTES_PATH), [0, 0]);
}
