use std::cell::RefCell;

use super::*;
use crate::elicitation::{Binding, Operation, Scope, Wire};
use crate::legacy_url_completion::Waiter as UrlWaiter;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};

struct Sink {
    answer: LegacyUrlConsumeTransition,
    opening: LegacyUrlAcceptTransition,
    consumed: RefCell<Vec<String>>,
    accepted: RefCell<Vec<String>>,
    published: RefCell<Vec<String>>,
}

impl Sink {
    fn answering(answer: LegacyUrlConsumeTransition) -> Self {
        Self {
            answer,
            opening: LegacyUrlAcceptTransition::Missing,
            consumed: RefCell::new(Vec::new()),
            accepted: RefCell::new(Vec::new()),
            published: RefCell::new(Vec::new()),
        }
    }

    fn opening(opening: LegacyUrlAcceptTransition) -> Self {
        Self {
            opening,
            ..Self::answering(LegacyUrlConsumeTransition::Missing)
        }
    }
}

impl LegacyUrlCompletionSink for Sink {
    fn accept(&self, _origin: &InputOrigin<'_>, elicitation_id: &str) -> LegacyUrlAcceptTransition {
        self.accepted.borrow_mut().push(elicitation_id.to_owned());
        self.opening.clone()
    }

    fn consume(&self, completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition {
        self.consumed.borrow_mut().push(completion.elicitation_id.to_owned());
        self.answer.clone()
    }

    fn publish(&self, payload: String) {
        self.published.borrow_mut().push(payload);
    }
}

fn ready_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection_generation = 7;
    server.catalog_generation = 1;
    server.auth_generation = 3;
    server
}

#[test]
fn witnessed_completion_cannot_accept_a_changed_origin_or_catalog() {
    let server = ready_server();
    let witness = crate::server_runtime::legacy_url_registry::SourceWitness::of(&server);
    let original = origin();
    let check = WitnessCheck {
        status: status(),
        witness: Some(&witness),
        identity: place(&server).check().identity,
    };
    let sink = Sink::opening(LegacyUrlAcceptTransition::AwaitingCompletion);
    assert_eq!(
        accept_completion_from_witness(&check, &original, "acp-url", &sink),
        Some(LegacyUrlAcceptTransition::AwaitingCompletion)
    );
    for field in 0..7 {
        let mut changed = original;
        match field {
            0 => changed.server_name = "another",
            1 => changed.runtime_generation += 1,
            2 => changed.connection_generation += 1,
            3 => changed.client_generation += 1,
            4 => changed.catalog_generation += 1,
            5 => changed.auth_generation += 1,
            _ => {}
        }
        let mut current = check;
        if field == 6 {
            current.status.retiring = true;
        }
        assert_eq!(
            accept_completion_from_witness(&current, &changed, "acp-url", &sink),
            None
        );
    }
    assert_eq!(sink.accepted.borrow().len(), 1);
}

fn status() -> RuntimeStatus {
    RuntimeStatus {
        discovering: false,
        retiring: false,
        legacy_url_generation: 5,
    }
}

fn origin() -> InputOrigin<'static> {
    InputOrigin {
        wire: Wire::LegacyMcp202511,
        server_name: "docs",
        operation: Operation::ToolsCall("fixture"),
        runtime_generation: 5,
        connection_generation: 7,
        client_generation: 7,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 3,
        deadline_ms: i64::MAX,
        lifecycle_cancel_flag: None,
    }
}

fn place(server: &McpServer) -> CompletionPlace<'_> {
    CompletionPlace {
        status: status(),
        server: Some(server),
        origin: origin(),
    }
}

fn wire(elicitation_id: &str) -> WireCompletionIdentity<'_> {
    WireCompletionIdentity {
        server_name: "docs",
        elicitation_id,
        runtime_generation: 5,
        connection_generation: 7,
        client_generation: 7,
        auth_generation: 3,
    }
}

fn fenced(server: &McpServer, elicitation_id: &str) -> LegacyUrlRegistry {
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(server), None, &[elicitation_id], 100, &Tracer::disabled())
        .expect("a candidate is written down on a current connection");
    registry.journal_early(&wire(elicitation_id), true, 100, &Tracer::disabled());
    registry
}

fn check(server: &McpServer) -> SourceCheck<'_> {
    SourceCheck {
        status: status(),
        server: Some(server),
        identity: SourceIdentity {
            source: completion_source(server, 7),
            runtime_generation: 5,
        },
    }
}

