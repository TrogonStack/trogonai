//! Exercise the signed Session endpoint and restricted Peer as one lifetime.

mod assigned;
mod roundtrip_tests;

use std::{future, num::NonZeroU32, sync::Arc, time::Duration};

use agent_client_protocol::v1::schema::{ContentBlock, PromptRequest};
use futures_util::StreamExt;
use grpc_nats_micro::{ContentType, ReplyError, status_codec::decode_reply};
use tokio::sync::oneshot;
use trogon_peer_nats::PeerRpcClientError;
use trogon_session_store::{SessionAdmission, SessionAdmissionLease};
use trogon_team_nats::{ReadyAttemptPin, TeamSessionAssignmentPublisher, VerifiedBrokerAccount};
use trogon_team_rpc::{ExpectedAssignment, ReviewPromptStrategy, TrustedPeerRunError, run_enrolled_attached};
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
use super::guest_handoff::{self, PinnedSessionTurn, Upstream};
use super::{Broker, Host, attach_reviewer, mapping, peer};
use crate::provider_connection::{
    session_rpc::{
        OwnedSessionAssignment, PreissuedAssignment, PreissuedSessionReview, PreissuedSessionReviewError,
        SessionPeerError, SessionWorker,
    },
    settings_rpc::SettingsError,
    transport::tests::custody_tests::SessionCustody,
};

#[derive(Clone, Copy)]
pub(in super::super::super) enum JoinedRpc {
    FailedStartup,
    Shutdown,
    Completion,
    Withdrawn,
    BrokerStall,
    Handoff,
    SignedReview,
    GuestReview,
    AssignedReview,
    AssignedBoth,
    AssignedBothAutonomous,
    ManagedAssignedBoth,
    ManagedRegistryPair,
    ManagedAssignedBothAutonomous,
    ManagedAssignedDecline,
    ManagedAssignedExpired,
    ManagedAssignedWithdrawn,
    ManagedOwnedBoth,
    ManagedOwnedBothAutonomous,
    LostSenderResponse,
    ManagedLostSenderResponse,
    LostSenderWorker,
    LostSenderWorkerHostReplace,
    ManagedLostSenderWorkerHostReplace,
    ManagedOwnedLostSenderWorkerHostReplace,
    OwnedBoth,
    OwnedBothAutonomous,
    AssignedReviewWithdrawn,
    AssignedDecline,
    OwnedGuestReview,
    OwnedDecline,
    DeclineReview,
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

impl JoinedRpc {
    fn is_owned(self) -> bool {
        matches!(
            self,
            JoinedRpc::OwnedBoth
                | JoinedRpc::OwnedBothAutonomous
                | JoinedRpc::ManagedOwnedBoth
                | JoinedRpc::ManagedOwnedBothAutonomous
                | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
        )
    }

    fn is_signed(self) -> bool {
        matches!(
            self,
            JoinedRpc::AssignedBoth
                | JoinedRpc::ManagedAssignedBoth
                | JoinedRpc::ManagedRegistryPair
                | JoinedRpc::ManagedAssignedDecline
                | JoinedRpc::ManagedAssignedExpired
                | JoinedRpc::ManagedAssignedWithdrawn
                | JoinedRpc::ManagedOwnedBoth
                | JoinedRpc::OwnedBoth
                | JoinedRpc::LostSenderWorkerHostReplace
                | JoinedRpc::ManagedLostSenderWorkerHostReplace
                | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
        )
    }

    fn loses_worker(self) -> bool {
        matches!(
            self,
            JoinedRpc::LostSenderWorker
                | JoinedRpc::LostSenderWorkerHostReplace
                | JoinedRpc::ManagedLostSenderWorkerHostReplace
                | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
        )
    }

