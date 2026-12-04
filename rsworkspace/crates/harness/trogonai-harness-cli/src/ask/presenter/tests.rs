//! Unit tests for the `ask::presenter` module.

use std::cell::RefCell;

use trogonai_harness_types::TurnId;
use trogonai_harness_types::lifecycle::{FinishedTool, StartedTool, ToolActivityKind, ToolOutcome};
use trogonai_harness_types::lifecycle_id::ToolLifecycleId;
use trogonai_harness_types::result::ToolOutcomeKind;

use super::*;

/// A [`PresenterOutput`] that remembers every write, for tests.
#[derive(Default)]
struct RecordingOutput {
    stdout: RefCell<Vec<u8>>,
    stderr: RefCell<Vec<u8>>,
}

impl RecordingOutput {
    fn stdout(&self) -> Vec<u8> {
        self.stdout.borrow().clone()
    }

    fn stderr(&self) -> Vec<u8> {
        self.stderr.borrow().clone()
    }
}

#[async_trait(?Send)]
impl PresenterOutput for RecordingOutput {
    async fn write_stdout(&self, bytes: &[u8]) -> Result<(), PresenterError> {
        self.stdout.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }

    fn write_stderr(&self, bytes: &[u8]) -> Result<(), PresenterError> {
        self.stderr.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }
}

fn tool_id() -> ToolLifecycleId {
    ToolLifecycleId::new(
        TurnId::new(1),
        trogonai_harness_types::ToolCallId::new("q-call").expect("valid call id"),
    )
}

#[test]
fn two_pieces_of_assistant_text_with_no_newline_between_them_get_no_separator() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_text(&TextEmission::AssistantRendered("hello".to_owned()))
            .await
            .expect("first push succeeds");
        presenter
            .push_text(&TextEmission::AssistantRendered(" world".to_owned()))
            .await
            .expect("second push succeeds");
    });
    assert_eq!(output.stdout().as_slice(), b"hello world");
}

#[test]
fn a_tool_starting_after_text_with_no_trailing_newline_inserts_a_blank_line() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_text(&TextEmission::AssistantRendered("working on it".to_owned()))
            .await
            .expect("text push succeeds");
        presenter
            .push_tool_lifecycle_now(&ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
                id: tool_id(),
                presentation_group: None,
                reconciles: None,
                tool_name: trogonai_harness_types::ToolName::new("search").expect("valid tool name"),
                activity_kind: ToolActivityKind::Read,
                arguments_json: None,
                place_after_current_transcript: false,
                resolved_display_target: None,
            }))
            .expect("lifecycle push succeeds");
        presenter
            .push_text(&TextEmission::AssistantRendered("done".to_owned()))
            .await
            .expect("final text push succeeds");
    });
    assert_eq!(output.stdout().as_slice(), b"working on it\n\ndone");
}

#[test]
fn a_tool_starting_after_text_ending_in_one_newline_inserts_exactly_one_more() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_text(&TextEmission::AssistantRendered("line one\n".to_owned()))
            .await
            .expect("text push succeeds");
        presenter.request_boundary();
        presenter
            .push_text(&TextEmission::AssistantRendered("line two".to_owned()))
            .await
            .expect("final text push succeeds");
    });
    assert_eq!(output.stdout().as_slice(), b"line one\n\nline two");
}

#[test]
fn a_tool_starting_before_any_output_inserts_no_separator() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    presenter
        .push_tool_lifecycle_now(&ToolLifecycleEvent::AuthoritativeStarted(StartedTool {
            id: tool_id(),
            presentation_group: None,
            reconciles: None,
            tool_name: trogonai_harness_types::ToolName::new("search").expect("valid tool name"),
            activity_kind: ToolActivityKind::Read,
            arguments_json: None,
            place_after_current_transcript: false,
            resolved_display_target: None,
        }))
        .expect("lifecycle push succeeds");
    assert_eq!(output.stderr().as_slice(), b"> search\n");
}

#[test]
fn raw_source_text_never_reaches_the_presenter() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_text(&TextEmission::AssistantSource("ignored".to_owned()))
            .await
            .expect("push succeeds");
    });
    assert!(output.stdout().is_empty());
}

#[test]
fn a_notice_gets_the_same_prefix_the_no_presenter_fallback_uses() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_notice(&SemanticNotice::new(
                "system",
                trogonai_harness_types::notice::NoticeTone::Information,
                "a thing happened",
            ))
            .await
            .expect("push succeeds");
    });
    assert_eq!(output.stderr().as_slice(), b"[notice] a thing happened\n");
}

#[test]
fn a_diff_block_writes_only_its_preview_to_standard_error() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    futures_executor::block_on(async {
        presenter
            .push_diff_block(&DiffEntryPayload {
                preview: b"- old\n+ new\n".to_vec(),
                additions: 1,
                deletions: 1,
                full: None,
            })
            .await
            .expect("push succeeds");
    });
    assert_eq!(output.stderr().as_slice(), b"- old\n+ new\n");
}

#[test]
fn a_finished_tool_writes_its_outcome_summary() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    presenter
        .push_tool_lifecycle_now(&ToolLifecycleEvent::Terminal(FinishedTool {
            id: tool_id(),
            outcome: ToolOutcome::new(ToolOutcomeKind::Completed, "search finished"),
            result: None,
            result_memory: None,
            command_artifact_handle: None,
        }))
        .expect("push succeeds");
    assert_eq!(output.stderr().as_slice(), b"< search finished\n");
}

#[test]
fn a_raw_presenter_has_no_semantic_sink() {
    let output = Rc::new(RecordingOutput::default());
    let presenter = RawPresenter::new(output.clone());
    assert!(presenter.semantic_sink().is_none());
}