fn binding() -> Binding<'static> {
    Binding {
        server_name: "docs",
        scope: Scope::Operation(Operation::ToolsCall("fixture")),
        runtime_generation: 5,
        connection_generation: 7,
        client_generation: 7,
        catalog_generation: 1,
        request_generation: 1,
        auth_generation: 3,
        user_identity: None,
        deadline_ms: i64::MAX,
    }
}

fn notification(elicitation_id: &str) -> Value {
    serde_json::json!({
        "jsonrpc": "2.0",
        "method": "notifications/elicitation/complete",
        "params": { "elicitationId": elicitation_id },
    })
}

fn route(
    registry: &mut LegacyUrlRegistry,
    waiters: &mut Waiters<'_>,
    sink: Option<&dyn LegacyUrlCompletionSink>,
    server: &McpServer,
    value: &Value,
) {
    let mut tracking = LegacyUrlTracking {
        registry,
        waiters,
        sink,
    };
    route_completion(&mut tracking, &check(server), value, 100, &Tracer::disabled());
}

#[test]
fn a_source_names_the_connection_the_server_is_on() {
    let server = ready_server();
    let source = completion_source(&server, 11);
    assert_eq!(source.server_name, "docs");
    assert_eq!(source.connection_generation, 7);
    assert_eq!(source.client_generation, 11);
    assert_eq!(source.auth_generation, 3);
}

#[test]
fn an_answer_reaches_the_call_that_was_waiting_for_it() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    let token = waiters
        .register(UrlWaiter::new(binding(), vec!["r-url"]))
        .expect("a first waiter fits");
    route(&mut registry, &mut waiters, None, &server, &notification("r-url"));
    let waiter = waiters.get(token).expect("the waiter is still registered");
    assert_eq!(waiter.completed(), [true]);
}

#[test]
fn an_answer_nobody_is_waiting_for_yet_is_written_down() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .begin_window(&check(&server))
        .expect("a window opens on a current connection");
    let mut waiters = Waiters::new();
    route(&mut registry, &mut waiters, None, &server, &notification("r-url"));
    assert_eq!(registry.early_completions().len(), 1);
}

#[test]
fn a_notification_trogonai_cannot_make_sense_of_is_not_an_answer_to_anything() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    route(
        &mut registry,
        &mut waiters,
        None,
        &server,
        &serde_json::json!({"jsonrpc": "2.0", "method": "notifications/other"}),
    );
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_about_a_connection_the_server_no_longer_has_is_dropped() {
    let mut server = ready_server();
    server.connection_generation = 9;
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: None,
    };
    let mut stale = check(&server);
    stale.identity.source.connection_generation = 7;
    route_completion(&mut tracking, &stale, &notification("r-url"), 100, &Tracer::disabled());
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_arriving_while_credentials_are_being_given_up_is_fenced() {
    let mut server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .begin_window(&check(&server))
        .expect("a window opens on a current connection");
    server.auth_logout_in_progress = true;
    let mut waiters = Waiters::new();
    route(&mut registry, &mut waiters, None, &server, &notification("r-url"));
    let fenced = registry.early_completions();
    assert_eq!(fenced.len(), 1);
    assert!(fenced[0].logout_fenced);
}

#[test]
fn an_answer_the_sink_owned_is_handed_on() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(Some("payload".to_owned())));
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    route(
        &mut registry,
        &mut waiters,
        Some(&sink),
        &server,
        &notification("r-url"),
    );
    assert_eq!(sink.consumed.borrow().as_slice(), ["r-url"]);
    assert_eq!(sink.published.borrow().as_slice(), ["payload"]);
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_the_sink_owned_with_nothing_left_to_say_publishes_nothing() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(None));
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    route(
        &mut registry,
        &mut waiters,
        Some(&sink),
        &server,
        &notification("r-url"),
    );
    assert!(sink.published.borrow().is_empty());
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_the_sink_knows_nothing_about_is_written_down_instead() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Missing);
    let mut registry = LegacyUrlRegistry::new();
    registry
        .begin_window(&check(&server))
        .expect("a window opens on a current connection");
    let mut waiters = Waiters::new();
    route(
        &mut registry,
        &mut waiters,
        Some(&sink),
        &server,
        &notification("r-url"),
    );
    assert!(sink.published.borrow().is_empty());
    assert_eq!(registry.early_completions().len(), 1);
}

