//! Exercise the signed Session endpoint and restricted Peer as one lifetime.

use std::{future, sync::Arc, time::Duration};

use futures_util::StreamExt;
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use tokio::sync::oneshot;
use trogon_peer_nats::PeerRpcClientError;
use trogon_team_nats::VerifiedBrokerAccount;
use trogon_team_service::TeamServiceError;
use trogonai_proto::model_access::provider_management::v1alpha1::RunSessionTurnResponse;

use super::super::super::{
    Check, Endpoint, OwnedPeerLaunch, ResolvedModelRoute, TeamBindingError, measured_guest, run_managed_session,
};
use super::super::{
    ManagedSession, Routes,
    grants::{self, harness::turn},
    ready_owner_tests::{assignment_key, bucket, tombstoned},
    team_membership,
    team_publication::binding_key,
};
use super::{Broker, Host, attach_reviewer, mapping};
use crate::provider_connection::{
    session_rpc::{SessionPeerError, SessionWorker},
    settings_rpc::SettingsError,
    transport::tests::custody_tests::SessionCustody,
};

#[derive(Clone, Copy)]
pub(in super::super::super) enum JoinedRpc {
    FailedStartup,
    Shutdown,
    Completion,
    Withdrawn,
}

// An empty turn is rejected before provider dispatch. Distinguish the live
// Session's invalid-argument response from broker-confirmed unsubscription.
async fn probe(client: &async_nats::Client, tenant: &str, person: &str) -> async_nats::Message {
    let subject = format!("{tenant}.model_access.v1.{person}.ProviderSessionService.RunSessionTurn");
    let inbox = format!("_INBOX.{tenant}.{person}.connection.{}", uuid::Uuid::new_v4().simple());
    let mut replies = client.subscribe(inbox.clone()).await.unwrap();
    client
        .publish_with_reply(subject, inbox, Default::default())
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), replies.next())
        .await
        .unwrap()
        .unwrap()
}

