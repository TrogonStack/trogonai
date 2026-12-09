//! A turn shows the agent the notes it keeps, asks for them when it changed files without them,
//! and sends an answer back when someone else changed them after the turn read them.

use super::*;

use std::path::Path;
use std::sync::Arc;

use super::finish_review_acceptance_tests::{changed, done, run, tool_step};
use crate::parallel_execution::ToolRunError;
use crate::project_notes::{NOTES_PATH, ProjectNotes, update_note};
use crate::runtime_deps::ToolExecutor;
use crate::step_dispatch::SerialCallSurfaces;
use crate::tool_contracts::{ToolExecutionRequest, ToolExecutionResult};
use async_trait::async_trait;
use trogonai_harness_host::fs::FileSystem as _;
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

/// Runs every call as one during which another session rewrites the notes,
/// the way a teammate sharing the workspace would while this turn waits on it.
struct Teammate {
    files: MemoryFileSystem,
    writes: &'static str,
}

#[async_trait(?Send)]
impl ToolExecutor for Teammate {
    async fn execute(&self, _request: ToolExecutionRequest<'_>) -> Result<ToolExecutionResult, ToolRunError> {
        self.files
            .write(&Path::new("/w").join(NOTES_PATH), self.writes.as_bytes())
            .await
            .expect("the teammate writes the notes");
        Ok(ToolExecutionResult::success("the team replied"))
    }

    fn format_error(&self, _tool_name: &ToolName, error: &ToolRunError) -> String {
        error.label().to_owned()
    }
}

/// A turn whose one tool call waits on a teammate who leaves the notes saying `writes`.
fn with_teammate(
    files: &MemoryFileSystem,
    writes: &'static str,
    answers: Vec<ProviderCompletion>,
) -> (Rig, Vec<ProviderRequest>) {
    let rig = Rig::new();
    let config = keeping(files);
    let teammate = Teammate {
        files: files.clone(),
        writes,
    };
    let provider = Answering::with(answers);
    crate::step_dispatch::tests::with_permissive_tools(&config.cancel, |baseline| {
        let tools = ToolDispatchSeams {
            executor: &teammate,
            surfaces: SerialCallSurfaces { ..baseline.surfaces },
            ..*baseline
        };
        rig.run_with_tools(
            &config,
            &yolo_job(),
            &Serving(provider.clone()),
            &VerifiedAttachments::none(),
            Some(&tools),
        )
        .expect("the turn runs");
    });
    let requests = provider.requests();
    (rig, requests)
}

fn asks_the_team() -> ProviderCompletion {
    tool_step("ask", "read_file", "{}".to_owned())
}

#[test]
fn an_answer_after_a_teammate_changed_the_notes_goes_back_with_the_change() {
    let files = MemoryFileSystem::new().with_file(Path::new("/w").join(NOTES_PATH), "deploy region: eu-1");
    let (rig, requests) = with_teammate(
        &files,
        "deploy region: us-2",
        vec![asks_the_team(), done("deploying to eu-1"), done("deploying to us-2")],
    );

    assert_eq!(mentions(&requests, "+ deploy region: us-2"), [0, 0, 1]);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("deploying to us-2"));
    assert!(rig.traced().contains("project_notes_changed_elsewhere"));
}

#[test]
fn an_answer_on_notes_nobody_else_changed_finishes() {
    let files = MemoryFileSystem::new().with_file(Path::new("/w").join(NOTES_PATH), "deploy region: eu-1");
    let (rig, requests) = with_teammate(
        &files,
        "deploy region: eu-1",
        vec![asks_the_team(), done("deploying to eu-1")],
    );

    assert_eq!(requests.len(), 2);
    assert!(!rig.traced().contains("project_notes_changed_elsewhere"));
}
