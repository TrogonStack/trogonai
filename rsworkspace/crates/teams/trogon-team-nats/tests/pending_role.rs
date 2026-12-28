use std::num::NonZeroU32;

use futures::{StreamExt as _, TryStreamExt as _, stream};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_team_nats::{PendingRoleError, PendingRoleKey, PendingRoleRequest, PendingRoleRequests, PendingRoleStatus};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

const PROJECT_LIMIT: usize = 4_096;

fn budget() -> TestResult<NonZeroU32> {
    NonZeroU32::new(1_048_576).ok_or_else(|| "budget".into())
}

fn enumeration_budget() -> TestResult<NonZeroU32> {
    NonZeroU32::new(64 * 1024 * 1024).ok_or_else(|| "budget".into())
}

fn key(project: &str, team: &str, sender: &str, request: &str) -> PendingRoleKey {
    PendingRoleKey {
        project_id: project.into(),
        team_id: team.into(),
        sender_peer_id: sender.into(),
        request_id: request.into(),
    }
}

fn request(created_at_ms: u64, expires_at_ms: u64, sealed_ref: &str, fingerprint_tag: u8) -> PendingRoleRequest {
    PendingRoleRequest {
        agent_id: "agent-1".into(),
        agent_revision: 3,
        collaboration_ref: "collab-1".into(),
        role_id: "reviewer".into(),
        budget: 10,
        required_capabilities: vec!["code".into()],
        sealed_ref: sealed_ref.into(),
        integrity_digest: vec![fingerprint_tag.wrapping_add(1); 32],
        semantic_fingerprint: vec![fingerprint_tag; 32],
        size: 64,
        created_at_ms,
        expires_at_ms,
    }
}

#[tokio::test]
async fn reopen_preserves_enqueue_retry_and_rejects_conflicting_terms() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let queue = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    let key = key("shop", "checkout", "peer-a", "req-1");
    assert!(queue.get(&key).await?.is_none());

    let first = request(1_000, 61_000, "claims/a", 7);
    let enqueued = queue.enqueue(&key, first.clone()).await?;
    assert_eq!(enqueued.revision, 1);
    assert_eq!(enqueued.attempts, 0);
    assert_eq!(enqueued.next_attempt_ms, 1_000);
    assert!(matches!(enqueued.status, PendingRoleStatus::Pending));

    let retry = request(1_500, 61_500, "claims/b", 7);
    let again = queue.enqueue(&key, retry).await?;
    assert_eq!(again.request.sealed_ref, "claims/a");
    assert_eq!(again.request.created_at_ms, 1_000);
    assert_eq!(again.revision, 1);

    assert!(matches!(
        queue.enqueue(&key, request(1_500, 61_501, "claims/b", 7)).await,
        Err(PendingRoleError::Conflict)
    ));
    let conflict = request(1_000, 61_000, "claims/a", 8);
    assert!(matches!(
        queue.enqueue(&key, conflict).await,
        Err(PendingRoleError::Conflict)
    ));

    let reopened = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    let recovered = reopened.get(&key).await?.ok_or("missing")?;
    assert_eq!(recovered.request.sealed_ref, first.sealed_ref);
    assert_eq!(recovered.request.semantic_fingerprint, first.semantic_fingerprint);
    assert_eq!(recovered.revision, 1);
    Ok(())
}