async fn check(case: JoinedRpc) {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        Some(measured_guest()),
        Endpoint::OpenAi,
        Check::ReadyPairJoinedRpc(&broker, case),
    ))
    .await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_fails_closed_before_ownership_over_tls() {
    check(JoinedRpc::FailedStartup).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_shutdown_retires_both_over_tls() {
    check(JoinedRpc::Shutdown).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_worker_completion_stops_rpc_over_tls() {
    check(JoinedRpc::Completion).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_withdrawal_drops_worker_over_tls() {
    check(JoinedRpc::Withdrawn).await;
}

impl ManagedSession {
    pub(in super::super::super) async fn check_ready_pair_joined_rpc(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        route: ResolvedModelRoute,
        broker: &Broker,
        case: JoinedRpc,
    ) {
        let js = &self.js;
        let guest = self.guest.as_ref().expect("joined RPC requires the measured guest");
        let author = self.verify(routes).await.unwrap();
        let (mut reviewer, review_routes) = Self::start_named(
            js,
            &routes.tenant,
            &author.identity().project_id().value,
            route,
            routes.stores.history.clone(),
            ("review-session", "review-agent"),
            Some(guest.clone()),
        )
        .await;
        let review_routes = Arc::new(review_routes);
        reviewer.mark_ready(&review_routes).await;
        let review_ready = reviewer.verify(&review_routes).await.unwrap();
        let sessions = js.create_key_value(bucket("TEAM_SESSIONS")).await.unwrap();
        let assignments = js.create_key_value(bucket("TEAM_SESSION_ASSIGNMENTS")).await.unwrap();
        let (access, _) = team_membership::paired_team_access(js, author.identity(), review_ready.identity()).await;
        let (_lead_grant, lead_policy) = grants::approve(self, routes, model);
        let (review_grant, review_policy) = grants::approve(&reviewer, &review_routes, model);
        let remy = mapping("remy");
        let session_key = binding_key(&remy);
        let inventory_key = assignment_key(
            routes.tenant.as_str(),
            reviewer.history.key.namespace().as_str(),
            reviewer.history.key.session_id(),
            &review_ready.launch().attempt,
        );
        let host = turn::turn_host(&reviewer, &review_routes, &review_policy, custody).await;
        let (attached, runtime) = turn::storage(&reviewer)
            .attach(
                review_routes.launches.clone(),
                reviewer.history.admission.clone(),
                reviewer.history.codec.clone(),
            )
            .await
            .unwrap();
        let worker = || SessionWorker {
            routes: attached.clone(),
            runtime: runtime.clone(),
            access: Arc::new(review_policy.clone()),
            host: host.clone(),
            guest: turn::bound_guest(guest),
        };
        let launch = |account: &str| {
            OwnedPeerLaunch::new(
                VerifiedBrokerAccount::from_verified(account).unwrap(),
                remy.clone(),
                broker.requester("remy"),
                u64::MAX,
            )
            .unwrap()
        };
        let owner = broker.owner_config();
        let worker_client = broker.worker_client("remy").await;
        let client = js.client();
        let person = reviewer.history.caller.to_string();
        let endpoint = || probe(&client, routes.tenant.as_str(), &person);
        match case {
            JoinedRpc::FailedStartup => {
                let mut anonymous = owner.clone();
                anonymous.auth = trogon_nats::NatsAuth::None;
                let forbidden = |_| -> future::Pending<()> { panic!("worker constructed before admission") };
                let cancelled = worker()
                    .run_with_owned_peer(
                        &anonymous,
                        js,
                        launch(routes.tenant.as_str()),
                        worker_client.clone(),
                        forbidden,
                        future::ready(()),
                    )
                    .await;
                assert_eq!(cancelled.unwrap(), None);
                let refused = worker()
                    .run_with_owned_peer(
                        &anonymous,
                        js,
                        launch(routes.tenant.as_str()),
                        worker_client.clone(),
                        forbidden,
                        future::pending(),
                    )
                    .await;
                assert!(matches!(refused, Err(SessionPeerError::Rpc(SettingsError::Connection))));
                let outcome = worker()
                    .run_with_owned_peer(
                        &owner,
                        js,
                        launch("another-account"),
                        worker_client,
                        forbidden,
                        future::pending(),
                    )
                    .await;
                assert!(
                    matches!(outcome, Err(SessionPeerError::Peer(TeamBindingError::Assignment))),
                    "{outcome:?}"
                );
                assert!(sessions.entry(&session_key).await.unwrap().is_none());
                assert!(assignments.entry(&inventory_key).await.unwrap().is_none());
                assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
            }
            JoinedRpc::Shutdown | JoinedRpc::Completion | JoinedRpc::Withdrawn => {
                let lead = routes
                    .own_team_session(
                        self.history.runtime.clone(),
                        &lead_policy,
                        js,
                        mapping("quinn"),
                        u64::MAX,
                    )
                    .await
                    .unwrap();
                let sender = access.resolve("quinn").await.unwrap();
                let team_host = Host::start(broker.host(), js, &sender.project_id).await.unwrap();
                let (enrolled, started) = oneshot::channel();
                let (stop, shutdown) = oneshot::channel();
                let (finish, finished) = oneshot::channel();
                let joined = worker().run_with_owned_peer(
                    &owner,
                    js,
                    launch(routes.tenant.as_str()),
                    worker_client,
                    |rpc| async move {
                        let (request, prepare) = attach_reviewer(&rpc, "joined-rpc").await.unwrap();
                        assert!(enrolled.send((rpc, request, prepare)).is_ok());
                        finished.await.unwrap()
                    },
                    async move {
                        let _ = shutdown.await;
                    },
                );
                let lead_worker = async {
                    tokio::pin!(joined);
                    let (rpc, request, prepare) = tokio::select! {
                        result = &mut joined => panic!("joined runtime stopped before enrollment: {result:?}"),
                        result = started => result.unwrap(),
                    };
                    assert_eq!(access.resolve("remy").await.unwrap().native_session_id, "session-remy");
                    assert!(!rpc.prepare_batch(&prepare).await.unwrap().batch.is_set());
                    let active = endpoint().await;
                    let response = decode_reply::<RunSessionTurnResponse>(
                        active.headers.as_ref(),
                        &active.payload,
                        ContentType::Protobuf,
                    );
                    assert!(matches!(response, Err(ReplyError::Service(fault)) if fault.status().code == 3));
                    match case {
                        JoinedRpc::Shutdown => stop.send(()).unwrap(),
                        JoinedRpc::Completion => finish.send(42).unwrap(),
                        JoinedRpc::Withdrawn => {
                            review_grant.send_replace(false);
                        }
                        JoinedRpc::FailedStartup => unreachable!(),
                    }
                    let closed = joined.await;
                    match case {
                        JoinedRpc::Shutdown => assert_eq!(closed.unwrap(), None),
                        JoinedRpc::Completion => assert_eq!(closed.unwrap(), Some(42)),
                        JoinedRpc::Withdrawn => assert!(matches!(
                            closed,
                            Err(SessionPeerError::Peer(TeamBindingError::Assignment))
                        )),
                        JoinedRpc::FailedStartup => unreachable!(),
                    }
                    assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
                    assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
                    assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
                    let denied = |error| {
                        matches!(
                            error,
                            PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
                                if fault.status().code == 7
                        )
                    };
                    assert!(rpc.prepare_batch(&prepare).await.is_err_and(denied));
                    assert!(rpc.enroll(&request).await.is_err_and(denied));

                    team_host.stop().await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(60), lead.supervise(Box::pin(lead_worker)))
                    .await
                    .expect("lead ownership must release after joined shutdown")
                    .unwrap();
                assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
            }
        }
        assert_eq!(endpoint().await.status, Some(async_nats::StatusCode::NO_RESPONDERS));
    }
}
