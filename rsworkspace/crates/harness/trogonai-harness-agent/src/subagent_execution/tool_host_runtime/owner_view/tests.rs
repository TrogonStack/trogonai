use std::cell::RefCell;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_session::log::Options;
use trogonai_harness_subagent::Configuration;
use trogonai_harness_subagent::admission::AdmissionInput;
use trogonai_harness_subagent::execution::preferences::TurnPreferences;
use trogonai_harness_subagent::name::{OperationId, SubagentName};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::time::UnixMillis;

use super::*;
use crate::subagent_execution::tool_host_runtime::UnavailableChildRunner;
use crate::subagent_execution::tool_host_runtime::harness::{
    Harness, NoHostAuthority, opened_in, session, store_holding,
};
use crate::subagent_execution::turn_context::SessionWrite;

const ROOT: &str = "root-session";

/// A runner that answers every turn the same way and remembers what it was
/// asked, so a forward can be told apart from a stub that merely compiles.
#[derive(Default)]
struct RecordingRunner {
    seen: RefCell<Vec<String>>,
}

#[async_trait(?Send)]
impl ChildRunner for RecordingRunner {
    async fn run(
        &self,
        _turn: &mut TurnContext<'_>,
        message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        self.seen.borrow_mut().push(message.content);
        Ok(RunOutcome::Paused)
    }
}

fn admitted() -> AdmissionSnapshot {
    AdmissionSnapshot::captured(AdmissionInput::new(ROOT, "child-session", "anthropic/claude-opus-5"))
        .expect("a parent, a source and a model is enough")
}

#[test]
fn an_owner_built_here_supervises_the_runtime_s_own_sessions() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);

    let services = runtime.services(&UnavailableChildRunner);
    let owner = runtime.owner_value(&services);

    assert!(std::ptr::eq(owner.persistence(), runtime.ordinary.as_ref()));
    assert!(!owner.is_closed());
    assert!(!owner.started_any());
}

#[test]
fn every_owner_asked_for_here_is_a_new_one() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);

    let services = runtime.services(&UnavailableChildRunner);
    let mut first = runtime.owner_value(&services);
    first.shutdown();

    // Here the owned half starts empty every time, which is why a caller has to hold the
    // owner it was given rather than ask for another.
    assert!(first.is_closed());
    assert!(!runtime.owner_value(&services).is_closed());
}

#[test]
fn a_turn_run_through_the_services_reaches_the_runner_they_were_built_with() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let mut opened = opened_in(&sessions, &harness, "child-session");
    let host = harness.host();
    let start = harness.child_session_start();
    let runner = RecordingRunner::default();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let options = Options::default();
    let write = SessionWrite {
        options: &options,
        host: &host,
    };
    let mut turn =
        TurnContext::new(&mut opened, 8, write, Arc::new(Tracer::disabled())).expect("a turn over a fresh session");
    let mut communication = None;

    let outcome = block_on(runtime.services(&runner).run(
        &mut turn,
        QueuedMessage::new(
            OperationId::new("r-work").expect("an operation name"),
            session(ROOT),
            "do the thing",
            UnixMillis::new(1),
        ),
        admitted(),
        &CancelToken::new(),
        &mut communication,
    ));

    assert_eq!(outcome, Ok(RunOutcome::Paused));
    assert_eq!(runner.seen.borrow().as_slice(), ["do the thing"]);
}

#[test]
fn an_admission_asked_of_the_services_seam_is_settled_by_the_runtime_s_own_resolver() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);

    let refused = block_on(Services::capture(
        &runtime.services(&UnavailableChildRunner),
        CaptureRequest {
            child_id: session("no-such-child"),
            parent_id: session(ROOT),
            source_id: session(ROOT),
            configuration: Configuration::new(SubagentName::new("scout").expect("a subagent name")),
            preferences: TurnPreferences {
                service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                model: ModelId::new("session/default").expect("a model name"),
                effort: ReasoningEffort::Auto,
            },
        },
    ))
    .expect_err("nothing resolves this host's authority in this harness");

    // Only the runtime's own resolver can answer this way, so the seam
    // reached it rather than a canned refusal of its own.
    assert_eq!(refused, ServiceError::AdmissionFailed);
}
