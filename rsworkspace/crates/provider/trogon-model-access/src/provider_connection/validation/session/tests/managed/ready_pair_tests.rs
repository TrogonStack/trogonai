//! Two independently attested Sessions share a Team and a broker account.

mod approvals;
mod broker;
mod guest_handoff;
mod host;
mod joined_tests;
mod lease_fixture;
mod peer;
mod preissued_tests;
mod source_owners;

pub(in super::super) use broker::Broker;
use host::Host;
pub(in super::super) use joined_tests::JoinedRpc;
pub(in super::super) use preissued_tests::Stop;
use std::future;
use std::sync::Arc;
use std::time::Duration;

use async_nats::jetstream::kv;
use tokio::sync::oneshot;
use trogon_peer_nats::{PeerRpcClient, PeerRpcClientError};
use trogon_session_plan::{AgentRevisionHistoryConfig, ManagedReadyPlanIdentity};
use trogon_team_nats::{TrustedTeamRoleGrant, TrustedTeamSessionRuntime, VerifiedBrokerAccount};
use trogon_team_service::TeamServiceError;
use trogonai_proto::peers::v1alpha1::{DetachRequest, EnrollRequest, PrepareBatchRequest};

use super::super::{Check, Endpoint, OwnedPeerLaunch, ResolvedModelRoute, TeamBindingError, run_managed_session};
use super::{ManagedSession, Routes, grants, team_membership, team_publication::fixture_runtime};

fn mapping(caller: &str) -> TrustedTeamSessionRuntime {
    TrustedTeamSessionRuntime {
        caller_id: caller.into(),
        native_session_id: format!("session-{caller}"),
        installation_id: format!("installation-{caller}"),
        ..fixture_runtime()
    }
}

#[tokio::test]
async fn ready_pair_withdrawing_one_agent_preserves_the_other_session() {
    Box::pin(run_managed_session(None, Endpoint::OpenAi, Check::ReadyPair(None))).await;
}

