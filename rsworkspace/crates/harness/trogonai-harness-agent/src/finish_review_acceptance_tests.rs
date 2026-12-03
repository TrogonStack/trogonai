//! A final answer that follows changes goes back for a check against the request.

use super::*;

use crate::constants::FINISH_REVIEW_LIMIT;
use trogonai_harness_types::ToolActivityKind;

fn stepped(tool: &str) -> ProviderCompletion {
    ProviderCompletion {
        tool_calls: vec![crate::tool_batch::tests::call("a-call", tool)],
        ..answering(Some("working"), FinishReason::ToolCalls)
    }
}

/// A tool that changes something and runs as an ordinary call, not through the file mutation path.
const CHANGING_TOOL: &str = "apply_patch_stub";

fn changed() -> ProviderCompletion {
    stepped(CHANGING_TOOL)
}

fn checked() -> ProviderCompletion {
    stepped("read_file")
}

fn done(text: &str) -> ProviderCompletion {
    answering(Some(text), FinishReason::Stop)
}

fn reviewing() -> RuntimeConfig {
    let mut config = a_config();
    config.finish_review = true;
    config
}

/// The review notes a request carries.
fn reviews(request: &ProviderRequest) -> usize {
    request
        .messages
        .iter()
        .filter(|message| {
            matches!(message, Message::User { .. })
                && message
                    .content()
                    .is_some_and(|content| content.contains(FINISH_REVIEW_GUIDANCE))
        })
        .count()
}

fn run(config: &RuntimeConfig, answers: Vec<ProviderCompletion>) -> (Rig, Vec<ProviderRequest>) {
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
        vec![changed(), done("all done"), done("checked, all done")],
    );

    assert_eq!(requests.len(), 3);
    assert_eq!(requests.iter().map(reviews).collect::<Vec<_>>(), [0, 0, 1]);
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
fn changes_after_a_review_earn_another_until_the_limit() {
    let mut answers = Vec::new();
    for round in 0..=FINISH_REVIEW_LIMIT {
        answers.push(changed());
        answers.push(done(&format!("done {round}")));
    }
    let (rig, requests) = run(&reviewing(), answers);

    assert_eq!(requests.len(), 2 * (FINISH_REVIEW_LIMIT + 1));
    assert_eq!(reviews(requests.last().unwrap()), FINISH_REVIEW_LIMIT);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(rig.said.text().contains(&format!("done {FINISH_REVIEW_LIMIT}")));
}

#[test]
fn a_review_answered_with_checks_alone_ends_the_turn() {
    let (rig, requests) = run(
        &reviewing(),
        vec![changed(), done("all done"), checked(), done("checked, all done")],
    );

    assert_eq!(requests.len(), 4);
    assert_eq!(reviews(requests.last().unwrap()), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn a_turn_that_changed_nothing_is_not_reviewed() {
    for answers in [vec![done("hello")], vec![checked(), done("it says hello")]] {
        let expected = answers.len();
        let (rig, requests) = run(&reviewing(), answers);

        assert_eq!(requests.len(), expected);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    }
}

#[test]
fn a_run_without_finish_review_ends_on_its_first_answer() {
    let (rig, requests) = run(&a_config(), vec![changed(), done("all done")]);

    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| reviews(request) == 0));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}
