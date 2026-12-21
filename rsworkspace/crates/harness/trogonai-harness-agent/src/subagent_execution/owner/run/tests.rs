use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_subagent::AdmissionSnapshot;
use trogonai_harness_subagent::QueuedMessage;
use trogonai_harness_subagent::admission::AdmissionInput;
use trogonai_harness_subagent::execution::recovery::{ChildResult, RunOutcome};
use trogonai_harness_subagent::execution::services::ServiceError;
use trogonai_harness_subagent::manager::Manager;

use super::super::completion::OneResult;
use super::super::fixture::{Borrowed, Host, Resume, adopt, child, queue, seed};
use super::{CaptureRequest, Owner};
use crate::subagent_execution::services::Services;
use crate::subagent_execution::tool_host_runtime::ChildRunner;
use crate::subagent_execution::turn_context::TurnContext;

/// A capture that admits the turn under a model the child never asked
/// for, so [`run_one`](super::Owner::run_one) sees an admission that
/// disagrees with the record it just read.
struct MismatchedAdmission;

#[async_trait(?Send)]
impl ChildRunner for MismatchedAdmission {
    async fn run(
        &self,
        _turn: &mut TurnContext<'_>,
        _message: QueuedMessage,
        _admission: AdmissionSnapshot,
        _cancel: &trogonai_harness_host::CancelToken,
        _communication: &mut Option<Box<dyn trogonai_harness_subagent::scheduler_persistence::LedgerScope>>,
    ) -> Result<RunOutcome, ServiceError> {
        unreachable!("a mismatched admission must never reach a run")
    }
}

#[async_trait(?Send)]
impl Services for MismatchedAdmission {
    async fn capture(&self, request: CaptureRequest) -> Result<AdmissionSnapshot, ServiceError> {
        Ok(AdmissionSnapshot::captured(AdmissionInput::new(
            request.parent_id.as_str(),
            request.source_id.as_str(),
            "a/different-model",
        ))
        .expect("a parent, a source and a model is enough"))
    }
}

#[test]
fn a_child_with_nothing_queued_is_told_there_is_no_work() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");

    let result = block_on(owner.run_one(&child("child-a"), &resume.as_access(), &held.as_host()));

    assert_eq!(result, OneResult::Child(ChildResult::NoWork));
}

#[test]
fn a_capture_that_refuses_the_turn_fails_admission_rather_than_running_it() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let mut owner = Owner::new(&borrowed.store, &manager, &borrowed.services, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");

    let result = block_on(owner.run_one(&child("child-a"), &resume.as_access(), &held.as_host()));

    assert_eq!(result, OneResult::Child(ChildResult::AdmissionFailed));
}

#[test]
fn an_admission_that_disagrees_with_the_record_fails_rather_than_running_the_turn() {
    let borrowed = Borrowed::new();
    let held = Host::new();
    let resume = Resume::new(&held);
    seed(&borrowed, &held, &["parent-id", "child-a"]);
    let manager = Manager::new(&borrowed.store);
    adopt(&manager, &held, "parent-id", "child-a");
    queue(&manager, &held, "parent-id", "child-a");
    let mismatched = MismatchedAdmission;
    let mut owner = Owner::new(&borrowed.store, &manager, &mismatched, None);
    owner.start(&child("child-a"), false).expect("a fresh slot");

    let result = block_on(owner.run_one(&child("child-a"), &resume.as_access(), &held.as_host()));

    assert_eq!(result, OneResult::Child(ChildResult::AdmissionFailed));
}