#[tokio::test]
async fn attempt_accept_expire_honor_revision_schedule_and_bounds() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let queue = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    let target = key("shop", "checkout", "peer-a", "req-2");
    let created = 10_000;
    let expires = created + 300_000;
    let enqueued = queue.enqueue(&target, request(created, expires, "claims/c", 1)).await?;

    assert!(matches!(
        queue.attempt(&target, enqueued.revision, created - 1).await,
        Err(PendingRoleError::Invalid)
    ));
    let attempted = queue.attempt(&target, enqueued.revision, created).await?;
    assert_eq!(attempted.attempts, 1);
    assert_eq!(attempted.next_attempt_ms, created + 2_000);
    assert_eq!(attempted.revision, 2);
    assert!(matches!(
        queue
            .attempt(&target, enqueued.revision, attempted.next_attempt_ms)
            .await,
        Err(PendingRoleError::Conflict)
    ));

    assert!(matches!(
        queue
            .attempt(&target, attempted.revision, attempted.next_attempt_ms - 1)
            .await,
        Err(PendingRoleError::Invalid)
    ));
    assert!(matches!(
        queue.expire(&target, attempted.revision, expires - 1).await,
        Err(PendingRoleError::Invalid)
    ));

    let accepted = queue.accept(&target, attempted.revision, "msg-1").await?;
    assert!(matches!(accepted.status, PendingRoleStatus::Accepted(ref id) if id == "msg-1"));
    assert_eq!(accepted.revision, 3);
    assert!(matches!(
        queue.accept(&target, accepted.revision, "msg-2").await,
        Err(PendingRoleError::Invalid)
    ));

    let other = key("shop", "checkout", "peer-a", "req-3");
    let pending = queue.enqueue(&other, request(created, expires, "claims/d", 2)).await?;
    assert!(matches!(
        queue.attempt(&other, pending.revision, expires).await,
        Err(PendingRoleError::Invalid)
    ));
    let expired = queue.expire(&other, pending.revision, expires).await?;
    assert!(matches!(expired.status, PendingRoleStatus::Expired));
    assert_eq!(expired.revision, 2);
    Ok(())
}

#[tokio::test]
async fn exhausted_attempts_may_expire_before_ttl() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let queue = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    let key = key("shop", "checkout", "peer-b", "req-4");
    let mut view = queue.enqueue(&key, request(1_000, 301_000, "claims/e", 3)).await?;
    let mut now = view.next_attempt_ms;
    for _ in 0..150 {
        view = queue.attempt(&key, view.revision, now).await?;
        now = view.next_attempt_ms;
    }
    assert_eq!(view.attempts, 150);
    assert!(matches!(
        queue.attempt(&key, view.revision, now).await,
        Err(PendingRoleError::Invalid)
    ));
    // Exhaustion allows expiry before the wall-clock TTL is due.
    let before_ttl = now.checked_sub(2_000).ok_or("clock")?;
    assert!(before_ttl < 301_000);
    let expired = queue.expire(&key, view.revision, before_ttl).await?;
    assert!(matches!(expired.status, PendingRoleStatus::Expired));
    Ok(())
}

#[tokio::test]
async fn tenants_are_isolated_and_lists_sort_and_fail_closed() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let left = PendingRoleRequests::open(broker.jetstream().await, "tenant-a", budget()?).await?;
    let right = PendingRoleRequests::open(broker.jetstream().await, "tenant-b", budget()?).await?;
    let a = key("shop", "checkout", "peer-a", "req-a");
    let b = key("shop", "checkout", "peer-b", "req-b");
    let c = key("shop", "support", "peer-c", "req-c");
    left.enqueue(&a, request(1_000, 10_000, "claims/a", 1)).await?;
    left.enqueue(&c, request(1_000, 10_000, "claims/c", 2)).await?;
    left.enqueue(&b, request(1_000, 10_000, "claims/b", 3)).await?;
    right.enqueue(&a, request(1_000, 10_000, "claims/right", 4)).await?;

    assert!(right.get(&b).await?.is_none());
    assert_eq!(left.get(&a).await?.ok_or("missing")?.request.sealed_ref, "claims/a");
    assert_eq!(
        right.get(&a).await?.ok_or("missing")?.request.sealed_ref,
        "claims/right"
    );

    let listed = left.list("shop", 8).await?;
    assert!(listed == vec![a.clone(), b.clone(), c.clone()]);
    assert!(left.list("shop", 3).await? == listed);
    assert!(matches!(left.list("shop", 2).await, Err(PendingRoleError::Overflow)));
    assert!(left.list("missing", 8).await?.is_empty());
    assert!(left.pending_for_agent("shop", "checkout", "agent-1", 3).await? == [a.clone(), b.clone()]);
    assert!(
        left.pending_for_agent("shop", "checkout", "agent-2", 3)
            .await?
            .is_empty()
    );
    assert!(matches!(
        left.pending_for_agent("shop", "checkout", "agent-1", 2).await,
        Err(PendingRoleError::Overflow)
    ));
    left.expire(&b, 1, 10_000).await?;
    assert!(left.pending_for_agent("shop", "checkout", "agent-1", 3).await? == [a]);

    assert!(matches!(
        PendingRoleRequests::open(broker.jetstream().await, "", budget()?).await,
        Err(PendingRoleError::Invalid)
    ));
    assert!(matches!(
        left.enqueue(
            &key("", "checkout", "peer", "req"),
            request(1_000, 10_000, "claims/x", 5)
        )
        .await,
        Err(PendingRoleError::Invalid)
    ));
    assert!(matches!(
        left.enqueue(
            &key("shop", "checkout", "peer", "req"),
            request(1_000, 1_000 + 300_001, "claims/x", 5)
        )
        .await,
        Err(PendingRoleError::Invalid)
    ));
    Ok(())
}

