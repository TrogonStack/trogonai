//! One independently approved and installed guest on each side of the handoff.
mod cases_tests;
mod inventory;
mod peers;
mod registry_pair;
mod registry_worker;
mod spend;

use trogon_team_rpc::{DirectAssignment, DirectRecovery};

use super::super::super::plan;
use super::super::approvals;
use super::*;
use crate::provider_connection::{
    monitored_session_writer::MonitoredSessionWriterError,
    session_rpc::{HandoffRole, OwnedHandoffRole, PreissuedSenderRecovery, RegistryAssignmentPins, SenderReconnect},
    validation::session::{
        ApprovedLaunch, ApprovedPrimaryAccess, SENDER_RECOVERY_STREAM, SenderRecoveryJournal, SupervisedSessionScope,
        sender_recovery_subjects, tests::history::sealing_authority,
    },
};
use peers::{CompletionAccess, PairRefusal, PreparedPeer, assert_relay_busy, pending_reply, wait_past_enrollment};

macro_rules! with_worker {
    ($peer:expr, |$worker:ident| $body:expr) => {
        match $peer {
            PreparedPeer::Standard($worker) => $body,
            PreparedPeer::Managed($worker) => $body,
            PreparedPeer::Monitored(_) => unreachable!("this scenario requires an attached worker"),
        }
    };
}