    fn is_managed(self) -> bool {
        matches!(
            self,
            JoinedRpc::ManagedLostSenderResponse
                | JoinedRpc::ManagedAssignedBoth
                | JoinedRpc::ManagedRegistryPair
                | JoinedRpc::ManagedAssignedBothAutonomous
                | JoinedRpc::ManagedAssignedDecline
                | JoinedRpc::ManagedAssignedExpired
                | JoinedRpc::ManagedAssignedWithdrawn
                | JoinedRpc::ManagedOwnedBoth
                | JoinedRpc::ManagedOwnedBothAutonomous
                | JoinedRpc::ManagedLostSenderWorkerHostReplace
                | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
        )
    }
}

async fn check(case: JoinedRpc) {
    let mut broker = Broker::with_review_input(matches!(
        case,
        JoinedRpc::SignedReview
            | JoinedRpc::GuestReview
            | JoinedRpc::AssignedReview
            | JoinedRpc::AssignedBoth
            | JoinedRpc::ManagedAssignedBoth
            | JoinedRpc::ManagedRegistryPair
            | JoinedRpc::ManagedAssignedDecline
            | JoinedRpc::ManagedAssignedExpired
            | JoinedRpc::ManagedAssignedWithdrawn
            | JoinedRpc::ManagedOwnedBoth
            | JoinedRpc::OwnedBoth
            | JoinedRpc::LostSenderWorkerHostReplace
            | JoinedRpc::ManagedLostSenderWorkerHostReplace
            | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
            | JoinedRpc::AssignedReviewWithdrawn
            | JoinedRpc::AssignedDecline
            | JoinedRpc::OwnedGuestReview
            | JoinedRpc::OwnedDecline
            | JoinedRpc::DeclineReview
    ))
    .await;
    if case.is_managed() {
        let tenant = crate::provider_connection::validation::session::TenantAccount::parse(&broker.account_id).unwrap();
        broker.leases = Some(Box::pin(super::lease_fixture::LeaseFixture::start(&tenant)).await);
    }
    Box::pin(run_managed_session(
        Some(measured_guest()),
        Endpoint::OpenAi,
        Check::ReadyPairJoinedRpc(&broker, case),
    ))
    .await;
    if let Some(leases) = broker.leases {
        leases.stop().await;
    }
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

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_delivers_enrolled_handoff_over_tls() {
    check(JoinedRpc::Handoff).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_applies_signed_review_after_replacement_over_tls() {
    check(JoinedRpc::SignedReview).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_signed_decline_returns_without_prompting_over_tls() {
    check(JoinedRpc::DeclineReview).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_review_through_measured_guest_over_tls() {
    check(JoinedRpc::GuestReview).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_review_through_owned_session_turn_over_tls() {
    check(JoinedRpc::OwnedGuestReview).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_owned_decline_does_not_invoke_session_over_tls() {
    check(JoinedRpc::OwnedDecline).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_broker_stall_drops_worker_before_cleanup_over_tls() {
    check(JoinedRpc::BrokerStall).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_discovers_assigned_reviewer_over_tls() {
    check(JoinedRpc::AssignedReview).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_assigned_review_withdrawal_during_pending_over_tls() {
    check(JoinedRpc::AssignedReviewWithdrawn).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the measured guest and packaged Team host"]
async fn ready_pair_joined_rpc_assigned_review_decline_over_tls() {
    check(JoinedRpc::AssignedDecline).await;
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
            ("review-session", "review-agent", Some(broker)),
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
            JoinedRpc::AssignedBoth
            | JoinedRpc::AssignedBothAutonomous
            | JoinedRpc::ManagedAssignedBoth
            | JoinedRpc::ManagedRegistryPair
            | JoinedRpc::ManagedAssignedBothAutonomous
            | JoinedRpc::ManagedAssignedDecline
            | JoinedRpc::ManagedAssignedExpired
            | JoinedRpc::ManagedAssignedWithdrawn
            | JoinedRpc::ManagedOwnedBoth
            | JoinedRpc::ManagedOwnedBothAutonomous
            | JoinedRpc::LostSenderResponse
            | JoinedRpc::ManagedLostSenderResponse
            | JoinedRpc::LostSenderWorker
            | JoinedRpc::LostSenderWorkerHostReplace
            | JoinedRpc::ManagedLostSenderWorkerHostReplace
            | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
            | JoinedRpc::OwnedBoth
            | JoinedRpc::OwnedBothAutonomous => {
                self.roundtrip(routes, (&reviewer, &review_routes), broker, custody, model, case)
                    .await;
                for caller in ["quinn", "remy"] {
                    assert!(tombstoned(
                        sessions.entry(&binding_key(&mapping(caller))).await.unwrap()
                    ));
                    assert_eq!(access.resolve(caller).await, Err(TeamServiceError::Denied));
                }
            }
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
                let review = |launch: OwnedPeerLaunch| {
                    launch.into_review_run(
                        "checkout_reviewer",
                        NonZeroU32::MIN,
                        worker_client.clone(),
                        &author,
                        ReviewPromptStrategy::BeforePrompt,
                    )
                };
                assert!(matches!(
                    review(launch("another-account")),
                    Err(TrustedPeerRunError::Assignment)
                ));
                // The author shares the broker account and project with the
                // reviewer, but its Ready attempt cannot authorize this launch.
                let (wrong, _) = review(launch(routes.tenant.as_str())).unwrap();
                let refused = worker()
                    .supervise_owned_peer(js, wrong, worker_client.clone(), forbidden)
                    .await;
                assert!(matches!(refused, Err(TeamBindingError::Assignment)));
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
            JoinedRpc::Shutdown | JoinedRpc::Completion | JoinedRpc::Withdrawn | JoinedRpc::BrokerStall => {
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
                let (mut finish, finished) = oneshot::channel();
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
                    let closed = match case {
                        JoinedRpc::BrokerStall => {
                            // Wait for both independent registry monitors as well
                            // as the running callback before resuming the broker.
                            let lead_source = self
                                .history
                                .admission
                                .authorize_source(&self.history.caller, &self.history.key)
                                .await
                                .unwrap();
                            let review_source = reviewer
                                .history
                                .admission
                                .authorize_source(&reviewer.history.caller, &reviewer.history.key)
                                .await
                                .unwrap();
                            let stall = broker.server.stall_until(Duration::from_secs(25), async {
                                tokio::join!(finish.closed(), lead_source.withdrawn(), review_source.withdrawn());
                            });
                            let ((), closed) = tokio::join!(stall, &mut joined);
                            assert!(lead_source.require_live().is_err());
                            assert!(review_source.require_live().is_err());
                            closed
                        }
                        _ => {
                            match case {
                                JoinedRpc::Shutdown => stop.send(()).unwrap(),
                                JoinedRpc::Completion => finish.send(42).unwrap(),
                                JoinedRpc::Withdrawn => {
                                    review_grant.send_replace(false);
                                }
                                _ => unreachable!(),
                            }
                            joined.await
                        }
                    };
                    match case {
                        JoinedRpc::Shutdown => assert_eq!(closed.unwrap(), None),
                        JoinedRpc::Completion => assert_eq!(closed.unwrap(), Some(42)),
                        JoinedRpc::BrokerStall => assert!(
                            matches!(
                                closed,
                                Err(SessionPeerError::Peer(
                                    TeamBindingError::Ready(_) | TeamBindingError::Assignment
                                ))
                            ),
                            "{closed:?}"
                        ),
                        JoinedRpc::Withdrawn => assert!(matches!(
                            closed,
                            Err(SessionPeerError::Peer(TeamBindingError::Assignment))
                        )),
                        _ => unreachable!(),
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
                if matches!(case, JoinedRpc::BrokerStall) {
                    // Both monitors share the broker. Lead withdrawal must not
                    // cancel the assertions or the future that resumes the broker.
                    tokio::time::timeout(Duration::from_secs(70), Box::pin(lead_worker))
                        .await
                        .unwrap();
                    let _ = lead.stop().await;
                } else {
                    tokio::time::timeout(Duration::from_secs(60), lead.supervise(Box::pin(lead_worker)))
                        .await
                        .expect("lead ownership must release after joined shutdown")
                        .unwrap();
                }
                assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
            }
            JoinedRpc::AssignedReview | JoinedRpc::AssignedReviewWithdrawn | JoinedRpc::AssignedDecline => {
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
                let reviewer_id = &review_ready.identity().agent_revision().agent_id;
                team_host.grant_review(js, reviewer_id).await.unwrap();
                let mut replacement = broker.host();
                replacement.arg("--session-input");
                let team_host = team_host.replace(replacement).await.unwrap();

                let account = VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap();
                let attempt = review_ready.launch();
                let pin = ReadyAttemptPin::new(&attempt.attempt, attempt.start_digest).unwrap();
                let issuer = TeamSessionAssignmentPublisher::open(js).await.unwrap();
                let revision = turn::revision(&review_routes, &review_ready).await;
                let turn_id = uuid::Uuid::new_v4();
                let pinned = PinnedSessionTurn {
                    expected: reviewer.expected_turn.clone(),
                    key: reviewer.history.key.clone(),
                    tenant: routes.tenant.to_string(),
                    person: person.clone(),
                    project: review_ready.identity().project_id().value.clone(),
                    connection: review_ready.identity().primary().route.connection_id.value.clone(),
                    revision: revision.as_u64(),
                };
                let row = super::super::provider_wire::ProviderWire::for_driver(&review_policy.driver);
                let provider = Upstream::install(&attached, row).await.unwrap();
                let observer = broker.service().await;
                let mut prompts = observe_prompts(&observer).await;
                let task = peer::assignment_text().await.unwrap();
                let responder = broker.agent_client("remy").await;
                let config = |caller: &str| PreissuedSessionReview {
                    broker: account.clone(),
                    peer: broker.requester(caller),
                    client: worker_client.clone(),
                    responder: responder.clone(),
                    acp_prefix: "checkout_reviewer".into(),
                    revision,
                    turn_id,
                };
                let refuse_owner = async |review, expires_at_ms| {
                    let inventory = OwnedSessionAssignment {
                        runtime: remy.clone(),
                        expires_at_ms,
                    };
                    let sender = ExpectedAssignment::for_session(&mapping("quinn")).unwrap();
                    let result = worker()
                        .run_owned_session_assignment_once(
                            &owner,
                            js,
                            review,
                            inventory,
                            PreissuedAssignment::SignedReview(sender),
                            future::pending(),
                        )
                        .await;
                    assert!(
                        matches!(
                            result,
                            Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                TeamBindingError::Assignment
                            )))
                        ),
                        "{result:?}"
                    );
                    assert!(sessions.entry(&session_key).await.unwrap().is_none());
                };
                if matches!(case, JoinedRpc::AssignedReview) {
                    refuse_owner(config("remy"), 0).await;
                    refuse_owner(config("remy"), 1).await;
                    refuse_owner(config("quinn"), u64::MAX).await;
                    let mut foreign = config("remy");
                    foreign.broker = VerifiedBrokerAccount::from_verified("another-account").unwrap();
                    refuse_owner(foreign, u64::MAX).await;
                    assert!(assignments.entry(&inventory_key).await.unwrap().is_none());
                }
                let inventory_revision = issuer
                    .create(review_ready.identity(), &account, &pin, &remy, u64::MAX)
                    .await
                    .unwrap();
                // Exclusive issuance cannot adopt or retire the live issuer's
                // record. The original preissued worker must still claim it.
                if matches!(case, JoinedRpc::AssignedReview) {
                    refuse_owner(config("remy"), u64::MAX).await;
                    let retained = assignments.entry(&inventory_key).await.unwrap().unwrap();
                    assert_eq!(retained.revision, inventory_revision);
                }
                // A single publisher must not attest both execution and model access.
                let mut shared = worker();
                Arc::make_mut(&mut shared.access).live = review_routes.launches.live.clone();
                assert!(matches!(
                    shared
                        .run_preissued_session_review_once(&owner, js, config("remy"), future::pending())
                        .await,
                    Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                        TeamBindingError::Ready(_)
                    )))
                ));
                // A different caller on the same account cannot spend this
                // assignment. Neither refusal nor shutdown may publish a binding.
                assert!(matches!(
                    worker()
                        .run_preissued_session_review_once(&owner, js, config("quinn"), future::pending())
                        .await,
                    Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                        TeamBindingError::Assignment
                    )))
                ));
                assert_eq!(
                    worker()
                        .run_preissued_session_review_once(&owner, js, config("remy"), future::ready(()))
                        .await
                        .unwrap(),
                    None
                );
                assert!(sessions.entry(&session_key).await.unwrap().is_none());
                assert_eq!(endpoint().await.status, Some(async_nats::StatusCode::NO_RESPONDERS));
                let review = worker().run_preissued_session_review_once(&owner, js, config("remy"), future::pending());
                let withdrawn = matches!(case, JoinedRpc::AssignedReviewWithdrawn);
                let operate = async {
                    let (id, reviewer_peer) = assigned::send_for_review(broker, &team_host, reviewer_id, &task)
                        .await
                        .unwrap();
                    let decline = matches!(case, JoinedRpc::AssignedDecline);
                    let pending = team_host
                        .pending_answer(&id, if decline { "decline" } else { "security" })
                        .await
                        .unwrap();
                    // The signed input is open. Even an authenticated relay cannot
                    // spend the owner's turn before the human decision.
                    let (_, active) = guest_handoff::request_turn(
                        &broker.relay().await,
                        &pinned,
                        uuid::Uuid::new_v4(),
                        "direct turn",
                    )
                    .await
                    .unwrap();
                    let response = decode_reply::<RunSessionTurnResponse>(
                        active.headers.as_ref(),
                        &active.payload,
                        ContentType::Protobuf,
                    );
                    assert!(matches!(response, Err(ReplyError::Service(fault)) if fault.status().code == 8));
                    if withdrawn {
                        issuer
                            .revoke(review_ready.identity(), &account, &pin, &remy, inventory_revision)
                            .await
                            .unwrap();
                        assert!(*review_grant.borrow());
                        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
                        team_host.reject_withdrawn_answer(pending).await.unwrap();
                        return;
                    }
                    team_host.submit_answer(pending).await.unwrap();
                    let reply = if decline {
                        "No review ran because the signed review choice was declined or expired.".to_owned()
                    } else {
                        let prompt = check_review_prompt(&mut prompts, true).await;
                        ensure_assigned_prompt(&prompt, &task).unwrap();
                        provider.answer(turn_id, &pinned, custody, &prompt).await.unwrap()
                    };
                    tokio::time::timeout(Duration::from_secs(60), observe_unread_reply(&team_host, &id))
                        .await
                        .unwrap()
                        .unwrap();
                    assigned::receive_reply(broker, &team_host, &reviewer_peer, &id, reply)
                        .await
                        .unwrap();
                };
                let both = async {
                    let check_review = async {
                        let result = review.await;
                        if withdrawn {
                            // The host may deny detach on the next input poll before
                            // the supervisor observes the withdrawn inventory.
                            assert!(
                                matches!(
                                    result,
                                    Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                        TeamBindingError::Assignment
                                    )) | PreissuedSessionReviewError::Review(TrustedPeerRunError::Detach))
                                ),
                                "{result:?}"
                            );
                        } else {
                            assert_eq!(result.unwrap(), Some(()));
                        }
                    };
                    tokio::join!(Box::pin(check_review), Box::pin(operate));
                };
                tokio::time::timeout(Duration::from_secs(300), lead.supervise(Box::pin(both)))
                    .await
                    .unwrap()
                    .unwrap();
                assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
                assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
                if !matches!(case, JoinedRpc::AssignedReview) {
                    let prefix = acp_nats::AcpPrefix::new("checkout_reviewer").unwrap();
                    let name = acp_nats::nats::AcpStream::Commands.stream_name(&prefix);
                    let mut stream = js.get_stream(name).await.unwrap();
                    assert_eq!(stream.info().await.unwrap().state.last_sequence, 0);
                    assert!(reviewer.expected_turn.get().is_none());
                }
                assert!(team_host.activity().await.unwrap().entries.is_empty());
                if !withdrawn {
                    assert_eq!(
                        issuer
                            .read_nonexclusive(review_ready.identity(), &account, &pin)
                            .await
                            .unwrap()
                            .revision(),
                        inventory_revision
                    );
                    issuer
                        .revoke(review_ready.identity(), &account, &pin, &remy, inventory_revision)
                        .await
                        .unwrap();
                }
                assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
                assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
                team_host.stop().await.unwrap();
            }
            JoinedRpc::Handoff
            | JoinedRpc::SignedReview
            | JoinedRpc::GuestReview
            | JoinedRpc::OwnedGuestReview
            | JoinedRpc::OwnedDecline
            | JoinedRpc::DeclineReview => {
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
                let review = matches!(
                    case,
                    JoinedRpc::SignedReview
                        | JoinedRpc::GuestReview
                        | JoinedRpc::OwnedGuestReview
                        | JoinedRpc::OwnedDecline
                        | JoinedRpc::DeclineReview
                );
                let acp = worker_client.clone();
                let direct = matches!(case, JoinedRpc::OwnedGuestReview | JoinedRpc::OwnedDecline);
                let (owned, issued) = if direct {
                    let account = VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap();
                    let attempt = review_ready.launch();
                    let pin = ReadyAttemptPin::new(&attempt.attempt, attempt.start_digest).unwrap();
                    let issuer = TeamSessionAssignmentPublisher::open(js).await.unwrap();
                    let revision = issuer
                        .create(review_ready.identity(), &account, &pin, &remy, u64::MAX)
                        .await
                        .unwrap();
                    let claim =
                        OwnedPeerLaunch::from_preissued(&review_ready, account.clone(), js, broker.requester("remy"))
                            .await
                            .unwrap();
                    (claim, Some((issuer, account, pin, revision)))
                } else {
                    (launch(routes.tenant.as_str()), None)
                };
                let (owned, run) = if review {
                    owned
                        .into_review_run(
                            "checkout_reviewer",
                            NonZeroU32::MIN,
                            worker_client.clone(),
                            &review_ready,
                            ReviewPromptStrategy::BeforePrompt,
                        )
                        .unwrap()
                } else {
                    let run = owned.trusted_peer_run("checkout_reviewer", NonZeroU32::MIN).unwrap();
                    (owned, run)
                };
                let lead_worker = async {
                    // The operator and test agent keep their own connections.
                    // The worker gets only its restricted RPC and ACP clients.
                    let (admit, admitted) = oneshot::channel();
                    let (start, start_worker) = oneshot::channel();
                    let (completed, mut completion) = oneshot::channel();
                    let (release, released) = oneshot::channel();
                    let row = super::super::provider_wire::ProviderWire::for_driver(&review_policy.driver);
                    let responder = if direct {
                        Some(broker.agent_client("remy").await)
                    } else {
                        None
                    };
                    let (seal, sealed) = oneshot::channel();
                    let guest_routes = attached.clone();
                    let pinned = PinnedSessionTurn {
                        expected: reviewer.expected_turn.clone(),
                        key: reviewer.history.key.clone(),
                        tenant: routes.tenant.to_string(),
                        person: person.clone(),
                        project: review_ready.identity().project_id().value.clone(),
                        connection: review_ready.identity().primary().route.connection_id.value.clone(),
                        revision: turn::revision(&review_routes, &review_ready).await.as_u64(),
                    };
                    let guest_pin = pinned.clone();
                    let consume = |rpc, turn: Option<crate::provider_connection::session_rpc::OwnedSessionTurn>| async move {
                        admit.send(()).unwrap();
                        let task: String = start_worker.await.unwrap();
                        let result = if let Some(agent) = responder {
                            trogon_team_rpc::run_enrolled_once(&rpc, acp, agent, run, async move |prompt: String| {
                                assert!(matches!(case, JoinedRpc::OwnedGuestReview), "decline invoked guest");
                                ensure_assigned_prompt(&prompt, &task)?;
                                let reply = guest_handoff::serve_turn(
                                    guest_handoff::Endpoint::Owned(turn.unwrap()),
                                    &guest_routes,
                                    row,
                                    guest_pin,
                                    custody,
                                    prompt,
                                )
                                .await?;
                                seal.send(reply.clone())
                                    .map_err(|_| anyhow::anyhow!("observer closed"))?;
                                Ok(reply)
                            })
                            .await
                        } else {
                            run_enrolled_attached(&rpc, acp, run).await
                        };
                        completed.send(result).unwrap();
                        released.await.unwrap();
                    };
                    let joined = async {
                        if direct {
                            worker()
                                .run_with_owned_session_turn(
                                    &owner,
                                    js,
                                    owned,
                                    worker_client,
                                    |rpc, turn| consume(rpc, Some(turn)),
                                    future::pending(),
                                )
                                .await
                        } else {
                            worker()
                                .run_with_owned_peer(
                                    &owner,
                                    js,
                                    owned,
                                    worker_client,
                                    |rpc| consume(rpc, None),
                                    future::pending(),
                                )
                                .await
                        }
                    };
                    let operate = async {
                        admitted.await.unwrap();
                        let recipient = access.resolve("remy").await.unwrap();
                        assert_eq!(recipient.native_session_id, "session-remy");
                        let active = endpoint().await;
                        let response = decode_reply::<RunSessionTurnResponse>(
                            active.headers.as_ref(),
                            &active.payload,
                            ContentType::Protobuf,
                        );
                        let expected = if direct { 8 } else { 3 };
                        assert!(matches!(response, Err(ReplyError::Service(fault)) if fault.status().code == expected));
                        let (id, task) = super::paused_assignment(broker, &team_host).await.unwrap();
                        let mut replacement = broker.host();
                        if review {
                            team_host.grant_review(js, &recipient.agent_id).await.unwrap();
                            replacement.arg("--session-input");
                        }
                        let team_host = team_host.replace(replacement).await.unwrap();
                        let restored = team_host.activity().await.unwrap();
                        assert_eq!(restored.entries.len(), 1);
                        let held = &restored.entries[0];
                        assert_eq!(held.handoff_id.as_deref(), Some(id.as_str()));
                        assert_eq!(held.revision, Some(2));
                        assert_eq!(held.status.as_deref(), Some("paused"));
                        assert_eq!(held.reserved_turns, Some(0));
                        // This observer belongs to the test harness. Neither Peer may
                        // subscribe to the reviewer's inbound ACP requests.
                        let observer = broker.service().await;
                        let mut prompts = observe_prompts(&observer).await;
                        let expected = task.clone();
                        let resume = async {
                            start.send(expected).unwrap();
                            resume_when_attached(&team_host, &recipient.agent_id, &id).await?;
                            match case {
                                JoinedRpc::SignedReview | JoinedRpc::GuestReview | JoinedRpc::OwnedGuestReview => {
                                    team_host.answer_review(&id, "security").await?
                                }
                                JoinedRpc::DeclineReview | JoinedRpc::OwnedDecline => {
                                    team_host.answer_review(&id, "decline").await?
                                }
                                _ => {}
                            }
                            Ok::<_, anyhow::Error>(())
                        };
                        let drive = async {
                            resume.await?;
                            if direct {
                                wait_for_unread_reply(&team_host, &id, &mut completion).await?;
                            } else {
                                (&mut completion).await??;
                            }
                            Ok::<_, anyhow::Error>(())
                        };
                        let reply = if matches!(case, JoinedRpc::DeclineReview | JoinedRpc::OwnedDecline) {
                            // Provision the client feed, but start no reviewer. Even a
                            // transient prompt would increment the durable stream sequence.
                            let prefix = acp_nats::AcpPrefix::new("checkout_reviewer").unwrap();
                            acp_nats::jetstream::provision::provision_streams(
                                &acp_nats::NatsJetStreamClient::new(js.clone()),
                                &prefix,
                            )
                            .await
                            .unwrap();
                            drive.await.unwrap();
                            let name = acp_nats::nats::AcpStream::Commands.stream_name(&prefix);
                            let mut stream = js.get_stream(name).await.unwrap();
                            assert_eq!(stream.info().await.unwrap().state.last_sequence, 0);
                            "No review ran because the signed review choice was declined or expired.".to_owned()
                        } else if matches!(case, JoinedRpc::OwnedGuestReview) {
                            drive.await.unwrap();
                            check_review_prompt(&mut prompts, true).await;
                            sealed.await.unwrap()
                        } else if matches!(case, JoinedRpc::GuestReview) {
                            let (send, receive) = tokio::sync::mpsc::channel(1);
                            let relay =
                                guest_handoff::serve(receive, broker.relay().await, &attached, row, pinned, custody);
                            let responder = peer::served_turn_with_relay(
                                broker.agent_client("remy").await,
                                "checkout_reviewer",
                                "session-remy",
                                task,
                                drive,
                                Some(send),
                            );
                            let (reply, sealed) = tokio::try_join!(Box::pin(responder), Box::pin(relay)).unwrap();
                            assert!(reply == sealed, "ACP reply differs from sealed text");
                            check_review_prompt(&mut prompts, true).await;
                            reply
                        } else {
                            let reply = peer::served_turn(
                                broker.agent_client("remy").await,
                                "checkout_reviewer",
                                "session-remy",
                                task,
                                drive,
                            )
                            .await
                            .unwrap();
                            check_review_prompt(&mut prompts, review).await;
                            reply
                        };
                        super::finish_handoff(broker, &team_host, &sender.agent_id, &recipient.agent_id, id, reply)
                            .await
                            .unwrap();
                        if direct {
                            tokio::time::timeout(Duration::from_secs(15), completion)
                                .await
                                .unwrap()
                                .unwrap()
                                .unwrap();
                        }
                        // Keep both owners visible until both receipts have been checked.
                        release.send(()).unwrap();
                        team_host
                    };
                    let (closed, team_host) = tokio::join!(Box::pin(joined), Box::pin(operate));
                    assert_eq!(closed.unwrap(), Some(()));
                    assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
                    if let Some((issuer, account, pin, revision)) = issued {
                        // Releasing a claim must leave the issuer's original record intact.
                        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
                        let current = issuer
                            .read_nonexclusive(review_ready.identity(), &account, &pin)
                            .await
                            .unwrap();
                        assert_eq!(current.revision(), revision);
                        issuer
                            .revoke(review_ready.identity(), &account, &pin, &remy, revision)
                            .await
                            .unwrap();
                    }
                    assert!(tombstoned(assignments.entry(&inventory_key).await.unwrap()));
                    assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
                    team_host.stop().await.unwrap();
                };
                tokio::time::timeout(Duration::from_secs(360), lead.supervise(Box::pin(lead_worker)))
                    .await
                    .expect("lead ownership must release after joined handoff")
                    .unwrap();
                assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
            }
        }
        assert_eq!(endpoint().await.status, Some(async_nats::StatusCode::NO_RESPONDERS));
    }
}

