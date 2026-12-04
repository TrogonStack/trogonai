use futures_executor::block_on;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;

use trogonai_harness_subagent::manager::{Context, Execution};

use crate::subagent_execution::tool_host_runtime::harness::{
    Harness, NoHostAuthority, a_persistent_child, defaults, session, store_holding,
};
use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;

use super::*;

const CHILD: &str = "child-session";
const ROOT: &str = "root-session";

fn runtime<'call>(
    sessions: &'call SessionStore,
    host: &'call SessionHost<'call>,
    authority: &'call NoHostAuthority,
    start: &'call ChildSessionStart,
) -> Runtime<'call> {
    Runtime::new(sessions, host, session("root-session"), authority, start)
}

fn work() -> OperationId {
    OperationId::new("q-call").expect("an operation name")
}

#[test]
fn a_poll_for_a_child_with_no_record_is_refused_by_the_store_it_reached() {
    let harness = Harness::new();
    let sessions = store_holding(&[], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &NoHostAuthority, &start);

    let refused = block_on(runtime.poll(&session(CHILD), &work(), UnixMillis::new(100)))
        .expect_err("a child with no record cannot be polled");

    assert_eq!(refused, Error::SessionNotFound);
}

#[test]
fn a_poll_for_work_no_child_is_running_finds_nothing_reporting() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = runtime(&sessions, &host, &NoHostAuthority, &start);
    let mut context = Context::new(session(ROOT), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(runtime.create_child(a_persistent_child(), &mut context, &defaults()))
        .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };

    let outcome = block_on(runtime.poll(&receipt.target_id, &work(), UnixMillis::new(200)))
        .expect("a child whose record reads back");

    assert_eq!(outcome, PollOutcome::Inactive);
}