impl ManagedSession {
    pub(super) async fn roundtrip(
        &self,
        routes: &Arc<Routes>,
        (reviewer, review_routes): (&ManagedSession, &Arc<Routes>),
        broker: &Broker,
        custody: &SessionCustody,
        model: &str,
        case: JoinedRpc,
    ) {
        self.js
            .create_stream(async_nats::jetstream::stream::Config {
                name: SENDER_RECOVERY_STREAM.into(),
                subjects: vec![sender_recovery_subjects(&routes.tenant)],
                deny_delete: true,
                deny_purge: true,
                allow_atomic_publish: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let run = |journals| {
            self.drive_pair(
                routes,
                (reviewer, review_routes),
                (broker, custody),
                model,
                case,
                journals,
            )
        };
        if case.is_managed() && !matches!(case, JoinedRpc::ManagedRegistryPair) {
            let leases = broker.leases.as_ref().expect("managed issuer");
            Box::pin(leases.with_journals(broker, case.loses_worker(), |bound| run(Some(bound)))).await;
        } else {
            Box::pin(run(None)).await;
        }
    }

    async fn drive_pair(
        &self,
        routes: &Arc<Routes>,
        (reviewer, review_routes): (&ManagedSession, &Arc<Routes>),
        (broker, custody): (&Broker, &SessionCustody),
        model: &str,
        case: JoinedRpc,
        journals: Option<crate::provider_connection::monitored_journal::HandoffJournals>,
    ) {
        let managed = case.is_managed();
        let releases = custody.audit.releases().len();
        let owned = case.is_owned();
        let decline = matches!(case, JoinedRpc::ManagedAssignedDecline);
        let expired = matches!(case, JoinedRpc::ManagedAssignedExpired);
        let skipped = decline || expired;
        let withdrawn = matches!(case, JoinedRpc::ManagedAssignedWithdrawn);
        let signed = case.is_signed();
        let lost_worker = case.loses_worker();
        let js = &self.js;
        let author = self.verify(routes).await.unwrap();
        let review = reviewer.verify(review_routes).await.unwrap();
        let before = spend::observe(self, reviewer).await;
        let reviewer_id = &review.identity().agent_revision().agent_id;
        let project = &author.identity().project_id().value;
        let (lead_runtime, review_runtime) =
            inventory::provision(js, &broker.account_id, author.identity(), review.identity()).await;
        let mut host = Host::start(inventory::host(broker), js, project).await.unwrap();
        if signed {
            host.grant_review(js, reviewer_id).await.unwrap();
            let mut replacement = inventory::host(broker);
            replacement.arg("--session-input");
            host = host.replace(replacement).await.unwrap();
        }
        let account = VerifiedBrokerAccount::from_verified(routes.tenant.as_str()).unwrap();
        let sessions = js.get_key_value("TEAM_SESSIONS").await.unwrap();
        let assignments = js.get_key_value("TEAM_SESSION_ASSIGNMENTS").await.unwrap();
        let issuer = TeamSessionAssignmentPublisher::open(js).await.unwrap();
        let mut inventory = Vec::new();
        for (ready, runtime) in [(&author, &lead_runtime), (&review, &review_runtime)] {
            let launch = ready.launch();
            let pin = ReadyAttemptPin::new(&launch.attempt, launch.start_digest).unwrap();
            let key = assignment_key(
                account.as_str(),
                launch.key.namespace().as_str(),
                launch.key.session_id(),
                &launch.attempt,
            );
            assert!(sessions.entry(&binding_key(runtime)).await.unwrap().is_none());
            assert!(assignments.entry(&key).await.unwrap().is_none());
            let issued = if owned {
                None
            } else {
                Some(
                    issuer
                        .create(ready.identity(), &account, &pin, runtime, u64::MAX)
                        .await
                        .unwrap(),
                )
            };
            inventory.push((ready, pin, runtime, key, issued));
        }
        let sender_stream = js.get_stream(SENDER_RECOVERY_STREAM).await.unwrap();
        if matches!(case, JoinedRpc::ManagedRegistryPair) {
            let run = registry_pair::exchange(
                (self, routes, &lead_runtime, inventory[0].4.unwrap()),
                (reviewer, review_routes, &review_runtime, inventory[1].4.unwrap()),
                broker,
                custody,
                model,
                &host,
            );
            tokio::time::timeout(Duration::from_secs(240), Box::pin(run))
                .await
                .unwrap();
            assert_eq!(sender_stream.get_info().await.unwrap().state.messages, 1);
            assert_eq!(custody.audit.releases().len(), releases + 2);
            spend::check(&before, &spend::observe(self, reviewer).await, [true, true]);
            assert!(host.activity().await.unwrap().entries.is_empty());
            for (ready, pin, runtime, key, issued) in inventory {
                assert!(tombstoned(sessions.entry(&binding_key(runtime)).await.unwrap()));
                issuer
                    .revoke(ready.identity(), &account, &pin, runtime, issued.unwrap())
                    .await
                    .unwrap();
                assert!(tombstoned(assignments.entry(&key).await.unwrap()));
            }
            host.stop().await.unwrap();
            return;
        }
        let (journal, lead_sealing, review_sealing, recovery_keys) = match journals {
            Some(bound) => (
                bound.recovery,
                CompletionAccess::Monitored(bound.sender),
                CompletionAccess::Monitored(bound.recipient),
                None,
            ),
            None => {
                let keys = Arc::new(sealing_authority(&routes.tenant, SENDER_RECOVERY_STREAM));
                (
                    SenderRecoveryJournal::open(js, routes.tenant.clone(), keys.clone())
                        .await
                        .unwrap(),
                    CompletionAccess::Local(turn::completions_authority(&routes.tenant)),
                    CompletionAccess::Local(turn::completions_authority(&review_routes.tenant)),
                    Some(keys),
                )
            }
        };
        let issuer_fixture = || broker.leases.as_ref().expect("managed issuer");
        let prepare_worker =
            async |session: &ManagedSession,
                   routes: &Arc<Routes>,
                   issued: &approvals::Issued,
                   launch: ApprovedLaunch,
                   policy: ApprovedPrimaryAccess,
                   authority: CompletionAccess,
                   monitored: bool,
                   transport: Option<crate::provider_connection::transport::ProviderTransport>| {
                let mut host = match authority {
                    CompletionAccess::Monitored(journal) => turn::host_with_journal(session, &policy, custody, journal),
                    CompletionAccess::Local(keys) => {
                        turn::turn_host_with(session, routes, &policy, custody, keys).await
                    }
                };
                let mut shared = policy.clone();
                shared.live = launch.live.clone();
                if managed {
                    let storage = turn::storage(session);
                    host.outcome_writer = session.history.owners.inventory.outcome_writer();
                    let scope = SupervisedSessionScope {
                        tenant: routes.tenant.clone(),
                        key: session.history.key.clone(),
                        caller: plan::launch_owner(),
                    };
                    let sources = issued.sources.as_ref().expect("issued source grants");
                    let pins = RegistryAssignmentPins {
                        scope,
                        launch: launch.launch,
                        access: issued.primary_pins(),
                        sources: sources.grants.clone(),
                    };
                    let check_denials =
                        matches!(case, JoinedRpc::ManagedAssignedBoth) && session.history.key == self.history.key;
                    let mut assignment = Box::pin(sources.assignment(broker, session, pins, host, check_denials)).await;
                    assignment.turn_transport = transport;
                    if monitored {
                        shared.live = routes.launches.live.clone();
                        assert!(routes.review_lease(&shared).is_err());
                        return PreparedPeer::Monitored(Box::new((storage, assignment)));
                    }
                    let writer = Box::pin(issuer_fixture().connect_writer()).await;
                    let worker = Box::pin(storage.attach_managed_worker(assignment, &writer))
                        .await
                        .unwrap();
                    let attached = worker.routes.clone();
                    shared.live = attached.launches.live.clone();
                    assert!(attached.review_lease(&shared).is_err());
                    PreparedPeer::Managed(Box::new(worker))
                } else {
                    let attach = async |access| {
                        turn::storage(session)
                            .attach_approved_worker(
                                launch.clone(),
                                access,
                                session.history.admission.clone(),
                                session.history.codec.clone(),
                                host.clone(),
                                turn::bound_guest(session.guest.as_ref().unwrap()),
                            )
                            .await
                    };
                    assert!(matches!(attach(shared).await, Err(SettingsError::Policy)));
                    let worker = attach(policy).await.unwrap();
                    if let Some(transport) = transport {
                        worker.routes.set_turn_transport(transport);
                    }
                    PreparedPeer::Standard(Box::new(worker))
                }
            };
        let prepare = async |session: &ManagedSession,
                             routes: &Arc<Routes>,
                             caller: &str,
                             prefix: &str,
                             authority: CompletionAccess| {
            let ready = session.verify(routes).await.unwrap();
            let issued = approvals::Issued::new(broker, session, routes, model).await;
            let (launch, policy) = issued.read(broker).await;
            let row = super::super::super::provider_wire::ProviderWire::for_driver(&policy.driver);
            let (upstream, transport) = Upstream::prepare(row).await.unwrap();
            // The sender fault cases need access to the installed worker to
            // interrupt delivery or signal a graceful stop during withdrawal.
            let interrupt_sender =
                caller == "quinn" && (lost_worker || withdrawn || matches!(case, JoinedRpc::ManagedLostSenderResponse));
            let worker = Box::pin(prepare_worker(
                session,
                routes,
                &issued,
                launch,
                policy,
                authority,
                managed && !interrupt_sender,
                Some(transport),
            ))
            .await;
            let revision = turn::revision(routes, &ready).await;
            let pinned = PinnedSessionTurn {
                expected: session.expected_turn.clone(),
                key: session.history.key.clone(),
                tenant: routes.tenant.to_string(),
                person: session.history.caller.to_string(),
                project: ready.identity().project_id().value.clone(),
                connection: ready.identity().primary().route.connection_id.value.clone(),
                revision: revision.as_u64(),
            };
            let config = PreissuedSessionReview {
                broker: account.clone(),
                peer: broker.requester(caller),
                client: broker.worker_client(caller).await,
                responder: broker.agent_client(caller).await,
                acp_prefix: prefix.to_owned(),
                revision,
                turn_id: uuid::Uuid::new_v4(),
            };
            (issued, worker, config, upstream, pinned)
        };
        let (sender_approvals, sender, lead_config, lead_provider, lead_pin) =
            prepare(self, routes, "quinn", "checkout_lead", lead_sealing.clone()).await;
        let (review_approvals, review_worker, review_config, review_provider, review_pin) = prepare(
            reviewer,
            review_routes,
            "remy",
            "checkout_reviewer",
            review_sealing.clone(),
        )
        .await;
        let sources = trogon_team_nats::TeamRuntimeInventory::open(js).await.unwrap();
        assert!(
            OwnedSessionAssignment::from_inventory(&author, &review_config, &sources, u64::MAX)
                .await
                .is_err()
        );
        let lead_turn = lead_config.turn_id;
        let review_turn = review_config.turn_id;
        let observer = broker.service().await;
        let mut lead_prompts = observe_session_prompts(&observer, "checkout_lead", "session-quinn").await;
        let mut review_prompts = observe_prompts(&observer).await;
        let owner = broker.owner_config();
        if matches!(case, JoinedRpc::ManagedAssignedBothAutonomous) {
            // A mismatched issuer receipt must fail through the monitored entry
            // point before enrollment. The matching attempt can still run below.
            let prepare_attempt = async |session: &ManagedSession, routes: &Arc<Routes>, issued: &approvals::Issued| {
                let (launch, policy) = issued.read(broker).await;
                let PreparedPeer::Monitored(inputs) = Box::pin(prepare_worker(
                    session,
                    routes,
                    issued,
                    launch,
                    policy,
                    if session.history.key == self.history.key {
                        lead_sealing.clone()
                    } else {
                        review_sealing.clone()
                    },
                    true,
                    None,
                ))
                .await
                else {
                    unreachable!()
                };
                inputs
            };
            let inputs = prepare_attempt(reviewer, review_routes, &review_approvals).await;
            let role = HandoffRole::Recipient {
                rpc: &owner,
                review: peers::repeat_connection(&review_config),
                assignment: PreissuedAssignment::Autonomous(ExpectedAssignment::for_session(&lead_runtime).unwrap()),
                inventory: &sources,
                expected_revision: std::num::NonZeroU64::new(inventory[1].4.unwrap() + 1).unwrap(),
            };
            let result = tokio::time::timeout(
                Duration::from_secs(30),
                Box::pin(issuer_fixture().run_handoff(js, inputs.0, inputs.1, role)),
            )
            .await
            .unwrap();
            assert!(matches!(
                result,
                Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                    TeamBindingError::Assignment
                )))
            ));
            assert!(sessions.entry(&binding_key(&review_runtime)).await.unwrap().is_none());
            assert_eq!(custody.audit.releases().len(), releases);

            for refusal in [
                PairRefusal::DuplicateTurn,
                PairRefusal::MissingTurn,
                PairRefusal::OtherBroker,
                PairRefusal::OtherAttempt,
                PairRefusal::Recovery,
                PairRefusal::OtherInstallation,
            ] {
                let lead = prepare_attempt(self, routes, &sender_approvals).await;
                let receiver = prepare_attempt(reviewer, review_routes, &review_approvals).await;
                let fixture = issuer_fixture();
                let mut candidate = fixture.monitored(
                    js,
                    lead.0,
                    lead.1,
                    HandoffRole::Sender {
                        rpc: &owner,
                        review: peers::repeat_connection(&lead_config),
                        assignment: DirectAssignment::for_session(&review_runtime, "review-installed", "task".into())
                            .unwrap()
                            .when_enrolled(),
                        journal: &journal,
                        inventory: &sources,
                        expected_revision: std::num::NonZeroU64::new(inventory[0].4.unwrap()).unwrap(),
                    },
                );
                let intended = fixture.monitored(
                    js,
                    receiver.0,
                    receiver.1,
                    HandoffRole::Recipient {
                        rpc: &owner,
                        review: peers::repeat_connection(&review_config),
                        assignment: PreissuedAssignment::Autonomous(
                            ExpectedAssignment::for_session(&lead_runtime).unwrap(),
                        ),
                        inventory: &sources,
                        expected_revision: std::num::NonZeroU64::new(inventory[1].4.unwrap()).unwrap(),
                    },
                );
                refusal.substitute(&mut candidate, review_turn, &review_runtime);
                if !matches!(refusal, PairRefusal::OtherInstallation) {
                    // All local pin failures must be returned without waiting on either broker.
                    let denied = futures_util::FutureExt::now_or_never(Box::pin(fixture.run_pair(candidate, intended)));
                    assert!(
                        matches!(denied, Some(Err(MonitoredSessionWriterError::Pair))),
                        "{refusal:?}"
                    );
                    continue;
                }
                // A valid but nonreciprocal pin can only be detected after both inventory reads.
                let denied =
                    tokio::time::timeout(Duration::from_secs(30), Box::pin(fixture.run_pair(candidate, intended)))
                        .await
                        .unwrap();
                assert!(
                    matches!(
                        denied,
                        Err(MonitoredSessionWriterError::Handoff(
                            PreissuedSessionReviewError::Review(TrustedPeerRunError::Assignment)
                        ))
                    ),
                    "{denied:?}"
                );
            }
            for runtime in [&lead_runtime, &review_runtime] {
                assert!(sessions.entry(&binding_key(runtime)).await.unwrap().is_none());
            }
            assert_eq!(sender_stream.get_info().await.unwrap().state.messages, 0);
            assert!(host.activity().await.unwrap().entries.is_empty());
            assert_eq!(custody.audit.releases().len(), releases);
        }
        let task = peer::assignment_text().await.unwrap();
        let assignment = DirectAssignment::for_session(&review_runtime, "review-installed", task.clone())
            .unwrap()
            .when_enrolled();
        let expected = ExpectedAssignment::for_session(&lead_runtime).unwrap();
        let mode = if signed {
            PreissuedAssignment::SignedReview(expected)
        } else {
            PreissuedAssignment::Autonomous(expected)
        };
        // After observing the original exchange, the operator hands the
        // process to the recovery check. Only that check may replace it.
        let (give_host, take_host) = oneshot::channel();
        let (stop_lead, stopped) = oneshot::channel();
        let operate = async {
            // The operator observes the accepted handoff through Team activity.
            // Neither worker supplies an ID to the operator. Wait for the live
            // row before asserting correlation so retirement cannot race the check.
            let id = tokio::time::timeout(Duration::from_secs(40), async {
                loop {
                    let page = host.activity().await.unwrap();
                    if let [entry] = page.entries.as_slice() {
                        break entry.handoff_id.clone().unwrap();
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
            if withdrawn {
                let pending = host.pending_answer(&id, "security").await.unwrap();
                let relay = broker.relay().await;
                assert_relay_busy(&relay, &review_pin).await;
                assert_relay_busy(&relay, &lead_pin).await;
                let (ready, pin, runtime, _, issued) = &inventory[1];
                assert_eq!(*runtime, &review_runtime);
                issuer
                    .revoke(ready.identity(), &account, pin, runtime, issued.unwrap())
                    .await
                    .unwrap();
                host.reject_withdrawn_answer(pending).await.unwrap();
                // No reply is due once the reviewer's assignment is withdrawn.
                stop_lead.send(()).unwrap();
                assert!(give_host.send(host).is_ok());
                return;
            }
            let late_answer = if expired {
                let (answer, remaining) = host.unattended_review(&id).await.unwrap();
                // An unanswered request must not produce a reply before its deadline.
                tokio::select! {
                    biased;
                    () = tokio::time::sleep(remaining) => {}
                    _ = lead_prompts.next() => panic!("sender prompted before review expiry"),
                    _ = review_prompts.next() => panic!("reviewer prompted without a decision"),
                }
                Some(answer)
            } else {
                if signed {
                    host.answer_review(&id, if decline { "decline" } else { "security" })
                        .await
                        .unwrap();
                }
                None
            };
            let reply = if skipped {
                // Decline and expiry skip the reviewer ACP client and Session
                // turn. The correlated Peer reply is the fixed text, not a model answer.
                "No review ran because the signed review choice was declined or expired.".to_owned()
            } else {
                let prompt = check_review_prompt(&mut review_prompts, signed).await;
                ensure_assigned_prompt(&prompt, &task).unwrap();
                if managed {
                    let relay = broker.relay().await;
                    assert_relay_busy(&relay, &review_pin).await;
                    assert_relay_busy(&relay, &lead_pin).await;
                    assert_eq!(custody.audit.releases().len(), releases);
                    approvals::approve_exact_turn(broker, reviewer, review_routes, &review, review_turn, &prompt).await;
                }
                review_provider
                    .answer(review_turn, &review_pin, custody, &prompt)
                    .await
                    .unwrap()
            };
            let prompt = check_review_prompt(&mut lead_prompts, false).await;
            ensure_assigned_prompt(&prompt, &reply).unwrap();
            if let Some(answer) = late_answer {
                host.reject_completed_answer(answer).await.unwrap();
            }
            let page = host.activity().await.unwrap();
            assert_eq!(page.entries.len(), 2);
            assert!(
                page.entries
                    .iter()
                    .any(|entry| entry.handoff_id.as_ref() == Some(&id) && entry.reply_to.is_none())
            );
            assert!(
                page.entries
                    .iter()
                    .any(|entry| entry.reply_to.as_ref() == Some(&id) && entry.reserved_turns == Some(1))
            );
            if managed {
                assert_eq!(custody.audit.releases().len(), releases + if skipped { 0 } else { 1 });
                approvals::approve_exact_turn(broker, self, routes, &author, lead_turn, &prompt).await;
            }
            lead_provider
                .answer_as(lead_turn, &lead_pin, custody, &prompt, "session-quinn")
                .await
                .unwrap();
            assert!(give_host.send(host).is_ok());
        };
        let run = async {
            if !owned && matches!(sender, PreparedPeer::Monitored(_)) {
                let (PreparedPeer::Monitored(lead), PreparedPeer::Monitored(receiver)) = (sender, review_worker) else {
                    unreachable!("a monitored preissued sender requires a monitored recipient")
                };
                let fixture = issuer_fixture();
                let sender = fixture.monitored(
                    js,
                    lead.0,
                    lead.1,
                    HandoffRole::Sender {
                        rpc: &owner,
                        review: lead_config,
                        assignment,
                        journal: &journal,
                        inventory: &sources,
                        expected_revision: std::num::NonZeroU64::new(inventory[0].4.unwrap()).unwrap(),
                    },
                );
                let recipient = fixture.monitored(
                    js,
                    receiver.0,
                    receiver.1,
                    HandoffRole::Recipient {
                        rpc: &owner,
                        review: review_config,
                        assignment: mode,
                        inventory: &sources,
                        expected_revision: std::num::NonZeroU64::new(inventory[1].4.unwrap()).unwrap(),
                    },
                );
                let pair = async {
                    assert_eq!(fixture.run_pair(sender, recipient).await.unwrap(), Some(()));
                };
                tokio::join!(Box::pin(pair), Box::pin(operate));
                return take_host.await.unwrap();
            }
            let review = async {
                let result = if owned {
                    let inventory = OwnedSessionAssignment::from_inventory(&review, &review_config, &sources, u64::MAX)
                        .await
                        .unwrap();
                    match review_worker {
                        PreparedPeer::Managed(_) => unreachable!("owner-issued workers use the monitor"),
                        PreparedPeer::Monitored(inputs) => {
                            let role = OwnedHandoffRole::Recipient {
                                rpc: &owner,
                                review: review_config,
                                inventory,
                                assignment: mode,
                            };
                            Box::pin(issuer_fixture().run_owned_handoff(js, inputs.0, inputs.1, role)).await
                        }
                        PreparedPeer::Standard(worker) => {
                            worker
                                .run_owned_session_assignment_once(
                                    &owner,
                                    js,
                                    review_config,
                                    inventory,
                                    mode,
                                    future::pending(),
                                )
                                .await
                        }
                    }
                } else {
                    match review_worker {
                        PreparedPeer::Managed(_) => unreachable!("preissued recipients use the monitor"),
                        PreparedPeer::Monitored(inputs) => {
                            let role = HandoffRole::Recipient {
                                rpc: &owner,
                                review: review_config,
                                assignment: mode,
                                inventory: &sources,
                                expected_revision: std::num::NonZeroU64::new(inventory[1].4.unwrap()).unwrap(),
                            };
                            Box::pin(issuer_fixture().run_handoff(js, inputs.0, inputs.1, role)).await
                        }
                        PreparedPeer::Standard(worker) => {
                            worker
                                .run_preissued_session_assignment_once(
                                    &owner,
                                    js,
                                    review_config,
                                    mode,
                                    future::pending(),
                                )
                                .await
                        }
                    }
                };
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
            let lead = async {
                if !lost_worker
                    && !matches!(
                        case,
                        JoinedRpc::LostSenderResponse | JoinedRpc::ManagedLostSenderResponse
                    )
                {
                    let result = if owned {
                        let inventory =
                            OwnedSessionAssignment::from_inventory(&author, &lead_config, &sources, u64::MAX)
                                .await
                                .unwrap();
                        match sender {
                            PreparedPeer::Managed(_) => unreachable!("owner-issued workers use the monitor"),
                            PreparedPeer::Monitored(inputs) => {
                                let role = if matches!(case, JoinedRpc::ManagedOwnedBoth) {
                                    OwnedHandoffRole::JournaledSender {
                                        rpc: &owner,
                                        review: lead_config,
                                        inventory,
                                        assignment,
                                        journal: &journal,
                                    }
                                } else {
                                    OwnedHandoffRole::Sender {
                                        rpc: &owner,
                                        review: lead_config,
                                        inventory,
                                        assignment,
                                    }
                                };
                                Box::pin(issuer_fixture().run_owned_handoff(js, inputs.0, inputs.1, role)).await
                            }
                            PreparedPeer::Standard(worker) => {
                                worker
                                    .run_owned_session_reply_once(
                                        &owner,
                                        js,
                                        lead_config,
                                        inventory,
                                        assignment,
                                        future::pending(),
                                    )
                                    .await
                            }
                        }
                    } else {
                        let stop = async {
                            if withdrawn {
                                stopped.await.unwrap();
                            } else {
                                future::pending().await
                            }
                        };
                        match sender {
                            PreparedPeer::Monitored(_) => unreachable!("the paired supervisor runs both roles"),
                            PreparedPeer::Managed(worker) => {
                                assert!(withdrawn);
                                let role = HandoffRole::Sender {
                                    rpc: &owner,
                                    review: lead_config,
                                    assignment,
                                    journal: &journal,
                                    inventory: &sources,
                                    expected_revision: std::num::NonZeroU64::new(inventory[0].4.unwrap()).unwrap(),
                                };
                                Box::pin(worker.run_handoff_once(js, role, stop)).await
                            }
                            PreparedPeer::Standard(worker) if signed => {
                                worker
                                    .run_journaled_session_reply_once(
                                        &owner,
                                        js,
                                        lead_config,
                                        assignment,
                                        &journal,
                                        stop,
                                    )
                                    .await
                            }
                            PreparedPeer::Standard(worker) => {
                                worker
                                    .run_preissued_session_reply_once(&owner, js, lead_config, assignment, stop)
                                    .await
                            }
                        }
                    };
                    assert_eq!(result.unwrap(), (!withdrawn).then_some(()));
                    return take_host.await.unwrap();
                }
                let owned_lost = matches!(case, JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace);
                let launch = if owned_lost {
                    let inventory = OwnedSessionAssignment::from_inventory(&author, &lead_config, &sources, u64::MAX)
                        .await
                        .unwrap();
                    OwnedPeerLaunch::new(
                        account.clone(),
                        inventory.runtime.clone(),
                        lead_config.peer.clone(),
                        inventory.expires_at_ms,
                    )
                    .unwrap()
                } else {
                    let revision = inventory[0].4.unwrap();
                    let check = |expected| {
                        OwnedPeerLaunch::from_preissued_inventory(
                            &author,
                            lead_config.broker.clone(),
                            &issuer,
                            lead_config.peer.clone(),
                            &sources,
                            std::num::NonZeroU64::new(expected).unwrap(),
                        )
                    };
                    assert!(matches!(check(revision + 1).await, Err(TeamBindingError::Assignment)));
                    assert!(sessions.entry(&binding_key(&lead_runtime)).await.unwrap().is_none());
                    check(revision).await.unwrap()
                };
                let request = assignment.recovery();
                let run = launch
                    .trusted_peer_run(lead_config.acp_prefix, std::num::NonZeroU32::MIN)
                    .unwrap()
                    .with_direct_assignment(assignment)
                    .unwrap();
                let revision = lead_config.revision;
                if lost_worker {
                    // Keep the original supervisor and sealing authority alive.
                    // Drop the enrolled connector without detaching or handing off
                    // its receipt, then reopen a new journal handle for recovery.
                    let sealing = lead_sealing;
                    let wrong_sealing = CompletionAccess::Local(turn::completions_authority(&routes.tenant));
                    let assignment_revision = inventory[0].4;
                    let access = with_worker!(&sender, |worker| worker.access.clone());
                    let inventory_revision = (!owned_lost).then(|| launch.preissued_revision().unwrap());
                    let attach_replacement = async |authority, change_approval: bool, monitored: bool| {
                        let (launch, policy) = sender_approvals.read(broker).await;
                        let mut worker = Box::pin(prepare_worker(
                            self,
                            routes,
                            &sender_approvals,
                            launch,
                            policy,
                            authority,
                            monitored,
                            None,
                        ))
                        .await;
                        // Inject withdrawal only after the worker has opened both real approval watches.
                        let grant = change_approval.then(|| {
                            let (owner, signal) = tokio::sync::watch::channel(true);
                            with_worker!(&mut worker, |worker| Arc::make_mut(&mut worker.access).live = signal);
                            owner
                        });
                        (grant, worker)
                    };
                    let recover = async |turn_id, assignment_revision, request, authority: CompletionAccess| {
                        let (_grant, worker) = attach_replacement(authority, false, false).await;
                        let recovery = PreissuedSenderRecovery {
                            broker: account.clone(),
                            peer: broker.requester("quinn"),
                            client: broker.worker_client("quinn").await,
                            acp_prefix: "checkout_lead".into(),
                            assignment_revision,
                            revision,
                            turn_id,
                        };
                        with_worker!(worker, |worker| Box::pin(
                            worker.recover_preissued_session_reply_once(js, recovery, request)
                        )
                        .await)
                    };
                    let reconnect = async |reviewer, runtime, authority, change_approval: bool| {
                        let (grant, worker) =
                            attach_replacement(authority, change_approval, managed && !change_approval).await;
                        let connection = SenderReconnect {
                            broker: account.clone(),
                            peer: broker.requester("quinn"),
                            client: broker.worker_client("quinn").await,
                            acp_prefix: "checkout_lead".into(),
                            reviewer,
                        };
                        let resume = |journal: SenderRecoveryJournal| async move {
                            if let Some(runtime) = runtime {
                                let inventory = OwnedSessionAssignment {
                                    runtime,
                                    expires_at_ms: u64::MAX,
                                };
                                let role = OwnedHandoffRole::RecoverSender {
                                    journal: &journal,
                                    connection,
                                    inventory,
                                };
                                let result = match worker {
                                    PreparedPeer::Monitored(inputs) => {
                                        Box::pin(issuer_fixture().run_owned_handoff(js, inputs.0, inputs.1, role)).await
                                    }
                                    PreparedPeer::Managed(worker) => {
                                        assert!(change_approval);
                                        Box::pin(worker.run_owned_handoff_once(js, role, future::pending())).await
                                    }
                                    PreparedPeer::Standard(_) => unreachable!("managed recovery requires a writer"),
                                };
                                return result.map(|value| value.expect("recovery was not cancelled"));
                            }
                            match worker {
                                PreparedPeer::Monitored(inputs) => {
                                    let role = HandoffRole::RecoverSender {
                                        journal: &journal,
                                        connection,
                                    };
                                    Box::pin(issuer_fixture().run_handoff(js, inputs.0, inputs.1, role))
                                        .await
                                        .map(|result| result.expect("recovery was not cancelled"))
                                }
                                PreparedPeer::Managed(worker) => {
                                    assert!(change_approval);
                                    let role = HandoffRole::RecoverSender {
                                        journal: &journal,
                                        connection,
                                    };
                                    Box::pin(worker.run_handoff_once(js, role, future::pending()))
                                        .await
                                        .map(|result| result.expect("recovery was not cancelled"))
                                }
                                PreparedPeer::Standard(worker) => {
                                    Box::pin(worker.recover_journaled_session_reply_once(js, &journal, connection))
                                        .await
                                }
                            }
                        };
                        let tenant = routes.tenant.clone();
                        if let Some(keys) = &recovery_keys {
                            let journal = peers::reopen(js, tenant, keys.clone(), grant).await;
                            Box::pin(resume(journal)).await
                        } else {
                            let data = broker
                                .journal_context(super::super::broker::JournalRole::Recovery)
                                .await;
                            Box::pin(issuer_fixture().with_recovery(move |client| async move {
                                let journal = peers::reopen(&data, tenant, client, grant).await;
                                Box::pin(resume(journal)).await
                            }))
                            .await
                        }
                    };
                    let replace_host = matches!(
                        case,
                        JoinedRpc::LostSenderWorkerHostReplace
                            | JoinedRpc::ManagedLostSenderWorkerHostReplace
                            | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
                    );
                    let bindings = &sessions;
                    let key = binding_key(&lead_runtime);
                    let missing = DirectRecovery::for_session(&review_runtime, "missing-request", task.len()).unwrap();
                    let client = lead_config.client.clone();
                    let reconnect_runtime = review_runtime.clone();
                    let sender_runtime = owned_lost.then(|| lead_runtime.clone());
                    let mut wrong_sender_runtime = lead_runtime.clone();
                    wrong_sender_runtime.installation_id = "unrelated-installation".into();
                    let lose_worker =
                        |rpc: trogon_peer_nats::PeerRpcClient,
                         turn: crate::provider_connection::session_rpc::OwnedSessionTurn| {
                            Box::pin(async move {
                                if owned_lost {
                                    turn.retain_owned_sender(&journal, revision, lead_turn, &request)
                                        .await
                                        .unwrap();
                                    assert!(
                                        turn.retain_owned_sender(&journal, revision, uuid::Uuid::new_v4(), &request)
                                            .await
                                            .is_err()
                                    );
                                } else {
                                    let inventory_revision = inventory_revision.unwrap();
                                    journal
                                        .remember(&access, inventory_revision, revision, lead_turn, &request)
                                        .await
                                        .unwrap();
                                    assert!(
                                        journal
                                            .remember(
                                                &access,
                                                inventory_revision,
                                                revision,
                                                uuid::Uuid::new_v4(),
                                                &request
                                            )
                                            .await
                                            .is_err()
                                    );
                                }
                                drop(journal);
                                let (sealed, lost) = oneshot::channel();
                                let original = trogon_team_rpc::run_enrolled_once(
                                    &rpc,
                                    lead_config.client,
                                    lead_config.responder,
                                    run,
                                    async move |frame: String| {
                                        let answer = turn.run(revision, lead_turn, frame).await.unwrap();
                                        assert!(!answer.text.is_empty());
                                        sealed.send(()).unwrap();
                                        future::pending().await
                                    },
                                );
                                tokio::select! {
                                    outcome = original => panic!("unexpected sender exit: {outcome:?}"),
                                    completed = lost => completed.unwrap(),
                                }
                                drop(rpc);
                                let mut team = take_host.await.unwrap();
                                let pending = pending_reply(&team).await;
                                if replace_host {
                                    let mut replacement = inventory::host(broker);
                                    replacement.arg("--session-input");
                                    team = team.replace(replacement).await.unwrap();
                                    assert_eq!(pending_reply(&team).await, pending);
                                }
                                let releases = custody.audit.releases().len();
                                let before = bindings.entry(&key).await.unwrap().unwrap().revision;
                                if owned_lost {
                                    // A preissued recovery must never consume an exclusive journal.
                                    assert!(matches!(
                                        reconnect(reconnect_runtime.clone(), None, sealing.clone(), false).await,
                                        Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Assignment))
                                    ));
                                    assert!(matches!(
                                        recover(lead_turn, 1, request.clone(), sealing.clone()).await,
                                        Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                            TeamBindingError::Assignment
                                        )))
                                    ));
                                    let rejected = reconnect(
                                        reconnect_runtime.clone(),
                                        Some(wrong_sender_runtime),
                                        sealing.clone(),
                                        false,
                                    )
                                    .await;
                                    assert!(
                                        matches!(
                                            rejected,
                                            Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                                TeamBindingError::Assignment
                                            )))
                                        ),
                                        "{rejected:?}"
                                    );
                                    assert_eq!(pending_reply(&team).await, pending);
                                } else {
                                    let assignment_revision = assignment_revision.unwrap();
                                    assert!(
                                        recover(lead_turn, assignment_revision + 1, request.clone(), sealing.clone())
                                            .await
                                            .is_err_and(|error| matches!(
                                                error,
                                                PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                                    TeamBindingError::Assignment
                                                ))
                                            ))
                                    );
                                    // A fresh connector must wait for the missing worker's lease.
                                    let rejected = wait_past_enrollment(async || {
                                        recover(
                                            uuid::Uuid::new_v4(),
                                            assignment_revision,
                                            request.clone(),
                                            sealing.clone(),
                                        )
                                        .await
                                    })
                                    .await;
                                    assert!(
                                        matches!(
                                            rejected,
                                            Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Run))
                                        ),
                                        "{rejected:?}"
                                    );
                                    // Recovery of an unknown key cannot send a second assignment.
                                    assert!(matches!(
                                        recover(lead_turn, assignment_revision, missing, sealing.clone()).await,
                                        Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Run))
                                    ));
                                    assert_eq!(pending_reply(&team).await, pending);
                                    // Wrong sealing authority cannot open the sealed completion.
                                    assert!(matches!(
                                        recover(lead_turn, assignment_revision, request.clone(), wrong_sealing).await,
                                        Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Run))
                                    ));
                                    assert_eq!(pending_reply(&team).await, pending);
                                    assert_eq!(custody.audit.releases().len(), releases);
                                }
                                drop(request);
                                assert!(matches!(
                                    reconnect(
                                        mapping("wrong-reviewer"),
                                        sender_runtime.clone(),
                                        sealing.clone(),
                                        false
                                    )
                                    .await,
                                    Err(PreissuedSessionReviewError::Review(TrustedPeerRunError::Assignment))
                                ));
                                assert_eq!(pending_reply(&team).await, pending);
                                assert!(matches!(
                                    reconnect(reconnect_runtime.clone(), sender_runtime.clone(), sealing.clone(), true)
                                        .await,
                                    Err(PreissuedSessionReviewError::Session(SessionPeerError::Peer(
                                        TeamBindingError::Assignment
                                    )))
                                ));
                                assert_eq!(pending_reply(&team).await, pending);
                                wait_past_enrollment(async || {
                                    reconnect(
                                        reconnect_runtime.clone(),
                                        sender_runtime.clone(),
                                        sealing.clone(),
                                        false,
                                    )
                                    .await
                                })
                                .await
                                .unwrap();
                                assert_eq!(custody.audit.releases().len(), releases);
                                assert_eq!(bindings.entry(&key).await.unwrap().unwrap().revision, before);
                                team
                            })
                        };
                    let result = with_worker!(sender, |sender| sender
                        .run_with_owned_session_turn(&owner, js, launch, client, lose_worker, future::pending(),)
                        .await);
                    return result.unwrap().unwrap();
                }
                let mut team = None;
                let inspected = &mut team;
                let outcome = with_worker!(sender, |sender| {
                    let confirm = sender.reply_confirmation(author.identity(), revision, lead_turn);
                    sender
                        .run_with_owned_session_turn(
                            &owner,
                            js,
                            launch,
                            lead_config.client.clone(),
                            |rpc, turn| async move {
                                Box::pin(trogon_team_rpc::run_enrolled_sender_once(
                                    &rpc,
                                    lead_config.client,
                                    lead_config.responder,
                                    run,
                                    async move |frame: String| {
                                        let sealed = Box::pin(turn.run(revision, lead_turn, frame)).await.unwrap();
                                        assert!(!sealed.text.is_empty());
                                        // Lose the owner answer after durable completion, before the Peer ACK.
                                        Err(anyhow::anyhow!("lost owner response"))
                                    },
                                    async move |frame: String| {
                                        let releases = custody.audit.releases().len();
                                        Box::pin(confirm(frame)).await?;
                                        assert_eq!(custody.audit.releases().len(), releases);
                                        let host = take_host.await.unwrap();
                                        pending_reply(&host).await;
                                        *inspected = Some(host);
                                        Ok(())
                                    },
                                ))
                                .await
                            },
                            future::pending(),
                        )
                        .await
                        .unwrap()
                });
                assert_eq!(outcome, Some(Ok(())));
                team.expect("the owner must confirm the completed turn")
            };
            let (host, (), ()) = tokio::join!(Box::pin(lead), Box::pin(review), Box::pin(operate));
            host
        };
        let host = tokio::time::timeout(Duration::from_secs(240), Box::pin(run))
            .await
            .unwrap();
        assert_eq!(
            sender_stream.get_info().await.unwrap().state.messages,
            u64::from(
                lost_worker
                    || matches!(case, JoinedRpc::ManagedOwnedBoth)
                    || (signed && !owned)
                    || matches!(case, JoinedRpc::ManagedAssignedBothAutonomous)
            )
        );
        let lead_runs = !withdrawn;
        let review_runs = !skipped && !withdrawn;
        if managed {
            let spent = usize::from(lead_runs) + usize::from(review_runs);
            assert_eq!(custody.audit.releases().len(), releases + spent);
        }
        assert_eq!(lead_pin.expected.get().is_some(), lead_runs);
        assert_eq!(review_pin.expected.get().is_some(), review_runs);
        let after = spend::observe(self, reviewer).await;
        spend::check(&before, &after, [lead_runs, review_runs]);
        // Read the durable command streams after both workers have stopped.
        for (prefix, runs) in [("checkout_lead", lead_runs), ("checkout_reviewer", review_runs)] {
            if !runs {
                let prefix = acp_nats::AcpPrefix::new(prefix).unwrap();
                let name = acp_nats::nats::AcpStream::Commands.stream_name(&prefix);
                let mut stream = js.get_stream(name).await.unwrap();
                assert_eq!(stream.info().await.unwrap().state.last_sequence, 0);
            }
        }
        // Activity is scoped to live bindings. Retirement must remove the rows.
        assert!(host.activity().await.unwrap().entries.is_empty());
        for (ready, pin, runtime, key, issued) in inventory {
            assert!(tombstoned(sessions.entry(&binding_key(runtime)).await.unwrap()));
            if let Some(revision) = issued
                && !(withdrawn && runtime == &review_runtime)
            {
                issuer
                    .revoke(ready.identity(), &account, &pin, runtime, revision)
                    .await
                    .unwrap();
            }
            assert!(tombstoned(assignments.entry(&key).await.unwrap()));
        }
        host.stop().await.unwrap();
        if matches!(
            case,
            JoinedRpc::ManagedLostSenderWorkerHostReplace | JoinedRpc::ManagedOwnedLostSenderWorkerHostReplace
        ) {
            sender_approvals.sources.as_ref().unwrap().revoke_executor(broker).await;
        }
    }
}
