//! A client holding an ACP session to a task contract through
//! `_meta.trogonai.contract`.

use std::sync::Arc;

use trogonai_harness_host::ContractChecker;
use trogonai_harness_host::contract_checker::ScriptedContractChecker;
use trogonai_harness_types::CheckId;
use trogonai_harness_types::contract::ContractVerdict;

use super::hooks_tests::{new_session, prompt_outcome, scripted_turns, session_request, state, state_on};
use super::*;

fn contract() -> Value {
    json!({
        "id": "fix-parser",
        "goal": "the parser accepts trailing commas",
        "checks": [{"id": "tests", "run": ["cargo", "test"]}],
        "protect": ["tests/**"]
    })
}

fn checked(sink: Collected) -> (ServerState<OfflineTransport>, Arc<ScriptedContractChecker>) {
    let checker = Arc::new(ScriptedContractChecker::new().answering(ContractVerdict::Met {
        passed: vec![CheckId::new("tests").expect("valid check id")],
    }));
    let shared = checker.clone();
    let mut host = fixture::server_host();
    host.contract_checker = Some(Rc::new(move |_root| Some(shared.clone() as Arc<dyn ContractChecker>)));
    (state_on(sink, scripted_turns(2), host), checker)
}

/// Runs a prompt and requires that it was answered rather than refused.
fn answered_prompt(state: &ServerState<OfflineTransport>) {
    let outcome = prompt_outcome(state);
    assert!(
        !matches!(outcome, crate::prompt_seam::TerminalOutcome::RpcError(_)),
        "{outcome:?}"
    );
}

fn held_to(state: &ServerState<OfflineTransport>) -> Option<String> {
    let active = state.active_session.as_ref().expect("an active session");
    active
        .contract
        .current()
        .map(|held| held.contract().id().as_str().to_owned())
}

#[test]
fn a_session_created_with_a_contract_holds_its_prompts_to_it() {
    let sink = Collected::default();
    let (mut state, checker) = checked(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": contract()}}}),
    );
    assert!(response_with_id(&sink, 1)["result"].is_object());

    answered_prompt(&state);

    assert_eq!(held_to(&state).as_deref(), Some("fix-parser"));
    assert_eq!(checker.evaluations(), 1, "the claim to be done was judged");
}

#[test]
fn a_malformed_contract_is_refused_as_invalid_params() {
    let sink = Collected::default();
    let (mut state, _checker) = checked(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": {"goal": "g", "checks": []}}}}),
    );
    assert_eq!(response_with_id(&sink, 1)["error"]["code"], error_code::INVALID_PARAMS);
    assert!(state.active_session.is_none());
}

#[test]
fn a_host_without_a_checker_refuses_a_contract() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": contract()}}}),
    );
    let error = response_with_id(&sink, 1)["error"].clone();
    assert_eq!(error["code"], error_code::INVALID_PARAMS);
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| message.contains("ContractCheckerUnavailable")),
        "{error}"
    );
    assert!(state.active_session.is_none());
}

#[test]
fn a_loaded_session_restores_its_recorded_contract() {
    let sink = Collected::default();
    let (mut state, checker) = checked(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": contract()}}}),
    );
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"].clone();
    answered_prompt(&state);
    session_request(
        &mut state,
        &backend,
        2,
        "session/close",
        json!({"sessionId": session_id}),
    );
    assert!(state.active_session.is_none());

    session_request(
        &mut state,
        &backend,
        3,
        "session/load",
        json!({"sessionId": session_id}),
    );
    assert!(response_with_id(&sink, 3)["result"].is_object());
    assert_eq!(held_to(&state), None, "nothing is held before the first prompt");

    answered_prompt(&state);

    assert_eq!(held_to(&state).as_deref(), Some("fix-parser"));
    let active = state.active_session.as_ref().expect("the loaded session");
    let held = active.contract.current().expect("a held contract");
    assert_eq!(
        held.record().claims_used(),
        2,
        "the claim spent before the load still counts"
    );
    assert_eq!(checker.evaluations(), 2);
}

#[test]
fn reloading_the_active_session_with_a_new_contract_holds_it_from_the_next_prompt() {
    let sink = Collected::default();
    let (mut state, checker) = checked(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": contract()}}}),
    );
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"].clone();
    answered_prompt(&state);

    let mut next = contract();
    next["id"] = json!("next-task");
    session_request(
        &mut state,
        &backend,
        2,
        "session/load",
        json!({"sessionId": session_id, "_meta": {"trogonai": {"contract": next}}}),
    );
    assert!(response_with_id(&sink, 2)["result"].is_object());
    answered_prompt(&state);

    assert_eq!(held_to(&state).as_deref(), Some("next-task"));
    assert_eq!(checker.evaluations(), 2, "both prompts were judged");
    assert!(state.staged_contract.is_none(), "nothing leaks to a later session");
}

#[test]
fn a_contract_that_would_loosen_the_recorded_one_fails_every_prompt_until_the_client_relents() {
    let sink = Collected::default();
    let (mut state, checker) = checked(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(
        &mut state,
        &backend,
        1,
        json!({"_meta": {"trogonai": {"contract": contract()}}}),
    );
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"].clone();
    answered_prompt(&state);
    session_request(
        &mut state,
        &backend,
        2,
        "session/close",
        json!({"sessionId": session_id}),
    );

    let mut looser = contract();
    looser["max_attempts"] = json!(9);
    session_request(
        &mut state,
        &backend,
        3,
        "session/load",
        json!({"sessionId": session_id, "_meta": {"trogonai": {"contract": looser}}}),
    );
    assert!(response_with_id(&sink, 3)["result"].is_object());
    for _ in 0..2 {
        match prompt_outcome(&state) {
            crate::prompt_seam::TerminalOutcome::RpcError(error) => {
                assert!(error.message.starts_with("ContractConflict"), "{error:?}");
            }
            other => panic!("a refused contract let a prompt run: {other:?}"),
        }
        assert_eq!(held_to(&state), None);
    }
    assert_eq!(checker.evaluations(), 1, "no refused prompt was judged");

    session_request(
        &mut state,
        &backend,
        4,
        "session/load",
        json!({"sessionId": session_id}),
    );
    answered_prompt(&state);
    assert_eq!(held_to(&state).as_deref(), Some("fix-parser"));
    assert_eq!(checker.evaluations(), 2);
}