#[test]
fn an_answer_a_waiter_already_took_is_not_written_down_again() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Missing);
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    waiters
        .register(UrlWaiter::new(binding(), vec!["r-url"]))
        .expect("a first waiter fits");
    route(
        &mut registry,
        &mut waiters,
        Some(&sink),
        &server,
        &notification("r-url"),
    );
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_a_logout_held_back_reaches_its_waiter_once_it_is_over() {
    let server = ready_server();
    let mut registry = fenced(&server, "r-url");
    let mut waiters = Waiters::new();
    let token = waiters
        .register(UrlWaiter::new(binding(), vec!["r-url"]))
        .expect("a first waiter fits");
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: None,
    };
    replay_logout_fenced(&mut tracking, &server, status(), 200);
    let waiter = waiters.get(token).expect("the waiter is still registered");
    assert_eq!(waiter.completed(), [true]);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
}

#[test]
fn an_answer_a_logout_held_back_is_handed_to_the_sink() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(Some("payload".to_owned())));
    let mut registry = fenced(&server, "r-url");
    let mut waiters = Waiters::new();
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: Some(&sink),
    };
    replay_logout_fenced(&mut tracking, &server, status(), 200);
    assert_eq!(sink.consumed.borrow().as_slice(), ["r-url"]);
    assert_eq!(sink.published.borrow().as_slice(), ["payload"]);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
}

#[test]
fn nothing_is_replayed_for_a_connection_the_server_no_longer_has() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(Some("payload".to_owned())));
    let mut registry = fenced(&server, "r-url");
    let mut reconnected = ready_server();
    reconnected.connection_generation = 9;
    let mut waiters = Waiters::new();
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: Some(&sink),
    };
    replay_logout_fenced(&mut tracking, &reconnected, status(), 200);
    assert!(sink.consumed.borrow().is_empty());
    assert_eq!(registry.candidates()[0].status, CandidateStatus::LogoutFenced);
}

#[test]
fn an_answer_a_waiter_wrote_down_is_settled_when_the_caller_comes_back() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(Some("payload".to_owned())));
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(&server), None, &["r-url"], 100, &Tracer::disabled())
        .expect("a candidate is written down on a current connection");
    let mut waiters = Waiters::new();
    waiters
        .register(UrlWaiter::new(binding(), vec!["r-url"]))
        .expect("a first waiter fits");
    waiters.record_from_wire(&wire("r-url"), 100);
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: Some(&sink),
    };
    reconcile_completion(&mut tracking, &place(&server), "r-url", &sink);
    assert_eq!(sink.published.borrow().as_slice(), ["payload"]);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
}

#[test]
fn an_answer_nobody_wrote_down_is_not_the_callers_to_settle() {
    let server = ready_server();
    let sink = Sink::answering(LegacyUrlConsumeTransition::Consumed(Some("payload".to_owned())));
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    let mut tracking = LegacyUrlTracking {
        registry: &mut registry,
        waiters: &mut waiters,
        sink: Some(&sink),
    };
    reconcile_completion(&mut tracking, &place(&server), "r-url", &sink);
    assert!(sink.consumed.borrow().is_empty());
    assert!(sink.published.borrow().is_empty());
}

#[test]
fn an_interaction_that_had_already_finished_is_handed_on_as_it_is_taken_on() {
    let server = ready_server();
    let sink = Sink::opening(LegacyUrlAcceptTransition::Completed("payload".to_owned()));
    assert_eq!(
        accept_completion(&place(&server), "acp-1", &sink),
        Some(LegacyUrlAcceptStatus::Completed)
    );
    assert_eq!(sink.accepted.borrow().as_slice(), ["acp-1"]);
    assert_eq!(sink.published.borrow().as_slice(), ["payload"]);
}

#[test]
fn an_interaction_the_server_has_not_answered_is_left_waiting() {
    let server = ready_server();
    let sink = Sink::opening(LegacyUrlAcceptTransition::AwaitingCompletion);
    assert_eq!(
        accept_completion(&place(&server), "acp-1", &sink),
        Some(LegacyUrlAcceptStatus::AwaitingCompletion)
    );
    assert!(sink.published.borrow().is_empty());
}

#[test]
fn an_interaction_planned_against_a_catalog_that_moved_on_is_not_taken_on() {
    let mut server = ready_server();
    server.catalog_generation = 4;
    let sink = Sink::opening(LegacyUrlAcceptTransition::AwaitingCompletion);
    assert_eq!(accept_completion(&place(&server), "acp-1", &sink), None);
    assert!(sink.accepted.borrow().is_empty());
}