impl ManagedSession {
    pub(in super::super) async fn check_ready_pair(
        &self,
        routes: &Arc<Routes>,
        model: &str,
        route: ResolvedModelRoute,
        broker: Option<&Broker>,
    ) {
        let js = &self.js;
        let author = self.verify(routes).await.unwrap();
        let (mut reviewer, review_routes) = Self::start_named(
            js,
            &routes.tenant,
            &author.identity().project_id().value,
            route,
            routes.stores.history.clone(),
            ("review-session", "review-agent", None),
            None,
        )
        .await;
        let review_routes = Arc::new(review_routes);
        reviewer.mark_ready(&review_routes).await;
        let review_ready = reviewer.verify(&review_routes).await.unwrap();
        assert_ne!(author.identity().plan_digest(), review_ready.identity().plan_digest());
        assert_ne!(author.launch().confirmation_key, review_ready.launch().confirmation_key);
        for name in ["TEAM_SESSIONS", "TEAM_SESSION_ASSIGNMENTS"] {
            js.create_key_value(kv::Config {
                bucket: name.into(),
                history: 5,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let (access, registry) =
            team_membership::paired_team_access(js, author.identity(), review_ready.identity()).await;
        let (_lead_grant, lead_policy) = grants::approve(self, routes, model);
        let (review_grant, review_policy) = grants::approve(&reviewer, &review_routes, model);
        // A primary grant for the other Session cannot authorize this launch.
        assert!(
            review_routes
                .own_team_session(
                    reviewer.history.runtime.clone(),
                    &lead_policy,
                    js,
                    mapping("remy"),
                    u64::MAX
                )
                .await
                .is_err()
        );
        let (lead, review) = tokio::join!(
            routes.own_team_session(
                self.history.runtime.clone(),
                &lead_policy,
                js,
                mapping("quinn"),
                u64::MAX
            ),
            review_routes.own_team_session(
                reviewer.history.runtime.clone(),
                &review_policy,
                js,
                mapping("remy"),
                u64::MAX
            ),
        );
        let lead = lead.unwrap();
        let review = review.unwrap();
        let sender = access.resolve("quinn").await.unwrap();
        let recipient = access.resolve("remy").await.unwrap();
        assert_eq!(sender.team_id, recipient.team_id);
        assert_eq!(sender.agent_id, author.identity().agent_revision().agent_id);
        assert_eq!(sender.session_id, self.history.key.session_id());
        assert_eq!(sender.native_session_id, "session-quinn");
        assert_eq!(recipient.agent_id, "review-agent");
        assert_eq!(recipient.session_id, "review-session");
        assert_eq!(recipient.native_session_id, "session-remy");
        assert_eq!(access.resolve(&recipient.agent_id).await, Err(TeamServiceError::Denied));

        if broker.is_none() {
            Box::pin(check_role_grants(
                js,
                registry,
                &sender.team_id,
                (author.identity(), &self.original_configuration),
                (review_ready.identity(), &reviewer.original_configuration),
            ))
            .await;
        }

        let lead_worker = async {
            let host = if let Some(broker) = broker {
                let host = Host::start(broker.host(), js, &sender.project_id).await.unwrap();
                Box::pin(handoff(broker, &host, &sender.agent_id, &recipient.agent_id))
                    .await
                    .unwrap();
                let rpc = broker.rpc("remy").await;
                let (request, prepare) = attach_reviewer(&rpc, "before-withdrawal").await.unwrap();
                Some((host, rpc, request, prepare))
            } else {
                None
            };
            review_grant.send_replace(false);
            let closed = tokio::time::timeout(Duration::from_secs(20), review.wait())
                .await
                .unwrap();
            assert!(matches!(closed, Err(TeamBindingError::Assignment)));
            assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
            assert_eq!(access.resolve("quinn").await.unwrap(), sender);

            if let (Some((host, rpc, request, prepare)), Some(broker)) = (host, broker) {
                // The same host must observe withdrawal without restarting.
                let denied = |error| matches!(error, PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.status().code == 7);
                assert!(rpc.prepare_batch(&prepare).await.is_err_and(denied));
                assert!(rpc.enroll(&request).await.is_err_and(denied));
                let withdrawn = host.activity().await.unwrap();
                assert!(withdrawn.entries.is_empty());
                assert_eq!(withdrawn.agents.len(), 1);
                assert_eq!(withdrawn.agents[0].agent_id.as_deref(), Some(sender.agent_id.as_str()));
                let mut allowed = broker.peer("quinn");
                allowed.arg("enroll");
                assert!(!peer::invoke(allowed, None).await.unwrap().is_empty());
                host.stop().await.unwrap();
            }
        };
        lead.supervise(Box::pin(lead_worker)).await.unwrap();
        assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
    }
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_delivers_an_operator_released_assignment_over_tls() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::ReadyPair(Some(&broker)),
    ))
    .await;
}

#[tokio::test]
#[ignore = "Bazel supplies the packaged Team host and Peer executables"]
async fn ready_pair_supervises_owned_peer_worker_over_tls() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::ReadyPairOwnedPeer(&broker),
    ))
    .await;
}

