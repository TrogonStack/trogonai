use std::sync::Arc;

use super::*;
use crate::elicitation::{Binding, Operation, Scope, Wire};
use crate::legacy_url_completion::Waiter as UrlWaiter;
use crate::server_runtime::catalog::McpServerConfig;

fn ready_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection_generation = 7;
    server.auth_generation = 3;
    server
}

#[test]
fn owned_source_witness_preserves_runtime_and_connection_fences() {
    let server = ready_server();
    let witness = SourceWitness::of(&server);
    let current = WitnessCheck {
        status: status(),
        witness: Some(&witness),
        identity: identity(),
    };
    assert_eq!(current.state(), source_state(&check(&server)));
    assert_eq!(current.state(), SourceState::Current);
    for field in 0..8 {
        let mut claim = current;
        match field {
            0 => claim.status.discovering = true,
            1 => claim.status.retiring = true,
            2 => claim.status.legacy_url_generation += 1,
            3 => claim.identity.runtime_generation += 1,
            4 => claim.identity.source.connection_generation += 1,
            5 => claim.identity.source.client_generation += 1,
            6 => claim.identity.source.auth_generation += 1,
            _ => claim.identity.source.server_name = "another",
        }
        assert_eq!(claim.state(), SourceState::Stale);
        assert_eq!(
            LegacyUrlRegistry::new().begin_window(&claim),
            Err(RegisterError::Cancelled)
        );
        assert_eq!(
            LegacyUrlRegistry::new().register_candidates(&claim, None, &["url"], 0, &Tracer::disabled()),
            Err(RegisterError::Cancelled)
        );
    }
    let mut moved = ready_server();
    moved.connection_generation += 1;
    let replaced = SourceWitness::of(&moved);
    assert_eq!(
        WitnessCheck {
            witness: Some(&replaced),
            ..current
        }
        .state(),
        SourceState::Stale
    );
    moved = ready_server();
    moved.auth_logout_in_progress = true;
    let fenced = SourceWitness::of(&moved);
    let fence = WitnessCheck {
        witness: Some(&fenced),
        ..current
    };
    assert_eq!(fence.state(), SourceState::LogoutFenced);
    assert_eq!(
        LegacyUrlRegistry::new().register_candidates(&fence, None, &["url"], 0, &Tracer::disabled()),
        Err(RegisterError::Cancelled)
    );
    moved.state = ServerState::Failed;
    let failed = SourceWitness::of(&moved);
    assert_eq!(
        WitnessCheck {
            witness: Some(&failed),
            ..current
        }
        .state(),
        SourceState::Stale
    );
}

fn identity() -> SourceIdentity<'static> {
    SourceIdentity {
        source: NotificationSource {
            server_name: "docs",
            connection_generation: 7,
            client_generation: 7,
            auth_generation: 3,
        },
        runtime_generation: 5,
    }
}

fn status() -> RuntimeStatus {
    RuntimeStatus {
        discovering: false,
        retiring: false,
        legacy_url_generation: 5,
    }
}

fn check<'call>(server: &'call McpServer) -> SourceCheck<'call> {
    SourceCheck {
        status: status(),
        server: Some(server),
        identity: identity(),
    }
}

