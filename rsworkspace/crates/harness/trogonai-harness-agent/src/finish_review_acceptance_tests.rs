//! A final answer that follows changes goes back for a check against the request.

use super::*;

use crate::builtin_prompt::FINISH_REVIEW;
use crate::constants::{FINISH_REVIEW_LIMIT, FINISH_REVIEW_MIN_STEPS};
use trogonai_harness_types::{ToolActivityKind, ToolCall, ToolCallId};

/// A step calling `tool` with `arguments`.
pub(super) fn tool_step(id: &str, tool: &str, arguments: String) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![ToolCall::local(
            ToolCallId::new(id).expect("a call id"),
            crate::tool_batch::tests::tool(tool),
            arguments,
        )],
        ..answering(Some("working"), FinishReason::ToolCalls)
    }
}

/// A step calling `tool` under an id no other step of the test uses, as a turn's ids must be.
fn stepped(tool: &str) -> ProviderCompletion {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    tool_step(&format!("call-{id}"), tool, "{}".to_owned())
}

/// A tool that changes something and runs as an ordinary call, not through the file mutation path.
const CHANGING_TOOL: &str = "apply_patch_stub";

pub(super) fn changed() -> ProviderCompletion {
    stepped(CHANGING_TOOL)
}

fn checked() -> ProviderCompletion {
    stepped("read_file")
}

pub(super) fn done(text: &str) -> ProviderCompletion {
    answering(Some(text), FinishReason::Stop)
}

/// The read-only steps that, with one changing step after them, bring a turn to the length a
/// review needs.
const WARM_UP: usize = FINISH_REVIEW_MIN_STEPS - 1;

/// A read-only step that reads something no earlier step read, so the turn does not stop it as
/// a repeat.
fn looked(step: usize) -> ProviderCompletion {
    tool_step(&format!("look-{step}"), "read_file", format!(r#"{{"step":{step}}}"#))
}

/// `answers` after a turn has already run [`WARM_UP`] read-only steps.
fn after_warm_up(answers: impl IntoIterator<Item = ProviderCompletion>) -> Vec<ProviderCompletion> {
    (0..WARM_UP).map(looked).chain(answers).collect()
}

fn reviewing() -> RuntimeConfig {
    let mut config = a_config();
    config.finish_review = Some(FINISH_REVIEW.to_owned());
    config
}

/// The review notes a request carries.
fn reviews(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .filter(|message| {
            matches!(message, Message::User { .. })
                && message.content().is_some_and(|content| content.contains(FINISH_REVIEW))
        })
        .count()
}

pub(super) fn run(config: &RuntimeConfig, answers: Vec<ProviderCompletion>) -> (Rig, Vec<ProviderRequest>) {
    let mut rig = Rig::new();
    rig.registry = Registry::new();
    for tool in [
        crate::tool_batch::tests::Described::registered(CHANGING_TOOL, ToolActivityKind::Edit),
        crate::tool_batch::tests::Described::registered("read_file", ToolActivityKind::Read),
    ] {
        rig.registry.register(tool).expect("distinct names");
    }
    let provider = Answering::with(answers);
    rig.run(config, &yolo_job(), &Serving(provider.clone()))
        .expect("the turn runs");
    let requests = provider.requests();
    (rig, requests)
}

#[test]
fn an_answer_after_changes_is_sent_back_once_for_a_review() {
    let (rig, requests) = run(
        &reviewing(),
        after_warm_up([changed(), done("all done"), done("checked, all done")]),
    );

    assert_eq!(requests.len(), WARM_UP + 3);
    assert_eq!(requests[WARM_UP..].iter().map(reviews).collect::<Vec<_>>(), [0, 0, 1]);
    let last = requests.last().unwrap();
    let answered = last
        .messages
        .iter()
        .rev()
        .find(|message| matches!(message, Message::Assistant { .. }))
        .and_then(Message::content);
    assert_eq!(answered, Some("all done"), "the review follows the answer it questions");
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains("checked, all done"));
    assert!(rig.traced().contains("finish_review_requested"));
}

#[test]
fn a_review_says_what_the_run_was_given_to_say() {
    let mut config = a_config();
    config.finish_review = Some("Run the whole suite once more.".to_owned());

    let (_, requests) = run(
        &config,
        after_warm_up([changed(), done("all done"), done("suite green")]),
    );

    let last = requests.last().unwrap();
    assert!(
        last.messages
            .iter()
            .filter_map(Message::content)
            .any(|content| content.contains("Run the whole suite once more."))
    );
    assert!(requests.iter().all(|request| reviews(request) == 0));
}

#[test]
fn changes_after_a_review_earn_another_until_the_limit() {
    let mut answers = Vec::new();
    for round in 0..=FINISH_REVIEW_LIMIT {
        answers.push(changed());
        answers.push(done(&format!("done {round}")));
    }
    let (rig, requests) = run(&reviewing(), after_warm_up(answers));

    assert_eq!(requests.len(), WARM_UP + 2 * (FINISH_REVIEW_LIMIT + 1));
    assert_eq!(reviews(requests.last().unwrap()), FINISH_REVIEW_LIMIT);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains(&format!("done {FINISH_REVIEW_LIMIT}")));
}

