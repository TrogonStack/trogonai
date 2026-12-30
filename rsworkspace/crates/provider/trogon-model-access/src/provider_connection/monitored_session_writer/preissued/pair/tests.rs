use nkeys::KeyPair;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_nats::NatsToken;
use trogon_secrets_client::TenantAccount;
use trogon_session_store::SessionKey;
use trogon_team_nats::TrustedTeamSessionRuntime;
use trogon_team_rpc::{DirectAssignment, ExpectedAssignment};

use super::MonitoredSessionWriterError;
use super::{FreshRole, confirm_both, require_pair_shape};
use crate::provider_connection::session_rpc::PreissuedAssignment;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

fn session(id: &str) -> SessionKey {
    SessionKey::new(NatsToken::new("workspace").unwrap(), id).unwrap()
}

fn mapping(caller: &str, session: &str) -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: format!("installation-{caller}"),
        native_session_id: session.into(),
        caller_id: caller.into(),
        collaboration_ref: "checkout".into(),
    }
}

fn sender_assignment() -> DirectAssignment {
    DirectAssignment::for_session(
        &mapping("recipient", "session-recipient"),
        "review-installed",
        "task".into(),
    )
    .unwrap()
}

fn recipient_assignment() -> PreissuedAssignment {
    PreissuedAssignment::Autonomous(ExpectedAssignment::for_session(&mapping("sender", "session-sender")).unwrap())
}

fn other_route_recipient() -> PreissuedAssignment {
    let mut other = mapping("sender", "session-sender");
    other.collaboration_ref = "other".into();
    PreissuedAssignment::Autonomous(ExpectedAssignment::for_session(&other).unwrap())
}

#[test]
fn complementary_roles_require_distinct_sessions_same_tenant_and_shared_route() {
    let account = tenant();
    let lead = session("lead");
    let review = session("review");
    let sender = sender_assignment();
    let recipient = recipient_assignment();

    assert!(
        require_pair_shape(
            (&account, &lead, FreshRole::Sender(&sender)),
            (&account, &review, FreshRole::Recipient(&recipient)),
        )
        .is_ok()
    );
    assert!(
        require_pair_shape(
            (&account, &review, FreshRole::Recipient(&recipient)),
            (&account, &lead, FreshRole::Sender(&sender)),
        )
        .is_ok()
    );

    assert!(matches!(
        require_pair_shape(
            (&account, &lead, FreshRole::Sender(&sender)),
            (&account, &lead, FreshRole::Recipient(&recipient)),
        ),
        Err(MonitoredSessionWriterError::Pair)
    ));
    assert!(matches!(
        require_pair_shape(
            (&account, &lead, FreshRole::Sender(&sender)),
            (&tenant(), &review, FreshRole::Recipient(&recipient)),
        ),
        Err(MonitoredSessionWriterError::Pair)
    ));
    assert!(matches!(
        require_pair_shape(
            (&account, &lead, FreshRole::Sender(&sender)),
            (&account, &review, FreshRole::Sender(&sender)),
        ),
        Err(MonitoredSessionWriterError::Pair)
    ));
    assert!(matches!(
        require_pair_shape(
            (&account, &lead, FreshRole::Recipient(&recipient)),
            (&account, &review, FreshRole::Recipient(&recipient)),
        ),
        Err(MonitoredSessionWriterError::Pair)
    ));

    let mismatched = other_route_recipient();
    assert!(matches!(
        require_pair_shape(
            (&account, &lead, FreshRole::Sender(&sender)),
            (&account, &review, FreshRole::Recipient(&mismatched)),
        ),
        Err(MonitoredSessionWriterError::Pair)
    ));
}

#[tokio::test]
async fn first_confirmed_side_waits_for_its_sibling() {
    let shutdown = CancellationToken::new();
    let left_stop = shutdown.child_token();
    let right_stop = shutdown.child_token();
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let (fast_done_tx, fast_done_rx) = oneshot::channel::<()>();

    let fast = async move {
        let _ = fast_done_tx.send(());
        Ok::<Option<()>, MonitoredSessionWriterError>(Some(()))
    };
    let slow = async move {
        release_rx.await.unwrap();
        Ok::<Option<()>, MonitoredSessionWriterError>(Some(()))
    };

    let running = tokio::spawn(confirm_both(fast, slow, shutdown, left_stop, right_stop));
    fast_done_rx.await.unwrap();
    tokio::task::yield_now().await;
    assert!(!running.is_finished(), "confirmed side must wait for its sibling");
    release_tx.send(()).unwrap();
    assert!(matches!(running.await.unwrap(), Ok(Some(()))));
}

#[tokio::test]
async fn failure_cancels_a_blocked_sibling() {
    let shutdown = CancellationToken::new();
    let left_stop = shutdown.child_token();
    let right_stop = shutdown.child_token();
    let blocked_stop = right_stop.clone();
    let (started_tx, started_rx) = oneshot::channel::<()>();

    let failing = async move {
        started_rx.await.unwrap();
        Err(MonitoredSessionWriterError::Attach)
    };
    let blocked = async move {
        let _ = started_tx.send(());
        blocked_stop.cancelled().await;
        Ok::<Option<()>, MonitoredSessionWriterError>(None)
    };

    let outcome = confirm_both(failing, blocked, shutdown, left_stop, right_stop).await;
    assert!(matches!(outcome, Err(MonitoredSessionWriterError::Attach)));
}

#[tokio::test]
async fn one_confirmed_side_does_not_succeed_without_its_sibling() {
    let shutdown = CancellationToken::new();
    let left_stop = shutdown.child_token();
    let right_stop = shutdown.child_token();

    let confirmed = async { Ok::<Option<()>, MonitoredSessionWriterError>(Some(())) };
    let cancelled = async { Ok::<Option<()>, MonitoredSessionWriterError>(None) };

    let outcome = confirm_both(confirmed, cancelled, shutdown, left_stop, right_stop).await;
    assert!(matches!(outcome, Ok(None)));
}

#[tokio::test]
async fn cancellation_stops_both_sides_without_confirming() {
    let shutdown = CancellationToken::new();
    let left_stop = shutdown.child_token();
    let right_stop = shutdown.child_token();
    let left_watch = left_stop.clone();
    let right_watch = right_stop.clone();

    let left = async move {
        left_watch.cancelled().await;
        Ok::<Option<()>, MonitoredSessionWriterError>(None)
    };
    let right = async move {
        right_watch.cancelled().await;
        Ok::<Option<()>, MonitoredSessionWriterError>(None)
    };

    let running = tokio::spawn({
        let shutdown = shutdown.clone();
        async move { confirm_both(left, right, shutdown, left_stop, right_stop).await }
    });
    shutdown.cancel();
    assert!(matches!(running.await.unwrap(), Ok(None)));
}