fn wire(elicitation_id: &'static str) -> WireCompletionIdentity<'static> {
    WireCompletionIdentity {
        server_name: "docs",
        elicitation_id,
        runtime_generation: 5,
        connection_generation: 7,
        client_generation: 7,
        auth_generation: 3,
    }
}

fn origin(elicitation_id: &'static str) -> (InputOrigin<'static>, &'static str) {
    (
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
        },
        elicitation_id,
    )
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

fn waiter(ids: Vec<&'static str>) -> UrlWaiter<'static> {
    UrlWaiter::new(binding(), ids)
}

#[test]
fn a_connection_that_has_gone_takes_what_was_held_for_it_with_it() {
    let server = ready_server();
    let tracer = Tracer::disabled();
    let mut registry = LegacyUrlRegistry::new();
    registry.begin_window(&check(&server)).expect("the source is current");
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("the source is current");
    registry.journal_early(&wire("elicitation-2"), false, 0, &tracer);

    registry.drop_for_source("docs", 7, &tracer);

    assert!(registry.candidates().is_empty());
    assert!(registry.early_completions().is_empty());
}

#[test]
fn another_connection_keeps_what_was_held_for_it() {
    let server = ready_server();
    let tracer = Tracer::disabled();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("the source is current");

    registry.drop_for_source("docs", 9, &tracer);
    registry.drop_for_source("notes", 7, &tracer);

    assert_eq!(registry.candidates().len(), 1);
}

#[test]
fn a_retiring_runtime_holds_on_to_nothing() {
    let server = ready_server();
    let tracer = Tracer::disabled();
    let mut registry = LegacyUrlRegistry::new();
    registry.begin_window(&check(&server)).expect("the source is current");
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("the source is current");
    registry.journal_early(&wire("elicitation-2"), false, 0, &tracer);

    registry.drop_everything(&tracer);

    assert!(registry.candidates().is_empty());
    assert!(registry.early_completions().is_empty());
    assert_eq!(registry.windows().count(), 1);
}

#[test]
fn cancelling_one_connection_wakes_only_the_waiters_on_it() {
    let mut waiters = Waiters::new();
    let here = waiter(vec!["r-elicitation"]);
    let elsewhere = UrlWaiter::new(
        Binding {
            connection_generation: 9,
            ..binding()
        },
        vec!["elicitation-2"],
    );
    let here_signal = Arc::clone(here.signal());
    let elsewhere_signal = Arc::clone(elsewhere.signal());
    waiters.register(here).expect("nothing clashes");
    waiters.register(elsewhere).expect("nothing clashes");

    waiters.cancel_for_server("docs", 7);

    assert_eq!(here_signal.status(), LegacyUrlCompletionStatus::Cancelled);
    assert!(here_signal.is_awake());
    assert_eq!(elsewhere_signal.status(), LegacyUrlCompletionStatus::Pending);
    assert!(!elsewhere_signal.is_awake());
}

#[test]
fn a_runtime_on_its_way_out_wakes_everybody() {
    let mut waiters = Waiters::new();
    let waiting = waiter(vec!["r-elicitation"]);
    let signal = Arc::clone(waiting.signal());
    waiters.register(waiting).expect("nothing clashes");

    waiters.cancel_everybody();

    assert_eq!(signal.status(), LegacyUrlCompletionStatus::Cancelled);
    assert!(signal.is_awake());
}

#[test]
fn a_source_that_agrees_with_a_ready_server_is_current() {
    let server = ready_server();
    assert_eq!(source_state(&check(&server)), SourceState::Current);
}

#[test]
fn a_source_is_stale_while_the_runtime_is_moving_underneath_it() {
    let server = ready_server();
    for status in [
        RuntimeStatus {
            discovering: true,
            ..status()
        },
        RuntimeStatus {
            retiring: true,
            ..status()
        },
        RuntimeStatus {
            legacy_url_generation: 6,
            ..status()
        },
    ] {
        let check = SourceCheck {
            status,
            ..check(&server)
        };
        assert_eq!(source_state(&check), SourceState::Stale);
    }
}

#[test]
fn a_source_naming_a_server_the_runtime_no_longer_has_is_stale() {
    let server = ready_server();
    let check = SourceCheck {
        server: None,
        ..check(&server)
    };
    assert_eq!(source_state(&check), SourceState::Stale);
}

#[test]
fn every_generation_has_to_agree_for_a_source_to_be_current() {
    let mut server = ready_server();
    server.state = ServerState::Failed;
    assert_eq!(source_state(&check(&server)), SourceState::Stale);

    let mut server = ready_server();
    server.connection_generation = 8;
    assert_eq!(source_state(&check(&server)), SourceState::Stale);

    let mut server = ready_server();
    server.auth_generation = 4;
    assert_eq!(source_state(&check(&server)), SourceState::Stale);
}

#[test]
fn a_server_giving_up_its_credentials_fences_its_sources() {
    let mut server = ready_server();
    server.auth_logout_in_progress = true;
    assert_eq!(source_state(&check(&server)), SourceState::LogoutFenced);
    assert!(!SourceState::LogoutFenced.current());
}

#[test]
fn windows_are_handed_out_in_order_and_only_against_a_current_source() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    assert_eq!(registry.begin_window(&check(&server)), Ok(1));
    assert_eq!(registry.begin_window(&check(&server)), Ok(2));
    assert_eq!(registry.windows().count(), 2);

    let stale = SourceCheck {
        server: None,
        ..check(&server)
    };
    assert_eq!(registry.begin_window(&stale), Err(RegisterError::Cancelled));
}

#[test]
fn no_more_windows_are_opened_once_there_are_too_many() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    for _ in 0..MAX_LEGACY_URL_COMPLETION_WINDOWS {
        assert!(registry.begin_window(&check(&server)).is_ok());
    }
    assert_eq!(
        registry.begin_window(&check(&server)),
        Err(RegisterError::LimitExceeded)
    );
}

