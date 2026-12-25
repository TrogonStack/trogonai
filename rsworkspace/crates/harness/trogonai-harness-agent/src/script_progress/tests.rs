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
use crate::file_change::FileChange;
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

fn change_start(ordinal: u32, path: &str) -> ScriptChangeStart {
    ScriptChangeStart {
        call: id("script"),
        ordinal,
        request: ContentHash::of(b"request"),
        tool: ToolName::new("edit_file").expect("a tool name"),
        change: FileChange::Edited {
            path: crate::file_change::ChangedPath::new(path),
        }
        .into(),
    }
}

fn command_start(ordinal: u32, command: &str) -> ScriptChangeStart {
    ScriptChangeStart {
        tool: ToolName::new("shell").expect("a tool name"),
        change: ScriptChange::ran(crate::script_change::CommandLine::of(command)),
        ..change_start(ordinal, "")
    }
}

fn change_end(ordinal: u32, ending: ChangeEnding, answer: RecordedAnswer) -> ScriptChangeEnd {
    ScriptChangeEnd {
        call: id("script"),
        ordinal,
        ending,
        answer,
    }
}

#[test]
fn a_resumed_session_names_the_files_changed_and_the_change_that_was_running() {
    let store = Kept::default();
    before_calls_run(&store, &[("script", "run_script")]);
    let progress = ScriptProgress::new(&store);
    block_on(async {
        for (ordinal, path, ending, answer) in [
            (
                0,
                "made.txt",
                ChangeEnding::Made,
                RecordedAnswer::Value("\"ok\"".into()),
            ),
            (
                1,
                "same.txt",
                ChangeEnding::NothingChanged,
                RecordedAnswer::Value("\"ok\"".into()),
            ),
            (
                2,
                "failed.txt",
                ChangeEnding::Failed,
                RecordedAnswer::Refused("disk full".into()),
            ),
        ] {
            progress
                .change_starting(change_start(ordinal, path))
                .await
                .expect("kept");
            progress.change_ended(change_end(ordinal, ending, answer)).await;
        }
        progress
            .change_starting(change_start(3, "running.txt"))
            .await
            .expect("kept");
    });
    assert_eq!(
        store.answer("script"),
        format!(
            "{HEAD}\nThe script had made 4 tool calls:\n\
                 - edit_file: finished\n\
                 - edit_file: finished\n\
                 - edit_file: failed\n\
                 - edit_file: still running when the session stopped; it may have executed\n\
                 Files it changed or may have changed:\n\
                 - edited made.txt\n\
                 - edit_file failed on failed.txt\n\
                 - edit_file on running.txt was stopped partway: it may have taken effect, so check before changing it again\n\
                 Calls the script would have made after these never started."
        )
    );
}

#[test]
fn a_resumed_session_names_the_commands_with_their_exit_codes_and_the_one_that_was_running() {
    for (edits, header) in [
        (false, "Commands it ran or may have run:"),
        (true, "Files it changed and commands it ran, or may have, in order:"),
    ] {
        let store = Kept::default();
        before_calls_run(&store, &[("script", "run_script")]);
        let progress = ScriptProgress::new(&store);
        block_on(async {
            if edits {
                let made = RecordedAnswer::Value("\"ok\"".into());
                progress.change_starting(change_start(0, "a.txt")).await.expect("kept");
                progress.change_ended(change_end(0, ChangeEnding::Made, made)).await;
            }
            let answer = RecordedAnswer::Value(r#"{"exitCode":3}"#.into());
            progress
                .change_starting(command_start(1, "make test"))
                .await
                .expect("kept");
            progress
                .change_ended(change_end(1, ChangeEnding::Exited(3), answer))
                .await;
            progress
                .change_starting(command_start(2, "make deploy"))
                .await
                .expect("kept");
        });
        let told = store.answer("script");
        assert!(
            told.contains(&format!(
                "- shell: finished\n- shell: still running when the session stopped; it may have executed\n{header}\n"
            )),
            "{told}"
        );
        assert!(told.contains("\n- `make test`: exit code 3\n"), "{told}");
        assert!(
            told.contains("\n- `make deploy` was stopped partway: it may have taken effect"),
            "{told}"
        );
        assert_eq!(told.contains("- edited a.txt"), edits, "{told}");

        // The account is what keeps a new call from doing it all again.
        let mut call = script_call("again");
        let interrupted = script_call("script");
        let turn = [
            Message::assistant(None, vec![interrupted.clone()]),
            Message::ToolResult {
                tool_call_id: interrupted.id,
                tool_name: interrupted.name,
                content: told.clone(),
                status: trogonai_harness_types::ToolStatus::Error,
                memory: None,
                created_at: None,
            },
            Message::assistant(None, vec![call.clone()]),
        ];
        assert_eq!(crate::interrupted_repeat::changes_account_of(&turn, &call), Some(told));
        call.arguments_json = r#"{"code":"return 2"}"#.to_owned();
        assert_eq!(crate::interrupted_repeat::changes_account_of(&turn, &call), None);
    }
}

fn script_call(call: &str) -> ToolCall {
    ToolCall::local(
        id(call),
        ToolName::new("run_script").expect("a tool name"),
        r#"{"code":"return 1"}"#.to_owned(),
    )
}

/// A store that reads its checkpoint back and can keep no other.
struct Full(Kept);

#[async_trait(?Send)]
impl RecoveryCheckpointStore for Full {
    async fn set(&self, _checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKeptError> {
        Err(CheckpointNotKeptError::new("the disk is full"))
    }

    async fn current(&self) -> Option<RecoveryCheckpoint> {
        self.0.current().await
    }
}

#[test]
fn a_change_the_checkpoint_cannot_take_is_refused_and_a_store_without_one_is_not_asked() {
    let kept = Kept::default();
    before_calls_run(&kept, &[("script", "run_script")]);
    let full = Full(kept);
    let progress = ScriptProgress::new(&full);
    let refused = block_on(progress.change_starting(change_start(0, "a.txt"))).expect_err("not kept");
    let full = CheckpointNotKeptError::new("the disk is full");
    assert_eq!(refused, ChangeNotRecordedError::new(full.to_string()));
    assert!(
        progress.runs.borrow().values().all(|run| run.calls.is_empty()),
        "a change that is not made is in no later account"
    );

    let empty = Kept::default();
    let progress = ScriptProgress::new(&empty);
    block_on(progress.change_starting(change_start(0, "a.txt"))).expect("there is nothing to resume from");
}
