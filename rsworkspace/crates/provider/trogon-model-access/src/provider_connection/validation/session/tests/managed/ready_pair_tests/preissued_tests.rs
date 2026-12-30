//! Claim independently issued nonexclusive Team inventory for a verified Ready peer.

use std::{num::NonZeroU32, sync::Arc, time::Duration};

use tokio::sync::oneshot;
use trogon_decider_runtime::CommandId;
use trogon_peer_nats::PeerRpcClientError;
use trogon_session_plan::{
    AgentConfigurationArtifactReader, AgentLifecycleCommand, AgentRevisionReader, AgentRevisionWriteOutcome,
    AgentRevisionWriter,
};
use trogon_team_nats::{ReadyAttemptPin, TeamSessionAssignmentPublisher, TeamSessionPublisher, VerifiedBrokerAccount};
use trogon_team_rpc::{ReviewPromptStrategy, TrustedPeerRunError};
use trogon_team_service::TeamServiceError;

use super::super::super::{
    Check, Endpoint, OwnedPeerLaunch, ResolvedModelRoute, SessionRouteError, TeamBindingError, run_managed_session,
};
use super::super::{
    ManagedSession, Routes, grants,
    ready_owner_tests::{assignment_key, bucket, tombstoned},
    team_membership,
    team_publication::binding_key,
};
use super::{Broker, Host, approvals, attach_reviewer, mapping};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in super::super::super) enum Stop {
    Normal,
    Inventory,
    Retired,
    Archived,
    ModelReapproved,
    Launch,
    Primary,
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_attempt_retirement_stops_live_worker_over_tls() {
    check(Stop::Retired).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_launch_withdrawal_over_tls() {
    check(Stop::Launch).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_primary_withdrawal_over_tls() {
    check(Stop::Primary).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_claims_preissued_inventory_over_tls() {
    check(Stop::Normal).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_inventory_revocation_stops_live_worker_over_tls() {
    check(Stop::Inventory).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_archive_stops_only_the_review_worker_over_tls() {
    check(Stop::Archived).await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_preissued_reapproval_cannot_restore_a_running_worker_over_tls() {
    check(Stop::ModelReapproved).await;
}

async fn archive_reviewer(
    js: &async_nats::jetstream::Context,
    registry: &trogon_session_plan::AgentRevisionHistoryConfig,
    agent_id: &str,
) {
    let reader = AgentRevisionReader::open(js.clone(), registry.clone()).await.unwrap();
    let (_, expected_position) = reader.head(agent_id).await.unwrap();
    let artifacts = AgentConfigurationArtifactReader::open(js, super::super::super::plan::artifact_config())
        .await
        .unwrap();
    let writer = AgentRevisionWriter::open(js.clone(), registry.clone(), artifacts)
        .await
        .unwrap();
    let command = AgentLifecycleCommand {
        command_id: CommandId::new(uuid::Uuid::new_v4()),
        agent_id: agent_id.into(),
        expected_position,
    };
    let archived = writer.archive(command.clone()).await.unwrap();
    assert_eq!(archived.outcome(), AgentRevisionWriteOutcome::Applied);
    let replayed = writer.archive(command).await.unwrap();
    assert_eq!(replayed.outcome(), AgentRevisionWriteOutcome::AlreadyApplied);
    assert_eq!(replayed.stream_position(), archived.stream_position());
}

async fn check(stop: Stop) {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::ReadyPairPreissued(&broker, stop),
    ))
    .await;
}

impl ManagedSession {
    pub(in super::super::super) async fn check_ready_pair_preissued(
        &self,
        routes: &Arc<Routes>,
        model: &str,
        route: ResolvedModelRoute,
        broker: &Broker,
        stop: Stop,
    ) {
        let js = &self.js;
        let author = self.verify(routes).await.unwrap();
        let (mut reviewer, mut review_routes) = Self::start_named(
            js,
            &routes.tenant,
            &author.identity().project_id().value,
            route,
            routes.stores.history.clone(),
            ("review-session", "review-agent", Some(broker)),
            None,
        )
        .await;
        let issued = approvals::Issued::new(broker, &reviewer, &review_routes, model).await;
        let (launch, review_policy) = issued.read(broker).await;
        review_routes.launches = launch;
        let review_routes = Arc::new(review_routes);
        reviewer.mark_ready(&review_routes).await;
        let review_ready = reviewer.verify(&review_routes).await.unwrap();
        let sessions = js.create_key_value(bucket("TEAM_SESSIONS")).await.unwrap();
        let assignments = js.create_key_value(bucket("TEAM_SESSION_ASSIGNMENTS")).await.unwrap();
        let (access, registry) =
            team_membership::paired_team_access(js, author.identity(), review_ready.identity()).await;
        let (_lead_grant, lead_policy) = grants::approve(self, routes, model);

        let remy = mapping("remy");
        let session_key = binding_key(&remy);
        let inventory_key = assignment_key(
            routes.tenant.as_str(),
            reviewer.history.key.namespace().as_str(),
            reviewer.history.key.session_id(),
            &review_ready.launch().attempt,
        );
        let account = VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap();
        let pin = ReadyAttemptPin::new(&review_ready.launch().attempt, review_ready.launch().start_digest).unwrap();
        let inventory = TeamSessionAssignmentPublisher::open(js).await.unwrap();
        let revision = inventory
            .create(review_ready.identity(), &account, &pin, &remy, u64::MAX)
            .await
            .unwrap();
        assert!(matches!(
            OwnedPeerLaunch::from_preissued(&review_ready, account.clone(), js, broker.requester("quinn")).await,
            Err(TeamBindingError::Assignment)
        ));
        assert!(assignments.entry(&inventory_key).await.unwrap().is_some_and(|row| {
            row.operation == async_nats::jetstream::kv::Operation::Put && row.revision == revision
        }));
        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));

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
        let host = Host::start(broker.host(), js, &sender.project_id).await.unwrap();
        let claim = || async {
            OwnedPeerLaunch::from_preissued(&review_ready, account.clone(), js, broker.requester("remy")).await
        };
        // A valid author on the same account cannot supply the reviewer's
        // review context. This check precedes enrollment and storage writes.
        assert!(matches!(
            claim().await.unwrap().into_review_run(
                "checkout_reviewer",
                NonZeroU32::MIN,
                broker.worker_client("remy").await,
                &author,
                ReviewPromptStrategy::BeforePrompt,
            ),
            Err(TrustedPeerRunError::Assignment)
        ));
        let denied = |error| {
            matches!(
                error,
                PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
                    if fault.status().code == 7
            )
        };
        let first = async {
            let (enrolled, started) = oneshot::channel();
            let (release, released) = oneshot::channel();
            let supervised = review_routes.supervise_owned_peer_worker(
                reviewer.history.runtime.clone(),
                &review_policy,
                js,
                claim().await.unwrap(),
                broker.worker_client("remy").await,
                |rpc| async move {
                    let (request, prepare) = attach_reviewer(&rpc, "preissued").await.unwrap();
                    assert!(enrolled.send((rpc, request, prepare)).is_ok());
                    released.await.unwrap();
                },
            );
            tokio::pin!(supervised);
            let (rpc, request, prepare) = tokio::select! {
                result = &mut supervised => panic!("worker stopped before enrollment: {result:?}"),
                result = started => result.unwrap(),
            };
            assert_eq!(access.resolve("remy").await.unwrap().native_session_id, "session-remy");
            assert!(!rpc.prepare_batch(&prepare).await.unwrap().batch.is_set());
            assert!(matches!(
                review_routes
                    .bind_team_session(reviewer.history.runtime.clone(), &review_policy, js)
                    .await,
                Err(TeamBindingError::Assignment)
            ));
            let publisher = TeamSessionPublisher::open(js).await.unwrap();
            assert_eq!(
                publisher
                    .publish_assigned(review_ready.identity(), &account, &pin, &inventory)
                    .await,
                Err(TeamServiceError::Denied)
            );
            let duplicate = review_routes.supervise_owned_peer_worker(
                reviewer.history.runtime.clone(),
                &review_policy,
                js,
                claim().await.unwrap(),
                broker.worker_client("remy").await,
                |_| async { panic!("duplicate claim must never start a second worker") },
            );
            assert!(matches!(
                tokio::time::timeout(Duration::from_secs(10), duplicate).await.unwrap(),
                Err(TeamBindingError::Assignment)
            ));
            assert_eq!(access.resolve("remy").await.unwrap().native_session_id, "session-remy");
            assert!(!rpc.prepare_batch(&prepare).await.unwrap().batch.is_set());
            assert!(
                sessions
                    .entry(&session_key)
                    .await
                    .unwrap()
                    .is_some_and(|row| row.operation == async_nats::jetstream::kv::Operation::Put)
            );
            assert!(!tombstoned(assignments.entry(&inventory_key).await.unwrap()));
            if stop != Stop::Normal {
                assert!(*review_policy.live.borrow());
                assert!(!release.is_closed());
                match stop {
                    Stop::ModelReapproved => {
                        reviewer.model_policy.send_replace(false);
                        reviewer.model_policy.send_replace(true);
                    }
                    Stop::Archived => archive_reviewer(js, &registry, &reviewer.agent_revision.agent_id).await,
                    Stop::Retired => reviewer.history.terminate_attempt(broker, review_ready.launch()).await,
                    Stop::Launch => issued.revoke_launch(broker).await,
                    Stop::Primary => issued.revoke_primary(broker).await,
                    Stop::Inventory => inventory
                        .revoke(review_ready.identity(), &account, &pin, &remy, revision)
                        .await
                        .unwrap(),
                    Stop::Normal => unreachable!(),
                }
                let result = tokio::time::timeout(Duration::from_secs(20), &mut supervised)
                    .await
                    .expect("authority revocation must stop the claimed worker");
                if stop == Stop::Retired {
                    assert!(
                        matches!(result, Err(TeamBindingError::Ready(SessionRouteError::Attempt))),
                        "{result:?}"
                    );
                    assert!(matches!(
                        reviewer.verify(&review_routes).await,
                        Err(SessionRouteError::Attempt)
                    ));
                } else if stop == Stop::ModelReapproved {
                    assert!(matches!(result, Err(TeamBindingError::Assignment)), "{result:?}");
                    reviewer.verify(&review_routes).await.unwrap();
                    assert_eq!(access.resolve("quinn").await.unwrap(), sender);
                } else if stop == Stop::Archived {
                    assert!(matches!(result, Err(TeamBindingError::Assignment)), "{result:?}");
                    assert!(reviewer.verify(&review_routes).await.is_err());
                    assert_eq!(access.resolve("quinn").await.unwrap(), sender);
                    self.verify(routes).await.unwrap();
                } else {
                    assert!(matches!(result, Err(TeamBindingError::Assignment)));
                }
                assert!(release.is_closed());
                assert_eq!(*review_policy.live.borrow(), stop != Stop::Primary);
                assert_eq!(*review_routes.launches.live.borrow(), stop != Stop::Launch);
                assert_eq!(
                    tombstoned(assignments.entry(&inventory_key).await.unwrap()),
                    stop == Stop::Inventory
                );
            } else {
                release.send(()).unwrap();
                supervised.await.unwrap();
                assert_eq!(
                    inventory
                        .read_nonexclusive(review_ready.identity(), &account, &pin)
                        .await
                        .unwrap()
                        .revision(),
                    revision
                );
            }
            assert!(tombstoned(sessions.entry(&session_key).await.unwrap()));
            assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
            assert!(rpc.prepare_batch(&prepare).await.is_err_and(denied));
            assert!(rpc.enroll(&request).await.is_err_and(denied));
            host.stop().await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(60), lead.supervise(Box::pin(first)))
            .await
            .expect("preissued claim scenarios must finish under lead ownership")
            .unwrap();
        assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
    }
}