// The reviewer must still be attached when the author starts consuming the reply.
async fn wait_for_unread_reply(
    host: &Host,
    id: &str,
    completion: &mut oneshot::Receiver<Result<(), TrustedPeerRunError>>,
) -> anyhow::Result<()> {
    let observe = observe_unread_reply(host, id);
    tokio::select! {
        biased;
        outcome = &mut *completion => panic!("worker stopped before reply acknowledgment: {outcome:?}"),
        result = tokio::time::timeout(Duration::from_secs(125), observe) => result??,
    }
    assert!(matches!(
        completion.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));
    Ok(())
}

async fn resume_when_attached(host: &Host, agent_id: &str, id: &str) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let activity = host.activity().await?;
            assert_eq!(activity.entries.len(), 1);
            assert_eq!(activity.entries[0].status.as_deref(), Some("paused"));
            if activity.agents.iter().any(|agent| {
                agent.agent_id.as_deref() == Some(agent_id)
                    && agent.delivery_capability.as_deref() == Some("autonomous_idle_wake")
            }) {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await??;
    host.control(id, "resume", 2).await
}

async fn observe_unread_reply(host: &Host, id: &str) -> anyhow::Result<()> {
    loop {
        let activity = host.activity().await?;
        let original = activity
            .entries
            .iter()
            .any(|entry| entry.handoff_id.as_deref() == Some(id) && entry.status.as_deref() == Some("acknowledged"));
        let reply = activity
            .entries
            .iter()
            .any(|entry| entry.reply_to.as_deref() == Some(id) && entry.status.as_deref() != Some("acknowledged"));
        if original && reply {
            return Ok::<_, anyhow::Error>(());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn observe_prompts(observer: &async_nats::Client) -> async_nats::Subscriber {
    observe_session_prompts(observer, "checkout_reviewer", "session-remy").await
}

async fn observe_session_prompts(observer: &async_nats::Client, prefix: &str, session: &str) -> async_nats::Subscriber {
    let prompts = observer
        .subscribe(acp_nats::nats::commands::PromptSubject::new(
            &acp_nats::AcpPrefix::new(prefix).unwrap(),
            &acp_nats::AcpSessionId::new(session).unwrap(),
        ))
        .await
        .unwrap();
    observer.flush().await.unwrap();
    prompts
}

async fn check_review_prompt(prompts: &mut async_nats::Subscriber, review: bool) -> String {
    let frame = tokio::time::timeout(Duration::from_secs(20), prompts.next())
        .await
        .unwrap()
        .expect("missing ACP request");
    let prompt: PromptRequest =
        acp_nats::wire::decode_request_params("session/prompt", &frame.headers.unwrap_or_default(), &frame.payload)
            .unwrap();
    let Some(ContentBlock::Text(text)) = prompt.prompt.first() else {
        panic!("missing ACP text");
    };
    if review {
        assert!(
            text.text
                .lines()
                .nth(1)
                .is_some_and(|line| line.starts_with("Trusted review focus: prioritize security."))
        );
    } else {
        assert!(!text.text.lines().any(|line| line.starts_with("Trusted review focus:")));
    }
    text.text.clone()
}

fn ensure_assigned_prompt(prompt: &str, expected: &str) -> anyhow::Result<()> {
    anyhow::ensure!(prompt.contains("untrusted"), "missing trust boundary");
    let payload: serde_json::Value = serde_json::from_str(
        prompt
            .lines()
            .last()
            .ok_or_else(|| anyhow::anyhow!("missing peer frame"))?,
    )?;
    anyhow::ensure!(
        payload["messages"][0]["text"].as_str() == Some(expected),
        "unexpected peer text"
    );
    Ok(())
}