impl ManagedSession {
    pub(in super::super) async fn check_ready_pair_owned_peer(
        &self,
        routes: &Arc<Routes>,
        model: &str,
        route: ResolvedModelRoute,
        broker: &Broker,
    ) {
        let js = &self.js;
        let author = self.verify(routes).await.unwrap();
        let (mut reviewer, review_routes) = Self::start_named(
            js,
            &routes.tenant,
            &author.identity().project_id().value,
            route,
            routes.stores.history.clone(),
            ("review-session", "review-agent", None),
            None,
        )
        .await;
        let review_routes = Arc::new(review_routes);
        reviewer.mark_ready(&review_routes).await;
        let review_ready = reviewer.verify(&review_routes).await.unwrap();
        for name in ["TEAM_SESSIONS", "TEAM_SESSION_ASSIGNMENTS"] {
            js.create_key_value(kv::Config {
                bucket: name.into(),
                history: 5,
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let (access, _) = team_membership::paired_team_access(js, author.identity(), review_ready.identity()).await;
        let (_lead_grant, lead_policy) = grants::approve(self, routes, model);
        let (review_grant, review_policy) = grants::approve(&reviewer, &review_routes, model);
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
        let (enrolled, started) = oneshot::channel();
        let wrong_account = OwnedPeerLaunch::new(
            VerifiedBrokerAccount::from_verified("another-account").unwrap(),
            mapping("remy"),
            broker.requester("remy"),
            u64::MAX,
        )
        .unwrap();
        let refused = review_routes
            .supervise_owned_peer_worker(
                reviewer.history.runtime.clone(),
                &review_policy,
                js,
                wrong_account,
                broker.worker_client("remy").await,
                |_| async { panic!("a different broker must never start the worker") },
            )
            .await;
        assert!(matches!(refused, Err(TeamBindingError::Assignment)));
        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
        let launch = OwnedPeerLaunch::new(
            VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap(),
            mapping("remy"),
            broker.requester("remy"),
            u64::MAX,
        )
        .unwrap();
        let host = Host::start(broker.host(), js, &sender.project_id).await.unwrap();
        let worker_client = broker.worker_client("remy").await;
        let supervised = review_routes.supervise_owned_peer_worker(
            reviewer.history.runtime.clone(),
            &review_policy,
            js,
            launch,
            worker_client,
            |rpc| async move {
                let (request, prepare) = attach_reviewer(&rpc, "owned-peer").await.unwrap();
                assert!(enrolled.send((rpc, request, prepare)).is_ok());
                future::pending::<()>().await;
            },
        );
        let lead_worker = async {
            tokio::pin!(supervised);
            let (rpc, request, prepare) = tokio::select! {
                result = &mut supervised => panic!("worker stopped before enrollment: {result:?}"),
                result = started => result.unwrap(),
            };
            assert_eq!(access.resolve("remy").await.unwrap().native_session_id, "session-remy");
            assert!(!rpc.prepare_batch(&prepare).await.unwrap().batch.is_set());
            review_grant.send_replace(false);
            assert!(matches!(supervised.await, Err(TeamBindingError::Assignment)));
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
            let mut allowed = broker.peer("quinn");
            allowed.arg("enroll");
            assert!(!peer::invoke(allowed, None).await.unwrap().is_empty());
            let withdrawn = host.activity().await.unwrap();
            assert!(withdrawn.entries.is_empty());
            assert_eq!(withdrawn.agents.len(), 1);
            assert_eq!(withdrawn.agents[0].agent_id.as_deref(), Some(sender.agent_id.as_str()));
            host.stop().await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(40), lead.supervise(Box::pin(lead_worker)))
            .await
            .expect("the worker must stop and release its assignment after approval withdrawal")
            .unwrap();
        assert_eq!(access.resolve("remy").await, Err(TeamServiceError::Denied));
        assert_eq!(access.resolve("quinn").await, Err(TeamServiceError::Denied));
    }
}

async fn handoff(broker: &Broker, host: &Host, author: &str, reviewer: &str) -> anyhow::Result<()> {
    let (id, task) = paused_assignment(broker, host).await?;
    host.control(&id, "resume", 2).await?;

    let reply = peer::turn(broker.agent_client("remy").await, broker.peer("remy"), "remy", task).await?;
    finish_handoff(broker, host, author, reviewer, id, reply).await
}

async fn paused_assignment(broker: &Broker, host: &Host) -> anyhow::Result<(String, String)> {
    let mut enroll = broker.peer("remy");
    enroll.arg("enroll");
    let target = peer::invoke(enroll, None).await?;
    let task = peer::assignment_text().await?;
    let send = async || {
        let mut process = broker.peer("quinn");
        process.args(["send", "--to", &target, "--request-id", "ready-review"]);
        peer::invoke(process, Some(&task)).await
    };
    let id = send().await?;
    assert!(!id.is_empty());
    host.control(&id, "pause", 1).await?;
    assert_eq!(send().await?, id);
    let paused = host.activity().await?;
    assert_eq!(paused.entries.len(), 1);
    assert_eq!(paused.entries[0].handoff_id.as_deref(), Some(id.as_str()));
    assert_eq!(paused.entries[0].status.as_deref(), Some("paused"));
    // Exercise the worker admission path while the operator holds delivery.
    let rpc = broker.rpc("remy").await;
    let (_, prepare) = attach_reviewer(&rpc, "while-paused").await?;
    rpc.detach(&DetachRequest {
        attachment_ref: prepare.attachment_ref,
    })
    .await?;
    Ok((id, task))
}

async fn finish_handoff(
    broker: &Broker,
    host: &Host,
    author: &str,
    reviewer: &str,
    id: String,
    reply: String,
) -> anyhow::Result<()> {
    peer::turn(broker.agent_client("quinn").await, broker.peer("quinn"), "quinn", reply).await?;
    let activity = host.activity().await?;
    assert_eq!(activity.entries.len(), 2);
    let mut replies = 0;
    for entry in activity.entries {
        assert_eq!(entry.status.as_deref(), Some("acknowledged"));
        let (from, to) = if entry.reply_to.as_deref() == Some(&id) {
            replies += 1;
            (reviewer, author)
        } else {
            assert_eq!(entry.handoff_id.as_deref(), Some(id.as_str()));
            (author, reviewer)
        };
        assert_eq!(entry.sender_agent_id.as_deref(), Some(from));
        assert_eq!(entry.recipient_agent_id.as_deref(), Some(to));
    }
    assert_eq!(replies, 1);
    Ok(())
}

async fn attach_reviewer(rpc: &PeerRpcClient, connector: &str) -> anyhow::Result<(EnrollRequest, PrepareBatchRequest)> {
    let reviewer = mapping("remy");
    let request = EnrollRequest {
        installation_id: Some(reviewer.installation_id),
        native_session_id: Some(reviewer.native_session_id),
        connector_id: Some(connector.into()),
        collaboration_ref: Some(reviewer.collaboration_ref),
        display_name: Some(reviewer.caller_id),
    };
    let attached = rpc.enroll(&request).await?;
    let prepare = PrepareBatchRequest {
        attachment_ref: attached.attachment.attachment_ref.clone(),
        ..Default::default()
    };
    assert!(!rpc.prepare_batch(&prepare).await?.batch.is_set());
    Ok((request, prepare))
}

async fn check_role_grants(
    js: &async_nats::jetstream::Context,
    registry: AgentRevisionHistoryConfig,
    team: &str,
    author: (&ManagedReadyPlanIdentity, &[u8]),
    reviewer: (&ManagedReadyPlanIdentity, &[u8]),
) {
    let (publisher, roles) = team_membership::paired_role_access(js, registry, [author, reviewer]).await;
    let (author, reviewer) = (author.0, reviewer.0);
    let offered = TrustedTeamRoleGrant {
        tenant_id: "demo".into(),
        team_id: team.into(),
        roles: vec!["reviewer".into()],
        capabilities: vec!["verify".into()],
        claim_capacity: 1,
        expires_at: 5000,
    };
    let forged = TrustedTeamRoleGrant {
        capabilities: vec!["forged".into()],
        ..offered.clone()
    };
    assert_eq!(publisher.assign(author, &offered).await, Err(TeamServiceError::Denied));
    assert_eq!(publisher.assign(reviewer, &forged).await, Err(TeamServiceError::Denied));
    let revision = publisher.assign(reviewer, &offered).await.unwrap();
    let agent = &reviewer.agent_revision().agent_id;
    let assignment = roles.authorize(team, agent, "reviewer", 1, 1000).await.unwrap();
    assert_eq!(assignment.capabilities, ["verify"]);

    let rotated = TrustedTeamRoleGrant {
        roles: vec!["tester".into()],
        claim_capacity: 2,
        ..offered.clone()
    };
    let later = publisher.replace(reviewer, &offered, &rotated, revision).await.unwrap();
    assert!(later > revision);
    assert_eq!(
        roles.authorize(team, agent, "reviewer", 1, 1000).await,
        Err(TeamServiceError::Denied)
    );
    assert!(roles.authorize(team, agent, "tester", 2, 1000).await.is_ok());
    publisher.revoke(reviewer, &rotated, later).await.unwrap();
    assert_eq!(
        roles.authorize(team, agent, "tester", 1, 1000).await,
        Err(TeamServiceError::Denied)
    );
}
