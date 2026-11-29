use super::*;
use crate::approval_registry::{Registry, RegistryError, RelationshipRegistration};
use std::future::Future;

#[test]
fn repeated_approval_registration_and_responses_do_not_duplicate_or_hold_work() {
    let harness = Harness::new();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &blocked_on("c1", "p1", "w1"));
    let host = harness.host();
    let input = tool_approval("approval-replay", "c1", "p1", "w1");
    for _ in 0..171 {
        let registry = DurableRegistry::new(&sessions, &host);
        block_on(registry.register(offered(&input))).unwrap();
    }
    let pending = read_ledger(&sessions, "c1");
    assert_eq!(pending.approvals().len(), 1);
    assert_eq!(pending.deliveries().len(), 1);
    assert_eq!(pending.approvals()[0].status(), ApprovalStatus::Pending);
    let response = answer("approval-replay", "c1", PromptAnswer::Once);
    block_on(DurableRegistry::new(&sessions, &host).commit_response(&response, input.identity_fingerprint())).unwrap();
    let settled = read_ledger(&sessions, "c1").generation();
    let control = read_record(&sessions, "c1");
    let sequence = control.next_event_sequence;
    assert_eq!(control.queue.len(), 1);
    assert_eq!(control.queue[0].status, QueueStatus::Running);
    assert_eq!(control.state, State::Running);
    for _ in 0..171 {
        block_on(DurableRegistry::new(&sessions, &host).commit_response(&response, input.identity_fingerprint()))
            .unwrap();
    }
    let control = read_record(&sessions, "c1");
    assert_eq!(control.next_event_sequence, sequence);
    assert_eq!(control.queue[0].status, QueueStatus::Running);
    assert_eq!(read_ledger(&sessions, "c1").generation(), settled);
}

#[derive(Default)]
struct RegistrationGate(std::sync::atomic::AtomicBool);

#[async_trait::async_trait]
impl Timer for RegistrationGate {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::poll_fn(|_| {
            if self.0.load(std::sync::atomic::Ordering::SeqCst) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
    }
}

#[test]
fn registration_replays_cannot_multiply_while_the_durable_write_is_blocked() {
    let mut harness = Harness::new();
    let gate = Arc::new(RegistrationGate::default());
    harness.timer = gate.clone();
    let sessions = store_holding(&["c1", "p1"]);
    write_record(&sessions, &child_record("c1", Some("p1")));
    let host = harness.host();
    let registry = Registry::new(DurableRegistry::new(&sessions, &host));
    let registration = || RelationshipRegistration {
        stable_request_id: operation("inflight-approval"),
        child_id: session("c1"),
        root_id: session("p1"),
        relationship: RelationshipApproval::new(RelationshipAction::Attach, session("p1"), operation("attach-once"))
            .unwrap(),
        label: content("Attach fixture child"),
        operation_identity_admitted: true,
        timestamp_ms: UnixMillis::new(5),
    };
    let mut cap = block_on(sessions.open_subagent_control_writable(&session("c1"))).unwrap();
    let mut control = control_store::Store::new(&mut cap, session("c1"));
    let lock = block_on(control.acquire_lock(host.clock.as_ref(), host.timer, host.cancel)).unwrap();
    let mut first = std::pin::pin!(registry.register_relationship(host.tracer, registration()));
    let mut context = std::task::Context::from_waker(std::task::Waker::noop());
    assert!(first.as_mut().poll(&mut context).is_pending());
    assert_eq!(registry.pending_revision(), 0);
    for _ in 0..171 {
        let mut replay = std::pin::pin!(registry.register_relationship(host.tracer, registration()));
        assert!(matches!(
            replay.as_mut().poll(&mut context),
            std::task::Poll::Ready(Ok(()))
        ));
    }
    assert_eq!(registry.pending_revision(), 0);
    let mut conflict = registration();
    conflict.label = content("Different request under the same identity");
    let mut refused = std::pin::pin!(registry.register_relationship(host.tracer, conflict));
    assert!(matches!(
        refused.as_mut().poll(&mut context),
        std::task::Poll::Ready(Err(RegistryError::RequestConflict))
    ));
    drop(lock);
    gate.0.store(true, std::sync::atomic::Ordering::SeqCst);
    assert!(matches!(
        first.as_mut().poll(&mut context),
        std::task::Poll::Ready(Ok(()))
    ));
    assert_eq!(registry.pending_revision(), 1);
    let ledger = read_ledger(&sessions, "c1");
    assert_eq!(ledger.approvals().len(), 1);
    assert_eq!(ledger.deliveries().len(), 1);
}
