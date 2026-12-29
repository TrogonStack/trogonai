//! Deterministic ordering checks for [`super::TeamBinding::supervise`] and
//! [`super::OwnedPeerLaunch`] provenance checks.

use std::future;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequesterConfig, PeerTenant,
};
use trogon_team_nats::TrustedTeamSessionRuntime;

use super::{OwnedPeerLaunch, TeamBinding, TeamBindingError};

fn broker() -> trogon_team_nats::VerifiedBrokerAccount {
    trogon_team_nats::VerifiedBrokerAccount::from_verified("fixture-account").unwrap()
}

fn mapping(caller: &str) -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        tenant_id: "demo".into(),
        team_id: "checkout".into(),
        installation_id: "installation".into(),
        native_session_id: "session".into(),
        caller_id: caller.into(),
        collaboration_ref: "checkout".into(),
    }
}

fn peer(caller: &str) -> PeerRequesterConfig {
    peer_for("demo", caller)
}

fn peer_for(tenant: &str, caller: &str) -> PeerRequesterConfig {
    PeerRequesterConfig::new(
        PeerAccount::TenantAccount {
            tenant: PeerTenant::new(tenant).unwrap(),
        },
        PeerCaller::new(caller).unwrap(),
        PeerConnectionId::new("conn").unwrap(),
        PeerRequestTimeout::new(Duration::from_secs(1)).unwrap(),
    )
}

#[test]
fn owned_peer_launch_requires_matching_tenant_caller() {
    assert!(OwnedPeerLaunch::new(broker(), mapping("quinn"), peer("quinn"), u64::MAX).is_ok());
    assert!(matches!(
        OwnedPeerLaunch::new(broker(), mapping("quinn"), peer("remy"), u64::MAX),
        Err(TeamBindingError::Assignment)
    ));
    assert!(matches!(
        OwnedPeerLaunch::new(broker(), mapping("quinn"), peer_for("other", "quinn"), u64::MAX),
        Err(TeamBindingError::Assignment)
    ));
    let mut empty = mapping("quinn");
    empty.caller_id.clear();
    assert!(matches!(
        OwnedPeerLaunch::new(broker(), empty, peer("quinn"), u64::MAX),
        Err(TeamBindingError::Assignment)
    ));
}

#[test]
fn owned_peer_launch_refuses_fixture_peer_accounts() {
    let fixture = PeerRequesterConfig::new(
        PeerAccount::SharedFixture {
            tenant: PeerTenant::new("demo").unwrap(),
        },
        PeerCaller::new("quinn").unwrap(),
        PeerConnectionId::new("conn").unwrap(),
        PeerRequestTimeout::new(Duration::from_secs(1)).unwrap(),
    );
    assert!(matches!(
        OwnedPeerLaunch::new(broker(), mapping("quinn"), fixture, u64::MAX),
        Err(TeamBindingError::Assignment)
    ));
}

fn binding(
    ended: CancellationToken,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<(), TeamBindingError>>,
) -> TeamBinding {
    TeamBinding {
        stop: stop.drop_guard(),
        ended,
        task,
    }
}

#[tokio::test]
async fn supervise_drops_pending_worker_while_teardown_is_blocked() {
    let ended = CancellationToken::new();
    let (release_teardown, blocked) = oneshot::channel::<()>();
    let dropped = CancellationToken::new();
    let task = tokio::spawn(async move {
        blocked.await.unwrap();
        Err(TeamBindingError::Assignment)
    });
    let supervised = binding(ended.clone(), CancellationToken::new(), task).supervise(async {
        let _hold = dropped.clone().drop_guard();
        future::pending::<()>().await;
    });
    tokio::pin!(supervised);
    assert!(futures_util::poll!(&mut supervised).is_pending());
    assert!(!dropped.is_cancelled());
    ended.cancel();
    assert!(futures_util::poll!(&mut supervised).is_pending());
    assert!(dropped.is_cancelled(), "worker must drop before teardown finishes");

    release_teardown.send(()).unwrap();
    let closed = supervised.await;
    assert!(matches!(closed, Err(TeamBindingError::Assignment)));
}

#[tokio::test]
async fn supervise_ended_and_ready_worker_never_polls_worker() {
    let ended = CancellationToken::new();
    ended.cancel();
    let closed = binding(ended, CancellationToken::new(), tokio::spawn(async { Ok(()) }))
        .supervise(async { panic!("worker polled after withdrawal") })
        .await;
    assert!(matches!(closed, Err(TeamBindingError::Assignment)));
}

#[tokio::test]
async fn supervise_teardown_error_dominates_worker_success() {
    let ended = CancellationToken::new();
    let stop = CancellationToken::new();
    let owner = stop.clone();
    let task = tokio::spawn(async move {
        owner.cancelled().await;
        Err(TeamBindingError::Teardown)
    });
    let closed = binding(ended, stop, task).supervise(async { "worker-ok" }).await;
    assert!(matches!(closed, Err(TeamBindingError::Teardown)));
}

#[tokio::test]
async fn supervise_owner_panic_maps_to_teardown() {
    let ended = CancellationToken::new();
    let task = tokio::spawn(async {
        panic!("owner task failed");
    });
    let closed = binding(ended, CancellationToken::new(), task)
        .supervise(future::pending::<()>())
        .await;
    assert!(matches!(closed, Err(TeamBindingError::Teardown)));
}