#[test]
fn closing_a_window_throws_away_what_nothing_claimed() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let window = registry
        .begin_window(&check(&server))
        .expect("a window on a current source");

    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    assert_eq!(registry.early_completions().len(), 1);

    assert!(registry.end_window(&identity(), window, &tracer));
    assert!(registry.early_completions().is_empty());
    assert!(!registry.end_window(&identity(), window, &tracer));
}

#[test]
fn a_held_answer_stops_being_held_once_nobody_could_still_come_for_it() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .begin_window(&check(&server))
        .expect("a window on a current source");
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);

    registry.prune_early(EARLY_LEGACY_URL_COMPLETION_TTL_MS, &tracer);
    assert_eq!(registry.early_completions().len(), 1);
    registry.prune_early(EARLY_LEGACY_URL_COMPLETION_TTL_MS + 1, &tracer);
    assert!(registry.early_completions().is_empty());
}

#[test]
fn an_answer_about_a_written_down_elicitation_moves_it_along_instead() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");

    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    assert!(registry.early_completions().is_empty());
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Early);

    let (origin, id) = origin("r-elicitation");
    assert!(registry.early_recorded(&origin, id));
    registry.mark_handled(&origin, id);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
    assert!(!registry.early_recorded(&origin, id));
}

#[test]
fn a_fenced_answer_is_written_down_as_fenced() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");
    registry.journal_early(&wire("r-elicitation"), true, 0, &tracer);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::LogoutFenced);
}

#[test]
fn an_answer_that_fits_no_window_is_not_held() {
    let tracer = Tracer::disabled();
    let mut registry = LegacyUrlRegistry::new();
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    assert!(registry.early_completions().is_empty());
}

#[test]
fn the_same_answer_twice_is_only_held_once() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .begin_window(&check(&server))
        .expect("a window on a current source");
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    assert_eq!(registry.early_completions().len(), 1);
}

#[test]
fn a_candidate_claims_what_was_already_held_for_its_window() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let window = registry
        .begin_window(&check(&server))
        .expect("a window on a current source");
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);

    registry
        .register_candidates(
            &check(&server),
            Some(window),
            &["r-elicitation", "elicitation-2"],
            0,
            &tracer,
        )
        .expect("a current source takes candidates");

    assert!(registry.early_completions().is_empty());
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Early);
    assert_eq!(registry.candidates()[1].status, CandidateStatus::Issued);
}

#[test]
fn the_same_identifier_is_never_written_down_twice() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    assert_eq!(
        registry.register_candidates(&check(&server), None, &["r-elicitation", "r-elicitation"], 0, &tracer,),
        Err(RegisterError::DuplicateElicitationId)
    );
    assert!(registry.candidates().is_empty());

    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");
    assert_eq!(
        registry.register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer),
        Err(RegisterError::DuplicateElicitationId)
    );
    assert_eq!(registry.candidates().len(), 1);
}

#[test]
fn a_fenced_source_may_only_write_down_candidates_inside_a_window() {
    let tracer = Tracer::disabled();
    let mut server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let window = registry
        .begin_window(&check(&server))
        .expect("a window on a current source");

    server.auth_logout_in_progress = true;
    assert_eq!(
        registry.register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer),
        Err(RegisterError::Cancelled)
    );
    assert!(
        registry
            .register_candidates(&check(&server), Some(window), &["r-elicitation"], 0, &tracer)
            .is_ok()
    );
}

#[test]
fn candidates_are_refused_against_a_window_that_is_not_open() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    assert_eq!(
        registry.register_candidates(&check(&server), Some(9), &["r-elicitation"], 0, &tracer),
        Err(RegisterError::Cancelled)
    );
}

#[test]
fn an_answer_off_the_wire_marks_its_candidate_handled() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");
    registry.mark_wire_handled(&wire("r-elicitation"));
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
}

#[test]
fn a_registered_waiter_comes_back_with_what_it_recorded() {
    let mut waiters = Waiters::new();
    let token = waiters
        .register(waiter(vec!["r-elicitation"]))
        .expect("room for one waiter");
    assert_eq!(waiters.len(), 1);

    assert!(waiters.record_from_wire(&wire("r-elicitation"), 0));
    let recorded = waiters.unregister(token).expect("the waiter it took on");
    assert_eq!(recorded.completed(), [true]);
    assert!(waiters.is_empty());
    assert!(waiters.unregister(token).is_none());
}

#[test]
fn two_waiters_never_hold_the_same_elicitation_of_one_connection() {
    let mut waiters = Waiters::new();
    waiters
        .register(waiter(vec!["r-elicitation"]))
        .expect("room for one waiter");
    assert_eq!(
        waiters
            .register(waiter(vec!["r-elicitation", "elicitation-2"]))
            .unwrap_err(),
        RegisterError::DuplicateElicitationId
    );
}