#[test]
fn a_review_answered_with_checks_alone_ends_the_turn() {
    let (rig, requests) = run(
        &reviewing(),
        after_warm_up([changed(), done("all done"), checked(), done("checked, all done")]),
    );

    assert_eq!(requests.len(), WARM_UP + 4);
    assert_eq!(reviews(requests.last().unwrap()), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_turn_that_changed_nothing_is_not_reviewed() {
    for answers in [
        vec![done("hello")],
        vec![checked(), done("it says hello")],
        after_warm_up([checked(), done("it says hello")]),
    ] {
        let expected = answers.len();
        let (rig, requests) = run(&reviewing(), answers);

        assert_eq!(requests.len(), expected);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    }
}

#[test]
fn a_short_turn_that_changed_something_is_not_reviewed() {
    let (rig, requests) = run(&reviewing(), vec![changed(), done("all done")]);

    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_run_without_finish_review_ends_on_its_first_answer() {
    let (rig, requests) = run(&a_config(), vec![changed(), done("all done")]);

    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_run_held_to_a_contract_leaves_the_answer_to_the_contract() {
    let checker =
        Arc::new(trogonai_harness_host::ScriptedContractChecker::new().answering(super::contract_tests::passing()));
    let mut config = super::contract_tests::held_to(3, Arc::clone(&checker));
    config.finish_review = Some(FINISH_REVIEW.to_owned());
    let (rig, requests) = run(&config, after_warm_up([changed(), done("all green")]));

    assert_eq!(
        requests.len(),
        WARM_UP + 2,
        "the met contract ends the turn without a review"
    );
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(checker.evaluations(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_run_told_to_wind_down_ends_on_its_answer_without_a_review() {
    let mut config = reviewing();
    // A run with no time left is winding down from its first step.
    config.run_clock = Some(crate::run_clock::RunClock::new(
        std::time::Duration::ZERO,
        std::time::Duration::ZERO,
    ));
    let (rig, requests) = run(&config, after_warm_up([changed(), done("all green")]));

    assert_eq!(
        requests.len(),
        WARM_UP + 2,
        "the wound-down answer ends the turn without a review"
    );
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_turn_whose_steps_wind_down_ends_on_its_answer_without_a_review() {
    let mut config = reviewing();
    // The answer falls in the last quarter of the limit, with steps still left for a review.
    config.steps =
        crate::runtime_config::StepBudget::of(trogonai_harness_config::MaxAgentSteps::from_count(WARM_UP + 7));
    let (rig, requests) = run(&config, after_warm_up([changed(), done("all green")]));

    assert_eq!(
        requests.len(),
        WARM_UP + 2,
        "the wound-down answer ends the turn without a review"
    );
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}
