//! Before the first turn of a new session, the notes are checked against what
//! the user said in the sessions since they were last checked, once per session.

use super::*;

use std::path::Path;
use std::sync::Arc;

use crate::project_notes::{NOTES_PATH, ProjectNotes};
use trogonai_harness_host::fs::FileSystem as _;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_session::project_transcripts::{ProjectTranscript, Speaker, TranscriptEntry, TranscriptTurn};
use trogonai_harness_types::{SessionId, UnixMillis};

const WRONG_NOTE: &str = "indent with tabs";
const USER_SAID: &str = "always indent with spaces, never tabs";
const FIXED_NOTE: &str = "indent with spaces, never tabs";

/// One earlier session in which the user said [`USER_SAID`].
fn earlier_session() -> Arc<[ProjectTranscript]> {
    vec![ProjectTranscript {
        id: SessionId::new("first").expect("a session name"),
        created_at: UnixMillis::new(1),
        updated_at: UnixMillis::new(1),
        turns: vec![TranscriptTurn {
            entries: vec![TranscriptEntry {
                speaker: Speaker::User,
                text: USER_SAID.to_owned(),
            }],
            cut_off: false,
        }],
    }]
    .into()
}

fn notes_file() -> std::path::PathBuf {
    Path::new("/w").join(NOTES_PATH)
}

/// A workspace whose notes carry [`WRONG_NOTE`].
fn planted() -> MemoryFileSystem {
    MemoryFileSystem::new().with_file(notes_file(), WRONG_NOTE)
}

fn reviewing(files: &MemoryFileSystem) -> RuntimeConfig {
    let mut config = a_config();
    config.project_notes = Some(ProjectNotes::under(Arc::new(files.clone()), Path::new("/w")));
    config.notes_review = Some(earlier_session());
    config
}

fn run(config: &RuntimeConfig, job: &QueuedPrompt, answers: Vec<ProviderCompletion>) -> (Rig, Vec<ProviderRequest>) {
    let rig = Rig::new();
    let provider = Answering::with(answers);
    rig.run(config, job, &Serving(provider.clone())).expect("the turn runs");
    let requests = provider.requests();
    (rig, requests)
}

fn says(request: &ProviderRequest, text: &str) -> bool {
    request
        .messages
        .iter()
        .any(|message| message.content().is_some_and(|content| content.contains(text)))
}

fn notes(files: &MemoryFileSystem) -> String {
    futures_executor::block_on(files.read_to_string(&notes_file())).expect("the notes are there")
}

