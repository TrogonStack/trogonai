use trogonai_harness_host::ScriptedContractChecker;
use trogonai_harness_types::CheckId;
use trogonai_harness_types::contract::{
    CheckOutcome, CheckReport, ContractVerdict, PathChange, PathChangeKind, TaskContract,
};

use super::*;
use crate::contract_gate::ActiveContract;

pub(super) fn held_to(attempts: u8, checker: Arc<ScriptedContractChecker>) -> RuntimeConfig {
    let contract = TaskContract::from_json(&format!(
        r#"{{"id": "fix", "goal": "make the tests pass", "max_attempts": {attempts},
                    "checks": [{{"id": "tests", "run": ["cargo", "test"]}}]}}"#
    ))
    .expect("a valid contract");
    let active = futures_executor::block_on(ActiveContract::activate(contract, checker))
        .expect("the scripted checker has a baseline");
    let mut config = a_config();
    config.contract = crate::contract_gate::ContractSlot::holding(Arc::new(active));
    config
}

fn failing() -> ContractVerdict {
    ContractVerdict::Unmet {
        reports: vec![CheckReport::new(
            CheckId::new("tests").unwrap(),
            CheckOutcome::Failed {
                code: Some(101),
                tail: "test parser::nested ... FAILED".into(),
            },
        )],
    }
}

pub(super) fn passing() -> ContractVerdict {
    ContractVerdict::Met {
        passed: vec![CheckId::new("tests").unwrap()],
    }
}

fn final_answer(rig: &Rig) -> String {
    let finished = rig.closing.finished.lock().unwrap();
    match &finished[0].turn {
        HistoryTurn::Assistant(answer) => answer.assistant.clone(),
        other => panic!("the turn ended on an answer, not {other:?}"),
    }
}

#[test]
fn a_claimed_completion_with_failing_checks_continues_with_the_failure() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()).answering(passing()));
    let config = held_to(3, Arc::clone(&checker));
    let provider = Answering::with(vec![
        answering(Some("done"), FinishReason::Stop),
        answering(Some("fixed the nested case"), FinishReason::Stop),
    ]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    assert_eq!(requests.len(), 2, "the failed claim earned another step");
    let second = format!("{:?}", requests[1].messages);
    assert!(second.contains("`tests` failed with exit code 101"), "{second}");
    assert!(second.contains("test parser::nested ... FAILED"), "{second}");
    assert_eq!(checker.evaluations(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn passing_checks_let_the_turn_finish_with_the_models_answer() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(passing()));
    let config = held_to(3, checker);
    let provider = Answering::with(vec![answering(Some("all green"), FinishReason::Stop)]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert_eq!(final_answer(&rig), "all green");
}

#[test]
fn a_contract_ends_unmet_when_its_attempts_run_out() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()));
    let config = held_to(2, Arc::clone(&checker));
    let provider = Answering::with(vec![
        answering(Some("done"), FinishReason::Stop),
        answering(Some("really done"), FinishReason::Stop),
        answering(Some("never asked for"), FinishReason::Stop),
    ]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn ended");

    assert_eq!(provider.requests().len(), 2, "two claims, no third");
    assert_eq!(checker.evaluations(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let answer = final_answer(&rig);
    assert!(answer.starts_with("really done"), "{answer}");
    assert!(answer.contains("attempts are used up"), "{answer}");
}

#[test]
fn a_contract_ends_unmet_when_the_step_limit_leaves_no_room_to_retry() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()));
    let mut config = held_to(5, checker);
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(1);
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn ended");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(final_answer(&rig).contains("no steps left"));
}

#[test]
fn a_tampered_verdict_ends_the_turn_without_a_retry() {
    let tampered = ContractVerdict::Tampered {
        changes: vec![PathChange::new("tests/parser.rs", PathChangeKind::Modified)],
    };
    let checker = Arc::new(ScriptedContractChecker::new().answering(tampered));
    let config = held_to(3, checker);
    let provider = Answering::with(vec![
        answering(Some("done"), FinishReason::Stop),
        answering(Some("never asked for"), FinishReason::Stop),
    ]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn ended");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(final_answer(&rig).contains("- modified `tests/parser.rs`"));
}

#[test]
fn the_stop_hook_continuation_and_the_contract_gate_do_not_share_a_budget() {
    let mut runtime = trogonai_harness_tooling::HookRuntime::new(Arc::new(Tracer::disabled()));
    runtime
        .register_stop(Insists::saying(StopAction::ContinueOnce {
            context: "say what you changed".to_owned(),
        }))
        .expect("a free handler name");
    let rig = Rig::hooked(runtime.freeze());
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()).answering(passing()));
    let config = held_to(2, Arc::clone(&checker));
    let provider = Answering::with(vec![
        answering(Some("first pass"), FinishReason::Stop),
        answering(Some("second pass"), FinishReason::Stop),
        answering(Some("third pass"), FinishReason::Stop),
    ]);

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    // One step for the hook's continuation, one for the contract's retry:
    // the hook's step did not use up a contract attempt, nor the reverse.
    assert_eq!(provider.requests().len(), 3);
    assert_eq!(checker.evaluations(), 2);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn every_request_restates_the_contract() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()).answering(passing()));
    let config = held_to(3, checker);
    let provider = Answering::with(vec![
        answering(Some("done"), FinishReason::Stop),
        answering(Some("done now"), FinishReason::Stop),
    ]);
    let rig = Rig::new();

    rig.run(&config, &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    let requests = provider.requests();
    for (index, request) in requests.iter().enumerate() {
        let shown = format!("{:?}", request.messages);
        assert!(
            shown.contains("held to task contract `fix`") && shown.contains("Goal: make the tests pass"),
            "request {index} did not restate the contract: {shown}"
        );
    }
    assert!(format!("{:?}", requests[1].messages).contains("Completion claims used: 1 of 3"));
}

#[test]
fn claims_persist_across_turns_of_one_session() {
    let checker = Arc::new(ScriptedContractChecker::new().answering(failing()));
    let mut config = held_to(3, Arc::clone(&checker));
    // Two steps a turn: the first turn spends two claims and runs out
    // of steps, leaving one claim of three for the next turn.
    config.steps.limit = trogonai_harness_config::MaxAgentSteps::from_count(2);

    let first = Answering::with(vec![
        answering(Some("done"), FinishReason::Stop),
        answering(Some("done again"), FinishReason::Stop),
    ]);
    Rig::new()
        .run(&config, &a_named_job(), &Serving(first.clone()))
        .expect("the first turn ran");
    let second = Answering::with(vec![
        answering(Some("done for real"), FinishReason::Stop),
        answering(Some("never asked for"), FinishReason::Stop),
    ]);
    let rig = Rig::new();
    rig.run(&config, &a_named_job(), &Serving(second.clone()))
        .expect("the second turn ran");

    assert_eq!(first.requests().len(), 2);
    assert_eq!(
        second.requests().len(),
        1,
        "the second turn had one claim left, not a fresh three"
    );
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(final_answer(&rig).contains("claim 3 of 3"));
    assert!(format!("{:?}", second.requests()[0].messages).contains("Completion claims used: 2 of 3"));
}

#[test]
fn a_run_without_a_contract_finishes_as_it_always_did() {
    let provider = Answering::with(vec![answering(Some("done"), FinishReason::Stop)]);
    let rig = Rig::new();

    rig.run(&a_config(), &a_named_job(), &Serving(provider.clone()))
        .expect("the turn answered");

    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
    assert!(!format!("{:?}", provider.requests()[0].messages).contains("task contract"));
}
