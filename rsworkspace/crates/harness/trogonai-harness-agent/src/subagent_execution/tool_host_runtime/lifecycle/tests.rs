use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_session::log::Options as LogOptions;
use trogonai_harness_session::store_types::ResumeOptions;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_subagent::execution::recovery::RecoveryReport;
use trogonai_harness_subagent::manager::{Context, Execution, Manager};
use trogonai_harness_subagent::name::OperationId;
use trogonai_harness_types::SessionId;

use crate::subagent_execution::tool_host_runtime::harness::{
    Harness, NoHostAuthority, NoImages, RecordingSink, RefusingServices, a_persistent_child, defaults, session,
    store_holding,
};
use crate::subagent_execution::tool_host_runtime::runtime::ChildSessionStart;

use super::*;

const ROOT: &str = "root-session";
const FAILURE_LINE: &str = "host exit recovery failed";

fn resume() -> ResumeOptions {
    ResumeOptions {
        allow_large_legacy: false,
        seed_preferences: None,
        log: LogOptions::default(),
        keep_recorded_workspace: false,
    }
}

fn access<'a>(resume: &'a ResumeOptions, start: &'a ChildSessionStart) -> ResumeAccess<'a> {
    ResumeAccess {
        resume,
        images: &NoImages,
        wait: &start.wait,
    }
}

/// A root with one persistent child holding work nobody ran, which is
/// exactly the tree a host that went away leaves behind.
fn a_child_left_mid_flight(runtime: &mut Runtime<'_>) -> SessionId {
    let mut context = Context::new(session(ROOT), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(runtime.create_child(a_persistent_child(), &mut context, &defaults()))
        .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    receipt.target_id
}

/// What a pass over this tree still has left to do.
fn what_is_left(owner: &mut Owner<'_>, host: &SessionHost<'_>, start: &ChildSessionStart) -> RecoveryReport {
    let resume = resume();
    block_on(owner.recover_tree(&access(&resume, start), host, &session(ROOT), UnixMillis::new(300)))
        .expect("a pass over a root the store holds")
}

#[test]
fn a_host_whose_owner_ran_a_child_reconciles_the_tree_on_the_way_down() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let mut runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let child_id = a_child_left_mid_flight(&mut runtime);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    owner.start(&child_id, false).expect("a fresh slot");
    let resume = resume();

    block_on(runtime.host_exit(&mut owner, &access(&resume, &start), UnixMillis::new(200)));

    assert!(owner.is_closed());
    assert_eq!(
        what_is_left(&mut owner, &host, &start),
        RecoveryReport::default(),
        "the pass on the way down is what left nothing for a later one to find"
    );
}

#[test]
fn a_host_whose_owner_never_ran_anything_leaves_the_tree_alone() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let mut runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    a_child_left_mid_flight(&mut runtime);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();

    block_on(runtime.host_exit(&mut owner, &access(&resume, &start), UnixMillis::new(200)));

    assert!(owner.is_closed());
    // The same tree the other test finds already reconciled. An owner that
    // never started a child has nothing of its own to put back, and a pass
    // it did not run is one this store still owes.
    assert_eq!(
        what_is_left(&mut owner, &host, &start),
        RecoveryReport {
            sessions_changed: 1,
            work_interrupted: 1,
            ..RecoveryReport::default()
        }
    );
}

#[test]
fn a_root_the_store_no_longer_holds_is_not_a_failure_on_the_way_down() {
    let sink = Arc::new(RecordingSink::default());
    let harness = Harness::recording(&sink);
    let sessions = store_holding(&[], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    owner.start(&session("child-session"), false).expect("a fresh slot");
    let resume = resume();

    block_on(runtime.host_exit(&mut owner, &access(&resume, &start), UnixMillis::new(200)));

    assert!(owner.is_closed());
    // A root that is gone is a tree with nothing left in it to reconcile,
    // not a pass that could not run, so there is nothing to report.
    assert!(!sink.mentions(FAILURE_LINE));
}