#[test]
fn no_more_waiters_are_taken_on_once_there_are_too_many() {
    let mut waiters = Waiters::new();
    for index in 0..MAX_PENDING_LEGACY_URL_WAITERS {
        let id: &'static str = Box::leak(format!("elicitation-{index}").into_boxed_str());
        waiters.register(waiter(vec![id])).expect("room for a waiter");
    }
    assert_eq!(
        waiters.register(waiter(vec!["one-too-many"])).unwrap_err(),
        RegisterError::LimitExceeded
    );
}

#[test]
fn an_answer_stays_with_the_waiter_that_owns_it() {
    let mut waiters = Waiters::new();
    let token = waiters
        .register(waiter(vec!["r-elicitation"]))
        .expect("room for one waiter");
    assert!(waiters.record(
        &LegacyUrlCompletionIdentity {
            server_name: "docs",
            elicitation_id: "r-elicitation",
            runtime_generation: 5,
            connection_generation: 7,
            client_generation: 7,
            catalog_generation: 1,
            auth_generation: 3,
        },
        0,
    ));
    assert!(waiters.record_from_wire(&wire("r-elicitation"), 0));
    assert_eq!(waiters.get(token).expect("the waiter").completed(), [true]);
}

#[test]
fn an_answer_naming_another_connection_reaches_nobody() {
    let mut waiters = Waiters::new();
    waiters
        .register(waiter(vec!["r-elicitation"]))
        .expect("room for one waiter");
    let elsewhere = WireCompletionIdentity {
        connection_generation: 8,
        ..wire("r-elicitation")
    };
    assert!(!waiters.record_from_wire(&elsewhere, 0));
}

#[test]
fn only_a_full_identity_match_counts_as_already_recorded() {
    let mut waiters = Waiters::new();
    waiters
        .register(waiter(vec!["r-elicitation"]))
        .expect("room for one waiter");
    let (origin, id) = origin("r-elicitation");
    assert!(!waiters.completion_recorded(&origin, id));

    assert!(waiters.record_from_wire(&wire("r-elicitation"), 0));
    assert!(waiters.completion_recorded(&origin, id));

    let other_catalog = InputOrigin {
        catalog_generation: 2,
        ..origin
    };
    assert!(!waiters.completion_recorded(&other_catalog, id));
}

#[test]
fn a_waiter_is_handed_what_arrived_before_it_did() {
    let tracer = Tracer::disabled();
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);

    let token = registry
        .register_waiter(&mut waiters, waiter(vec!["r-elicitation"]), 0)
        .expect("room for one waiter");
    assert_eq!(waiters.get(token).expect("the waiter").completed(), [true]);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Handled);
}

#[test]
fn a_waiter_on_a_connection_that_is_gone_is_refused() {
    let server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    assert_eq!(
        registry
            .register_current_waiter(&mut waiters, waiter(vec!["r-elicitation"]), status(), None, 0,)
            .unwrap_err(),
        RegisterError::Cancelled
    );
    assert!(
        registry
            .register_current_waiter(&mut waiters, waiter(vec!["r-elicitation"]), status(), Some(&server), 0,)
            .is_ok()
    );
}

#[test]
fn a_waiter_admitted_while_credentials_are_going_has_what_it_holds_fenced() {
    let tracer = Tracer::disabled();
    let mut server = ready_server();
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    registry
        .register_candidates(&check(&server), None, &["r-elicitation"], 0, &tracer)
        .expect("a current source takes candidates");
    registry.journal_early(&wire("r-elicitation"), false, 0, &tracer);
    assert_eq!(registry.candidates()[0].status, CandidateStatus::Early);

    server.auth_logout_in_progress = true;
    let token = registry
        .register_current_waiter(&mut waiters, waiter(vec!["r-elicitation"]), status(), Some(&server), 0)
        .expect("an issued elicitation admits its waiter");
    assert_eq!(registry.candidates()[0].status, CandidateStatus::LogoutFenced);
    assert_eq!(waiters.get(token).expect("the waiter").completed(), [false]);
}

#[test]
fn a_waiter_on_nothing_trogonai_issued_is_refused_once_credentials_are_going() {
    let mut server = ready_server();
    server.auth_logout_in_progress = true;
    let mut registry = LegacyUrlRegistry::new();
    let mut waiters = Waiters::new();
    assert_eq!(
        registry
            .register_current_waiter(&mut waiters, waiter(vec!["r-elicitation"]), status(), Some(&server), 0,)
            .unwrap_err(),
        RegisterError::Cancelled
    );
}
