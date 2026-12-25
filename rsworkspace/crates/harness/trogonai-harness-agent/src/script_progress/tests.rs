use std::num::NonZeroU64;

use futures_executor::block_on;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::hash::ContentHash;
use trogonai_harness_types::{Message, ModelId, ToolCall, ToolName, ToolStatus};

use super::*;
use crate::checkpoint::{
    InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute, persist_recovery_checkpoint,
};
use crate::recovery::{FailureCause, Strategy, ToolEvidence};
use crate::runtime_deps::CheckpointNotKeptError;

/// A store holding one checkpoint, which it reads back.
#[derive(Default)]
struct Kept {
    checkpoint: RefCell<Option<RecoveryCheckpoint>>,
    writes: RefCell<usize>,
}

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Kept {
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        *self.checkpoint.borrow_mut() = Some(checkpoint);
        *self.writes.borrow_mut() += 1;
        Ok(())
    }

    async fn current(&self) -> Option<RecoveryCheckpoint> {
        self.checkpoint.borrow().clone()
    }
}

impl Kept {
    /// What the checkpoint answers for `call`.
    fn answer(&self, call: &str) -> String {
        self.checkpoint
            .borrow()
            .as_ref()
            .expect("a checkpoint")
            .execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .find(|result| result.call.as_ref() == call)
            .expect("the call is answered")
            .output
            .clone()
    }
}

fn id(name: &str) -> ToolCallId {
    ToolCallId::new(name).expect("a call id")
}

/// The checkpoint written before a round of calls runs: `calls` asked for,
/// each answered as interrupted.
fn before_calls_run(store: &Kept, calls: &[(&str, &str)]) {
    let calls: Vec<ToolCall> = calls
        .iter()
        .map(|(call, tool)| ToolCall::local(id(call), ToolName::new(*tool).expect("a tool name"), "{}".to_owned()))
        .collect();
    let mut messages = vec![Message::assistant(None, calls.clone())];
    messages.extend(
        calls
            .into_iter()
            .map(|call| Message::tool_result(call.id, call.name, INTERRUPTED_TOOL_OUTPUT, ToolStatus::Error)),
    );
    block_on(persist_recovery_checkpoint(
        Some(store),
        &FixedClock::new(),
        InterruptedTurn {
            turn_id: NonZeroU64::new(3).expect("three"),
            user: UserTurn::new("tidy the issues"),
            current_turn_messages: &messages,
        },
        RecoveryDecision {
            cause: FailureCause::ProviderUnavailable,
            strategy: Some(Strategy::ContinueResponse),
            tool_state: ToolEvidence::Uncertain,
            assistant_source: String::new(),
            route: RecoveryRoute::new(ModelId::new("qwen/qwen3").expect("a model"), false, false),
            attempts: RecoveryAttempts::new(10, 1).reserving(),
        },
        &Tracer::default(),
        TraceContext::default(),
    ))
    .expect("the checkpoint is kept");
}

fn answer(call: &str, ordinal: u32, answer: RecordedAnswer) -> ScriptAnswer {
    ScriptAnswer {
        call: id(call),
        ordinal,
        request: ContentHash::of(b"request"),
        answer,
    }
}

#[test]
fn a_resumed_session_names_each_finished_call_and_the_one_still_running() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script")]);
    let progress = ScriptProgress::new(&store);
    block_on(async {
        progress
            .started(ScriptStart {
                call: id("script"),
                started_at_ms: 0,
            })
            .await;
        progress
            .answered(answer("script", 0, RecordedAnswer::Value("[]".into())))
            .await;
        progress
            .call_starting(&id("script"), 1, "mcp__github__list_issues")
            .await;
        progress
            .answered(answer("script", 1, RecordedAnswer::Value("[]".into())))
            .await;
        progress
            .call_starting(&id("script"), 2, "mcp__github__close_issue")
            .await;
        progress
            .answered(answer("script", 2, RecordedAnswer::Refused("denied".into())))
            .await;
        progress
            .call_starting(&id("script"), 3, "mcp__github__add_comment")
            .await;
    });
    assert_eq!(
        store.answer("script"),
        format!(
            "{HEAD}\nThe script had made 3 tool calls and 1 catalogue lookup:\n\
                 - mcp__github__list_issues: finished\n\
                 - mcp__github__close_issue: refused\n\
                 - mcp__github__add_comment: still running when the session stopped; it may have executed\n\
                 Calls the script would have made after these never started."
        )
    );
}

#[test]
fn a_script_whose_calls_all_finished_says_nothing_was_running() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script")]);
    let progress = ScriptProgress::new(&store);
    block_on(async {
        progress.call_starting(&id("script"), 0, "mcp__t__one").await;
        progress
            .answered(answer("script", 0, RecordedAnswer::Value("{}".into())))
            .await;
    });
    let told = store.answer("script");
    assert!(told.contains("- mcp__t__one: finished"), "{told}");
    assert!(
        told.ends_with("No call was running when the session stopped, and the script's result was not kept."),
        "{told}"
    );
}

#[test]
fn other_calls_in_the_same_round_keep_their_interrupted_answer() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script"), ("edit", "edit_file")]);
    let progress = ScriptProgress::new(&store);
    block_on(progress.call_starting(&id("script"), 0, "mcp__t__one"));
    assert!(store.answer("script").starts_with(HEAD));
    assert_eq!(store.answer("edit"), INTERRUPTED_TOOL_OUTPUT);
}

#[test]
fn a_call_already_written_down_with_its_result_is_not_overwritten() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script")]);
    // The program finished and the next checkpoint kept its real result.
    {
        let mut kept = store.checkpoint.borrow_mut();
        let result = kept
            .as_mut()
            .expect("a checkpoint")
            .execution
            .tool_steps
            .iter_mut()
            .flat_map(|step| step.tool_results.iter_mut())
            .next()
            .expect("the script's answer");
        result.output = "{\"done\":true}".to_owned();
    }
    let writes = *store.writes.borrow();
    let progress = ScriptProgress::new(&store);
    block_on(progress.call_starting(&id("script"), 0, "mcp__t__late"));
    assert_eq!(store.answer("script"), "{\"done\":true}");
    assert_eq!(*store.writes.borrow(), writes, "nothing was written");
}

#[test]
fn a_lookup_alone_is_counted_without_a_write() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script")]);
    let writes = *store.writes.borrow();
    let progress = ScriptProgress::new(&store);
    block_on(progress.answered(answer("script", 0, RecordedAnswer::Value("{}".into()))));
    assert_eq!(*store.writes.borrow(), writes);
    assert_eq!(store.answer("script"), INTERRUPTED_TOOL_OUTPUT);
}

#[test]
fn a_store_that_cannot_read_its_checkpoint_back_is_left_alone() {
    struct WriteOnly;
    #[async_trait(?Send)]
    impl RecoveryCheckpointStore for WriteOnly {
        async fn set(&self, _: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
            panic!("nothing is written without a checkpoint to refine");
        }
    }
    let progress = ScriptProgress::new(&WriteOnly);
    block_on(progress.call_starting(&id("script"), 0, "mcp__t__one"));
}

#[test]
fn a_checkpoint_that_holds_the_retired_name_is_kept_exact_too() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "mcp_run_script")]);
    let progress = ScriptProgress::new(&store);
    block_on(async {
        progress
            .started(ScriptStart {
                call: id("script"),
                started_at_ms: 0,
            })
            .await;
        progress.call_starting(&id("script"), 0, "mcp_docs_write").await;
    });
    let told = store.answer("script");
    assert!(told.contains("- mcp_docs_write: still running"), "{told}");
}
