#![allow(clippy::unwrap_used)]

use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_scheduler::command_host::SubjectAccess;
use trogon_scheduler::commands::domain::{DeliveryRoute, SamplingSubject};

use super::authorize;

#[test]
fn delivery_is_limited_to_one_task_token_under_the_callers_identity() {
    let owner = CommandPrincipal::new(PrincipalKind::Service, PrincipalId::new("west").unwrap());
    let allowed = |target| authorize(&owner, SubjectAccess::Deliver(&DeliveryRoute::new(target).unwrap()));
    assert!(allowed("t3code.due.v1.service.west.task1"));
    assert!(!allowed("t3code.due.v1.service.east.task1"));
    assert!(!allowed("t3code.due.v1.agent.west.task1"));
    assert!(!allowed("t3code.due.v1.service.west.task1.extra"));
    let source = SamplingSubject::new("t3code.due.v1.service.west.task1").unwrap();
    assert!(!authorize(&owner, SubjectAccess::Sample(&source)));
}
