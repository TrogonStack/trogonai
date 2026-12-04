//! Unit tests for the `ask::run::notification` module.

use futures_executor::block_on;
use trogonai_harness_contracts::hook::{Invocation, Scope};
use trogonai_harness_types::TurnId;

use super::*;

fn ask_invocation() -> Invocation {
    Invocation::new(Scope::ask("/tmp/workspace")).in_turn(TurnId::new(1))
}

#[test]
fn a_completed_turn_queues_success_and_a_failed_turn_queues_error() {
    assert_eq!(Some(Cue::Success), cue_for_turn_end(TurnPresentationOutcome::Completed));
    assert_eq!(Some(Cue::Error), cue_for_turn_end(TurnPresentationOutcome::Failed));
    assert_eq!(None, cue_for_turn_end(TurnPresentationOutcome::Interrupted));
    assert_eq!(None, cue_for_turn_end(TurnPresentationOutcome::Paused));
}

#[test]
fn a_completed_ask_turn_sends_its_cue() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(16);
    let notifier = TurnEndNotifier::new(sender);

    block_on(notifier.run(PostTurnEndInput {
        invocation: ask_invocation(),
        outcome: TurnPresentationOutcome::Completed,
        provider_disposition: None,
    }))
    .expect("the handler never fails");

    assert_eq!(Ok(Cue::Success), receiver.try_recv());
}

#[test]
fn an_interrupted_ask_turn_sends_nothing() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(16);
    let notifier = TurnEndNotifier::new(sender);

    block_on(notifier.run(PostTurnEndInput {
        invocation: ask_invocation(),
        outcome: TurnPresentationOutcome::Interrupted,
        provider_disposition: None,
    }))
    .expect("the handler never fails");

    assert!(receiver.try_recv().is_err());
}

#[test]
fn a_live_interactive_turn_rings_and_a_subagent_or_editor_turn_does_not() {
    let scopes = [
        (Scope::interactive("/tmp/workspace"), true),
        (Scope::ask("/tmp/workspace"), true),
        (Scope::subagent("/tmp/workspace").numbered(1), false),
        (Scope::acp("/tmp/workspace"), false),
    ];
    for (scope, rings) in scopes {
        let kind = scope.kind();
        let (sender, receiver) = std::sync::mpsc::sync_channel(16);
        block_on(TurnEndNotifier::new(sender.clone()).run(PostTurnEndInput {
            invocation: Invocation::new(scope.clone()).in_turn(TurnId::new(1)),
            outcome: TurnPresentationOutcome::Completed,
            provider_disposition: None,
        }))
        .expect("the handler never fails");
        block_on(AttentionRequiredNotifier::new(sender).run(AttentionRequiredInput {
            invocation: Invocation::new(scope).in_turn(TurnId::new(1)),
            kind: trogonai_harness_contracts::AttentionKind::Question,
        }))
        .expect("the handler never fails");
        let cues: Vec<Cue> = receiver.try_iter().collect();
        assert_eq!(cues.len(), if rings { 2 } else { 0 }, "{kind:?}");
    }
}

#[test]
fn attention_required_sends_the_success_cue() {
    let (sender, receiver) = std::sync::mpsc::sync_channel(16);
    let notifier = AttentionRequiredNotifier::new(sender);

    block_on(notifier.run(AttentionRequiredInput {
        invocation: ask_invocation(),
        kind: trogonai_harness_contracts::AttentionKind::Permission,
    }))
    .expect("the handler never fails");

    assert_eq!(Ok(Cue::Success), receiver.try_recv());
}
