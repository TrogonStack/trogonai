use futures_executor::block_on;
use trogonai_harness_subagent::manager::Manager;
use trogonai_harness_types::ToolCallId;
use trogonai_harness_types::time::UnixMillis;

use crate::subagent_execution::tool_host_runtime::harness::{
    Harness, NoHostAuthority, RefusingServices, a_persistent_child, access, defaults, resume, session, store_holding,
};

use super::*;

const ROOT: &str = "root-session";
const OUTSIDER: &str = "outsider-session";
const STRANGER: &str = "stranger-session";

fn send_to(target: &str) -> Command {
    Command::validated(CommandInput {
        message: Some(MessageInput {
            send: Some(MessageSendInput {
                id: target.to_owned(),
                content: "say something".to_owned(),
            }),
            milestone: None,
        }),
        ..CommandInput::default()
    })
    .expect("a send trogonai just built")
}

fn context_from(actor: &str, admitted: bool) -> Context {
    let mut context = Context::new(session(actor), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("q-call").expect("an operation name"));
    context.operation_identity = Some(AdmittedIdentity {
        identity: ReceiptIdentity {
            source: OperationIdentitySource::Human,
            epoch: 1,
        },
        admitted,
    });
    context
}

#[test]
fn a_send_that_lands_wakes_the_child_it_landed_on() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let mut context = Context::new(session(ROOT), UnixMillis::new(100));
    context.operation_id = Some(OperationId::new("create-1").expect("an operation name"));
    let created = block_on(runtime.create_child(a_persistent_child(), &mut context, &defaults()))
        .expect("a child under a root the store holds");
    let Execution::Receipt(receipt) = created else {
        panic!("a create answers with a receipt")
    };
    let child_id = receipt.target_id;

    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    let resume = resume();
    let access = access(&resume, &start);
    let landed = block_on(runtime.send_message(
        &mut owner,
        &access,
        MessageSendOptions {
            caller_id: session(ROOT),
            invocation_id: ToolCallId::new("send-1").expect("a tool call id"),
            child_id: child_id.clone(),
            content: "read this".to_owned(),
            timestamp_ms: UnixMillis::new(200),
            identity_epoch: None,
        },
    ))
    .expect("a send to a persistent child of the root");

    assert!(
        matches!(landed, Execution::Receipt(_)),
        "a send that the manager applied answers with a receipt"
    );
    let slot = owner
        .find_slot(&child_id)
        .expect("the child the send landed on holds a slot");
    assert_eq!(slot.child_id, child_id, "the slot the wake opened is the child's own");
    assert!(
        !slot.retry_interrupted,
        "the child is woken once, and not as a retry, because nothing was interrupted"
    );
}

#[test]
fn a_caller_the_root_cannot_reach_is_refused_before_the_child_is_looked_at() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT, OUTSIDER], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);

    let refused =
        block_on(runtime.send_message_with_operation(&mut owner, &send_to(STRANGER), context_from(OUTSIDER, true)))
            .expect_err("a caller hanging off nothing may not reach across the tree");

    assert_eq!(
        refused.code,
        FailureCode::CallerUnavailable,
        "caller authorization is checked before child authorization"
    );
    assert!(
        !owner.started_any(),
        "a send that was refused queued nothing, so there is nothing to wake a child for"
    );
}

#[test]
fn an_identity_the_record_let_go_of_skips_the_tree_guards_entirely() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT, OUTSIDER], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);

    let refused =
        block_on(runtime.send_message_with_operation(&mut owner, &send_to(STRANGER), context_from(OUTSIDER, false)))
            .expect_err("there is no such child to send to");

    assert_eq!(
        refused.code,
        FailureCode::SessionNotFound,
        "reaching the manager at all is the point: a caller replaying an identity the \
             record no longer holds is judged on the replay, not on a tree it is no longer \
             being measured against, so the answer comes from the store rather than from \
             either guard"
    );
}

#[test]
fn a_wake_the_owner_refuses_does_not_unsay_a_message_that_was_queued() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);

    runtime.request_start(&mut owner, &session(STRANGER), true);

    let slot = owner
        .find_slot(&session(STRANGER))
        .expect("the wake opened a slot for the child it names");
    assert!(
        slot.retry_interrupted,
        "the wake carries the child and the retry flag it was given, unchanged"
    );
}

#[test]
fn a_wake_the_owner_refuses_is_swallowed_rather_than_raised() {
    let harness = Harness::new();
    let sessions = store_holding(&[ROOT], &harness);
    let host = harness.host();
    let start = harness.child_session_start();
    let runtime = Runtime::new(&sessions, &host, session(ROOT), &NoHostAuthority, &start);
    let manager = Manager::new(&sessions);
    let mut owner = Owner::new(&sessions, &manager, &RefusingServices, None);
    owner.shutdown();

    runtime.request_start(&mut owner, &session(STRANGER), true);

    assert!(
        owner.find_slot(&session(STRANGER)).is_none(),
        "an owner that has stopped admitting work opens no slot"
    );
}