#[tokio::test]
async fn stale_revision_conflicts_after_concurrent_progress() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let queue = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    let key = key("shop", "checkout", "peer-a", "req-5");
    let enqueued = queue.enqueue(&key, request(5_000, 65_000, "claims/f", 9)).await?;
    let progressed = queue.attempt(&key, enqueued.revision, 5_000).await?;
    assert!(matches!(
        queue.accept(&key, enqueued.revision, "msg-stale").await,
        Err(PendingRoleError::Conflict)
    ));
    let accepted = queue.accept(&key, progressed.revision, "msg-ok").await?;
    assert!(matches!(accepted.status, PendingRoleStatus::Accepted(ref id) if id == "msg-ok"));
    let reopened = PendingRoleRequests::open(broker.jetstream().await, "tenant", budget()?).await?;
    assert!(matches!(
        reopened.get(&key).await?.ok_or("missing")?.status,
        PendingRoleStatus::Accepted(ref id) if id == "msg-ok"
    ));
    Ok(())
}

#[tokio::test]
async fn list_enumerates_retained_keys_across_server_subject_pages() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let queue = PendingRoleRequests::open(broker.jetstream().await, "tenant", enumeration_budget()?).await?;

    // Each key has a real first event. The queue must inspect every subject
    // even when JetStream splits the listing across server pages.
    let expected: Vec<_> = (0..PROJECT_LIMIT)
        .map(|index| key("shop", "checkout", "peer", &format!("r{index:04}")))
        .collect();
    stream::iter(&expected)
        .map(|target| queue.enqueue(target, request(1_000, 10_000, "claims/original", 10)))
        .buffer_unordered(16)
        .try_for_each(|_| async { Ok(()) })
        .await?;
    let other = key("noise", "checkout", "peer", "r0000");
    queue
        .enqueue(&other, request(1_000, 10_000, "claims/other", 11))
        .await?;
    assert!(queue.list("shop", PROJECT_LIMIT).await? == expected);
    assert!(queue.list("noise", 1).await? == [other]);

    // A late insert that sorts before the old first key must not displace
    // the last retained key and make the scan appear complete.
    let late = key("shop", "aaa", "peer", "late");
    queue.enqueue(&late, request(1_000, 10_000, "claims/late", 12)).await?;
    assert!(matches!(
        queue.list("shop", PROJECT_LIMIT).await,
        Err(PendingRoleError::Overflow)
    ));
    let expanded = queue.list("shop", PROJECT_LIMIT + 1).await?;
    assert!(expanded.first() == Some(&late));
    assert!(expanded[1..] == expected);
    Ok(())
}
