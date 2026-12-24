use std::sync::Arc;

use trogonai_harness_host::env::{Environment, MapEnvironment, NoEnvironment};
use trogonai_harness_host::memory::FixedClock;

use super::select;

fn selected(environment: &dyn Environment) -> Result<bool, String> {
    select(environment, Arc::new(FixedClock::new())).map(|journal| journal.is_some())
}

#[test]
fn no_journal_is_kept_unless_one_is_asked_for() {
    assert_eq!(selected(&NoEnvironment), Ok(false));
    assert_eq!(
        selected(&MapEnvironment::new().with("TROGONAI_AGENT_JOURNAL", "  ")),
        Ok(false)
    );
}

#[test]
fn an_unknown_journal_fails_the_launch() {
    let error = selected(&MapEnvironment::new().with("TROGONAI_AGENT_JOURNAL", "postgres")).unwrap_err();

    assert!(error.contains("TROGONAI_AGENT_JOURNAL"), "{error}");
    assert!(error.contains("postgres"), "{error}");
}

#[test]
fn a_bad_stream_name_fails_before_anything_connects() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_JOURNAL", "nats")
        .with("TROGONAI_AGENT_JOURNAL_STREAM", "has.dots")
        // Nothing listens here, so a connection attempt would fail differently.
        .with("NATS_URL", "nats://127.0.0.1:1");

    let error = selected(&environment).unwrap_err();

    assert!(error.starts_with("TROGONAI_AGENT_JOURNAL_STREAM"), "{error}");
}

#[test]
fn an_unreachable_server_fails_the_launch() {
    let environment = MapEnvironment::new()
        .with("TROGONAI_AGENT_JOURNAL", "nats")
        .with("NATS_URL", "nats://127.0.0.1:1")
        .with("NATS_TLS_DISABLED", "1");

    let error = selected(&environment).unwrap_err();

    assert!(error.contains("cannot reach NATS"), "{error}");
}
