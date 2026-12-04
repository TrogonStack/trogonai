use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};

use super::*;
use crate::call_result::{
    InputOrigin, LegacyUrlAcceptTransition, LegacyUrlCompletion, LegacyUrlCompletionStatus, LegacyUrlConsumeTransition,
};
use crate::elicitation::{Binding, Operation, Scope};
use crate::legacy_url_completion::Waiter;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;

include!("../ownership_tests.rs");

struct Nowhere;

impl LegacyUrlCompletionSink for Nowhere {
    fn accept(&self, _origin: &InputOrigin<'_>, _elicitation_id: &str) -> LegacyUrlAcceptTransition {
        LegacyUrlAcceptTransition::Missing
    }

    fn consume(&self, _completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition {
        LegacyUrlConsumeTransition::Missing
    }

    fn publish(&self, _payload: String) {}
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

#[test]
fn no_two_runtimes_are_given_the_same_number() {
    let first = McpRuntime::new(Capabilities::default());
    let second = McpRuntime::new(Capabilities::default());
    assert_ne!(first.generation(), second.generation());
}

#[test]
fn the_legacy_url_side_is_numbered_once_something_is_listening() {
    let mut runtime = McpRuntime::new(Capabilities::default());
    assert_eq!(runtime.legacy_url_generation(), None);

    runtime.set_legacy_url_completion_sink(Some(Box::new(Nowhere)));
    let numbered = runtime
        .legacy_url_generation()
        .expect("a sink gives the legacy URL side its number");

    runtime.set_legacy_url_completion_sink(Some(Box::new(Nowhere)));
    assert_eq!(runtime.legacy_url_generation(), Some(numbered));

    runtime.set_legacy_url_completion_sink(None);
    assert_eq!(runtime.legacy_url_generation(), Some(numbered));
    assert!(runtime.sink().is_none());
}

#[test]
fn a_lease_is_counted_until_whoever_took_it_is_done() {
    let tracer = Tracer::disabled();
    let mut runtime = McpRuntime::new(Capabilities::default());
    let waiters = Waiters::new();
    let first = runtime.acquire_use(&tracer).expect("nothing is retiring");
    let second = runtime.acquire_use(&tracer).expect("nothing is retiring");
    drop(first);

    let retirement = runtime.retire(&waiters, &tracer);
    assert_eq!(retirement.outstanding(), 1);

    drop(second);
    assert_eq!(retirement.outstanding(), 0);
}

#[test]
fn a_runtime_is_not_retired_until_every_lease_is_back() {
    let tracer = Tracer::disabled();
    let mut runtime = McpRuntime::new(Capabilities::default());
    let waiters = Waiters::new();
    let lease = runtime.acquire_use(&tracer).expect("nothing is retiring");

    let retirement = runtime.retire(&waiters, &tracer);
    assert_eq!(retirement.outstanding(), 1);
    assert!(!retirement.finished());
    assert!(runtime.acquire_use(&tracer).is_none());

    drop(lease);
    assert!(retirement.finished());
}

#[test]
fn retiring_tells_everybody_waiting_that_no_answer_is_coming() {
    let tracer = Tracer::disabled();
    let mut runtime = McpRuntime::new(Capabilities::default());
    let mut waiters = Waiters::new();
    let waiting = Waiter::new(binding(), vec!["r-elicitation"]);
    let signal = Arc::clone(waiting.signal());
    waiters.register(waiting).expect("nothing clashes");
    let retiring = runtime.retiring();
    let cancelled = runtime.discovery_cancelled();

    drop(runtime.retire(&waiters, &tracer));

    assert_eq!(signal.status(), LegacyUrlCompletionStatus::Cancelled);
    assert!(retiring.load(Ordering::Acquire));
    assert!(cancelled.load(Ordering::Acquire));
    assert_eq!(runtime.deferred_discovery, DiscoveryState::Complete);
}

#[test]
fn giving_up_one_connection_leaves_the_others_waiting() {
    let tracer = Tracer::disabled();
    let mut runtime = McpRuntime::new(Capabilities::default());
    let mut waiters = Waiters::new();
    let here = Waiter::new(binding(), vec!["r-elicitation"]);
    let elsewhere = Waiter::new(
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

    runtime.cancel_legacy_url_waiters_for_server(&waiters, "docs", 7, &tracer);

    assert_eq!(here_signal.status(), LegacyUrlCompletionStatus::Cancelled);
    assert_eq!(elsewhere_signal.status(), LegacyUrlCompletionStatus::Pending);
}

#[test]
fn closing_gives_up_every_server_it_was_holding() {
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock);
    let transport = OfflineTransport;
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    }));

    block_on(runtime.close(
        &NoLegacyUrlWaiters,
        PostSeams {
            http: &transport,
            clock: timer.clock(),
            timer: &timer,
        },
    ));

    assert!(runtime.servers.is_empty());
    assert!(runtime.discovery_cancelled().load(Ordering::Acquire));
}
