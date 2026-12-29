use futures_util::FutureExt;
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::question::QuestionOption;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn interaction() -> Interaction {
    Interaction::new(Arc::new(Tracer::new(Arc::new(FixedClock::new()))))
}

fn call(arguments: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("call-1").expect("call"),
        ToolName::new("read_file").expect("tool"),
        arguments.to_owned(),
    )
}

#[test]
fn a_dropped_approval_takes_its_prompt_down() {
    let interaction = interaction();
    let cancel = CancelToken::new();
    let call = call("{}");
    let mut asking = Box::pin(interaction.approve(&call, None, &cancel));
    assert!(asking.as_mut().now_or_never().is_none());
    assert!(interaction.waiting());

    drop(asking);

    assert!(!interaction.waiting());
    assert!(!interaction.state().approval.is_active());
}

#[test]
fn a_dropped_question_takes_its_prompt_down() {
    let interaction = interaction();
    let entries = [QuestionBatchEntry::new("Which?", vec![QuestionOption::new("One")])];
    let mut asking = Box::pin(interaction.ask(&entries));
    assert!(asking.as_mut().now_or_never().is_none());
    assert!(interaction.state().question.is_active());

    drop(asking);

    assert!(!interaction.waiting());
    assert!(!interaction.state().question.is_active());
}

#[test]
fn an_abandoned_prompt_leaves_a_later_one_open() {
    let interaction = interaction();
    let cancel = CancelToken::new();
    let call = call("{}");
    let mut first = Box::pin(interaction.approve(&call, None, &cancel));
    assert!(first.as_mut().now_or_never().is_none());
    interaction.clear();
    let mut second = Box::pin(interaction.approve(&call, None, &cancel));
    assert!(second.as_mut().now_or_never().is_none());

    drop(first);

    assert!(interaction.waiting());
    assert!(interaction.approval_byte(b'1'));
    assert_eq!(second.now_or_never(), Some(Some(PromptAnswer::Once)));
}

#[test]
fn a_cancelled_turn_neither_asks_nor_accepts_an_answer() {
    let interaction = interaction();
    let cancel = CancelToken::new();
    let call = call("{}");
    let mut asking = Box::pin(interaction.approve(&call, None, &cancel));
    assert!(asking.as_mut().now_or_never().is_none());
    assert!(interaction.approval_byte(b'1'));
    cancel.cancel();

    assert_eq!(asking.now_or_never(), Some(None));
    assert_eq!(interaction.approve(&call, None, &cancel).now_or_never(), Some(None));
    assert!(!interaction.waiting());
}

#[test]
fn approval_arguments_hide_secrets_split_by_terminal_controls() {
    let request = described(&call("API_KEY=abcdefghijklmnop\u{1b}[2J")).expect("request");
    let preview = request.tool_arguments_preview().expect("preview");
    assert!(!preview.contains("abcdefghijklmnop"), "{preview}");
    assert!(!preview.contains('\u{1b}'), "{preview}");
}