#[test]
fn a_note_the_user_contradicted_is_replaced_before_the_first_turn_reads_the_notes() {
    let files = planted();
    let (rig, requests) = run(
        &reviewing(&files),
        &yolo_job(),
        vec![
            answering(Some(FIXED_NOTE), FinishReason::Stop),
            answering(Some("hello"), FinishReason::Stop),
        ],
    );

    assert_eq!(requests.len(), 2);
    assert!(
        says(&requests[0], USER_SAID) && says(&requests[0], WRONG_NOTE),
        "the review sees both"
    );
    assert!(says(&requests[1], FIXED_NOTE));
    assert!(
        !says(&requests[1], WRONG_NOTE),
        "the turn is never shown the wrong note"
    );
    assert_eq!(notes(&files), format!("{FIXED_NOTE}\n"));
    assert!(rig.traced().contains("notes_review_rewritten"));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn an_earlier_session_is_reviewed_once() {
    let files = planted();
    let config = reviewing(&files);
    run(
        &config,
        &yolo_job(),
        vec![
            answering(Some(FIXED_NOTE), FinishReason::Stop),
            answering(Some("hello"), FinishReason::Stop),
        ],
    );

    let (rig, requests) = run(
        &config,
        &yolo_job(),
        vec![answering(Some("hello again"), FinishReason::Stop)],
    );

    assert_eq!(requests.len(), 1, "the next session goes straight to its turn");
    assert!(says(&requests[0], FIXED_NOTE));
    assert!(!rig.traced().contains("notes_review"));
}

fn checked_sessions(config: &RuntimeConfig) -> crate::notes_review::Reviewed {
    let notes = config.project_notes.as_ref().expect("the notes are kept");
    futures_executor::block_on(crate::notes_review::Reviewed::read(notes))
}

#[test]
fn a_checked_session_reads_as_unchanged_until_it_is_written_again() {
    let files = planted();
    let config = reviewing(&files);
    let first = SessionId::new("first").expect("a session name");
    assert!(!checked_sessions(&config).unchanged(&first, UnixMillis::new(1)));

    run(
        &config,
        &yolo_job(),
        vec![
            answering(Some(FIXED_NOTE), FinishReason::Stop),
            answering(Some("hello"), FinishReason::Stop),
        ],
    );

    let checked = checked_sessions(&config);
    assert!(checked.unchanged(&first, UnixMillis::new(1)));
    assert!(
        !checked.unchanged(&first, UnixMillis::new(2)),
        "a session written since is read again"
    );
}

#[test]
fn a_session_written_again_without_new_turns_is_marked_unchanged_without_another_review() {
    let files = planted();
    let mut config = reviewing(&files);
    run(
        &config,
        &yolo_job(),
        vec![
            answering(Some(FIXED_NOTE), FinishReason::Stop),
            answering(Some("hello"), FinishReason::Stop),
        ],
    );
    let rewritten: Vec<ProjectTranscript> = earlier_session()
        .iter()
        .cloned()
        .map(|session| ProjectTranscript {
            updated_at: UnixMillis::new(2),
            ..session
        })
        .collect();
    config.notes_review = Some(rewritten.into());
    let first = SessionId::new("first").expect("a session name");
    assert!(!checked_sessions(&config).unchanged(&first, UnixMillis::new(2)));

    let (_, requests) = run(
        &config,
        &yolo_job(),
        vec![answering(Some("hello again"), FinishReason::Stop)],
    );

    assert_eq!(requests.len(), 1, "nothing new to review");
    assert!(
        checked_sessions(&config).unchanged(&first, UnixMillis::new(2)),
        "the next session need not read it again"
    );
}

#[test]
fn a_resumed_session_is_not_reviewed() {
    let files = planted();
    let mut job = yolo_job();
    job.history.push(HistoryTurn::Assistant(Box::new(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::UserTurn::new("earlier in this session"),
            "answered",
        ),
    )));

    let (_, requests) = run(
        &reviewing(&files),
        &job,
        vec![answering(Some("hello"), FinishReason::Stop)],
    );

    assert_eq!(requests.len(), 1);
    assert_eq!(notes(&files), WRONG_NOTE);
}

#[test]
fn a_review_that_fails_leaves_the_notes_and_the_turn_goes_on() {
    let files = planted();
    let rig = Rig::new();
    let provider = Answering::scripted(vec![
        Err(ProviderError::Malformed("no review today".into())),
        Ok(answering(Some("hello"), FinishReason::Stop)),
    ]);
    rig.run(&reviewing(&files), &yolo_job(), &Serving(provider.clone()))
        .expect("the turn runs");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    assert!(says(&requests[1], WRONG_NOTE));
    assert_eq!(notes(&files), WRONG_NOTE);
    assert!(rig.traced().contains("notes_review_failed") && rig.traced().contains("reason=model_unavailable"));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_review_that_answers_with_nothing_leaves_the_notes() {
    let files = planted();
    let (rig, requests) = run(
        &reviewing(&files),
        &yolo_job(),
        vec![
            answering(Some("  "), FinishReason::Stop),
            answering(Some("hello"), FinishReason::Stop),
        ],
    );

    assert!(says(&requests[1], WRONG_NOTE));
    assert_eq!(notes(&files), WRONG_NOTE);
    assert!(rig.traced().contains("notes_review_failed") && rig.traced().contains("reason=answer_not_notes"));
}
