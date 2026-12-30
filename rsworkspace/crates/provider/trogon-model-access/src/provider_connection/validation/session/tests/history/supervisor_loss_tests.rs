use super::super::super::{
    AttemptConfirmationKey, GrantError, JetStreamReadyEvidencePublisher, ReadyConfiguration, ReadyLaunch,
    RecoveredExitPins, SourceAccessPins, SupervisedSessionScope, VerifiedReadyRoute,
};
use super::super::managed::Routes;
use super::super::{Check, Endpoint, StartedDigest, run_managed_session};
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use trogon_nats::jetstream::ClaimBucket;
use trogon_session_plan::PlanOwners;
use trogon_session_store::{SessionAdmissionLease, SessionInspectionState};

#[tokio::test]
async fn supervisor_loss_retires_only_the_observed_attempt_over_tls() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::SupervisorLoss(&broker, StartedDigest::Original),
    ))
    .await;
}

#[tokio::test]
async fn supervisor_loss_rejects_an_exit_for_the_wrong_started_digest_over_tls() {
    let broker = Broker::start().await;
    Box::pin(run_managed_session(
        None,
        Endpoint::OpenAi,
        Check::SupervisorLoss(&broker, StartedDigest::Mismatch),
    ))
    .await;
}

struct Decisions {
    grants: [SourceAccessPins; 2],
    issued: u64,
    source_expiry: u64,
}

impl Decisions {
    async fn issue(
        broker: &Broker,
        tenant: &TenantAccount,
        key: &SessionKey,
        caller: &SubjectPrincipal,
        plan_digest: [u8; 32],
    ) -> Self {
        let access = AttemptApprovals::open(&broker.source_issuer().await, tenant.clone())
            .await
            .unwrap();
        let executor = SourceAccessPins {
            tenant: tenant.clone(),
            key: key.clone(),
            grant_id: NatsToken::new("executor").unwrap(),
            caller: plan::launch_owner(),
            plan_digest,
        };
        let viewer = SourceAccessPins {
            grant_id: NatsToken::new("viewer").unwrap(),
            caller: caller.clone(),
            ..executor.clone()
        };
        let source_expiry = expiry();
        let issued = access.approve_source(&executor, source_expiry).await.unwrap();
        assert_eq!(access.approve_source(&executor, source_expiry).await.unwrap(), issued);
        let grants = [executor.clone(), viewer.clone()];
        let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
            .await
            .unwrap();
        assert!(reader.watch_source(viewer.clone()).await.is_err());
        let view_revision = access.approve_source(&viewer, source_expiry).await.unwrap();
        assert!(access.revoke_source(&executor, view_revision).await.is_err());
        let mut changed = executor.clone();
        changed.plan_digest[0] ^= 1;
        assert!(reader.watch_source(changed.clone()).await.is_err());
        assert!(access.approve_source(&changed, source_expiry).await.is_err());
        let mut changed = executor.clone();
        changed.caller = viewer.caller.clone();
        assert!(reader.watch_source(changed).await.is_err());
        Self {
            grants,
            issued,
            source_expiry,
        }
    }
}

impl History {
    pub(in super::super) async fn recover_exit(
        self,
        broker: &Broker,
        supervisor: std::sync::Weak<SupervisorReady>,
        routes: &mut Routes,
        verified: &VerifiedReadyRoute,
        matching: bool,
    ) {
        let Schedule::Broker { pins, revision, .. } = self.schedule else {
            panic!("missing broker scheduler")
        };
        let handoff = self.handoff.expect("broker-scheduled Ready");
        // Launch withdrawal must fence the handle even while the execution owner is alive.
        assert!(supervisor.upgrade().is_some());
        assert!(matches!(
            handoff.supervisor_for(&pins.caller, verified.launch()),
            Err(GrantError::Revoked)
        ));
        let inventory = self.owners.inventory.clone();
        let decisions = Decisions::issue(broker, &pins.tenant, &self.key, &self.caller, inventory.plan_digest).await;
        drop(self.execution);
        drop(self.runtime);
        drop(self.admission);
        drop(self.owners);
        drop(self.store);
        assert!(supervisor.upgrade().is_none());
        assert!(matches!(
            handoff.supervisor_for(&pins.caller, verified.launch()),
            Err(GrantError::Revoked)
        ));
        let tenant = &pins.tenant;
        let scheduler = AttemptApprovals::open(&broker.scheduler().await, tenant.clone())
            .await
            .unwrap();
        scheduler.revoke_start(&pins, revision).await.unwrap();

        let mut command = wire::EndExecutionAttempt {
            session_id: self.key.session_id().into(),
            execution_attempt_id: pins.attempt.clone(),
            outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_TERMINATED.into(),
            ..Default::default()
        };
        command.ended_at.get_or_insert_default().seconds = 4;
        let mut start_digest = verified.launch().start_digest;
        if !matching {
            start_digest[0] ^= 1;
        }
        let exit = RecoveredExitPins {
            end: EndCommandPins {
                tenant: tenant.clone(),
                key: self.key.clone(),
                attempt: pins.attempt.clone(),
                caller: pins.caller.clone(),
                original: command.encode_to_vec(),
            },
            start_digest,
        };
        let observer = AttemptApprovals::open(&broker.exit_observer().await, tenant.clone())
            .await
            .unwrap();
        let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
            .await
            .unwrap();
        assert!(reader.watch_recovered_exit(exit.clone()).await.is_err());
        let expires = expiry();
        let revision = observer.approve_recovered_exit(&exit, expires).await.unwrap();
        assert!(observer.approve_end(&exit.end, expires).await.is_err());
        assert!(reader.watch_end(exit.end.clone()).await.is_err());
        let approved = reader.watch_recovered_exit(exit.clone()).await.unwrap();

        // Reconnect without the original supervisor, its confirmation key or
        // its in-memory Started digest. The fixture key service survives.
        let js = jetstream::new(broker.service().await);
        let stream = js.get_stream(SESSION_STREAM).await.unwrap();
        let profile = SessionStreamProfile::new(SESSION_STREAM, self.key.namespace().clone(), 1).unwrap();
        let read_store = Arc::new(profile.open_read_only(js.clone(), SESSION_SNAPSHOTS).await.unwrap());
        let mut changed = decisions.grants.clone();
        changed[0].plan_digest[0] ^= 1;
        assert!(
            reader
                .watch_plan_sources(inventory.reopen(&js).await, &changed)
                .await
                .is_err()
        );
        let owners = Arc::new(
            reader
                .watch_plan_sources(inventory.reopen(&js).await, &decisions.grants)
                .await
                .unwrap(),
        );
        let admission =
            ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), owners.clone()).unwrap();
        let runtime = SessionRuntime::new(read_store, Arc::new(admission), self.codec.clone());
        let inspect = || runtime.inspect_session(&self.caller, &self.key, &self.plan_digest);
        let original = inspect().await.unwrap().unwrap();
        assert_eq!(original.state(), SessionInspectionState::ReadyFactRecorded);
        assert_eq!(original.attempt_id(), Some(pins.attempt.as_str()));
        assert_eq!(original.start_digest(), Some(&verified.launch().start_digest));
        let before = stream.get_info().await.unwrap().state.messages;
        let scope = SupervisedSessionScope {
            tenant: tenant.clone(),
            key: self.key.clone(),
            caller: plan::launch_owner(),
        };
        let open = |scope: SupervisedSessionScope| {
            scope.open(
                &profile,
                js.clone(),
                SESSION_SNAPSHOTS,
                owners.clone(),
                self.codec.clone(),
            )
        };
        let foreign = SupervisedSessionScope {
            key: SessionKey::new(NatsToken::new("other").unwrap(), self.key.session_id()).unwrap(),
            ..scope.clone()
        };
        assert!(matches!(
            open(foreign).await,
            Err(trogon_session_store::SessionNativeError::InvalidProfile)
        ));
        let mut mismatches = Vec::new();
        for other in [
            SupervisedSessionScope {
                caller: self.caller.clone(),
                ..scope.clone()
            },
            SupervisedSessionScope {
                tenant: TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap(),
                ..scope.clone()
            },
            SupervisedSessionScope {
                key: SessionKey::new(self.key.namespace().clone(), "another-session").unwrap(),
                ..scope.clone()
            },
        ] {
            let wrong = open(other).await.unwrap();
            assert!(matches!(
                wrong.retire_after_loss(&approved).await,
                Err(SessionError::SourceChanged)
            ));
            mismatches.push(wrong);
        }
        let session = open(scope).await.unwrap();
        let retire = || session.retire_after_loss(&approved);
        if matching {
            let recorded = retire().await.unwrap();
            assert_eq!(retire().await.unwrap(), recorded);
            let retired = inspect().await.unwrap().unwrap();
            assert_eq!(retired.state(), SessionInspectionState::Retired);
            assert_eq!(retired.position(), recorded);
            assert_eq!(retired.start_digest(), original.start_digest());
        } else {
            assert!(matches!(retire().await, Err(SessionError::Admission(_))));
        }
        let current = runtime
            .verify_ready_attempt(&self.caller, &self.key, &pins.attempt, &self.plan_digest)
            .await
            .unwrap();
        assert_eq!(current.is_none(), matching);
        assert_eq!(
            stream.get_info().await.unwrap().state.messages,
            before + u64::from(matching)
        );
        let mut live = approved.live.clone();
        observer.revoke_recovered_exit(&exit, revision).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), live.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(retire().await, Err(SessionError::Admission(_))));

        if !matching {
            return;
        }
        let mut start = wire::StartExecutionAttempt::decode_from_slice(&pins.original).unwrap();
        start.execution_attempt_id = "attempt-2".into();
        start.previous_attempt_id = Some(pins.attempt.clone());
        start.attempt_number = 2;
        start.started_at.get_or_insert_default().seconds = 5;
        let next = StartCommandPins {
            attempt: start.execution_attempt_id.clone(),
            original: start.encode_to_vec(),
            ..pins.clone()
        };
        assert!(scheduler.approve_start(&pins, expiry()).await.is_err());
        scheduler.approve_start(&next, expiry()).await.unwrap();
        let approved_start = reader.watch_start(next.clone()).await.unwrap();
        for wrong in mismatches {
            assert!(wrong.bind_attempt(approved_start.clone()).is_err());
        }
        let execution = session.bind_attempt(approved_start).unwrap();
        let (_, digest) = execution.start().await.unwrap();
        assert_ne!(digest, start_digest);
        let started = inspect().await.unwrap().unwrap();
        assert_eq!(started.state(), SessionInspectionState::Started);
        assert_eq!(started.attempt_number(), Some(2));
        assert_eq!(started.start_digest(), Some(&digest));
        publish_replacement(broker, &js, routes, verified, &next, digest, &execution).await;
        let verify = |attempt| routes.verify_ready(&runtime, &self.caller, &self.key, attempt, &self.plan_digest);
        assert!(verify(&pins.attempt).await.is_err());
        let replacement = verify(&next.attempt).await.unwrap();
        assert_eq!(replacement.launch().start_digest, digest);
        let access = AttemptApprovals::open(&broker.source_issuer().await, tenant.clone())
            .await
            .unwrap();
        let Decisions {
            grants: [executor, _],
            issued,
            source_expiry,
        } = decisions;
        let source = owners.authorize_source(&pins.caller, &self.key).await.unwrap();
        access.revoke_source(&executor, issued).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), source.withdrawn())
            .await
            .unwrap();
        assert!(access.approve_source(&executor, source_expiry).await.is_err());
        assert!(reader.watch_source(executor.clone()).await.is_err());
        let replacement_grant = SourceAccessPins {
            grant_id: NatsToken::new("replacement").unwrap(),
            ..executor
        };
        access.approve_source(&replacement_grant, expiry()).await.unwrap();
        let fresh = reader
            .watch_plan_sources(inventory.reopen(&js).await, &[replacement_grant])
            .await
            .unwrap();
        fresh.authorize_source(&pins.caller, &self.key).await.unwrap();
        assert!(source.require_live().is_err());
        assert!(execution.start().await.is_err());
        assert!(
            runtime
                .inspect_session(&pins.caller, &self.key, &self.plan_digest)
                .await
                .is_err()
        );
        let ready = inspect().await.unwrap().unwrap();
        assert_eq!(ready.state(), SessionInspectionState::ReadyFactRecorded);
        assert_eq!(ready.start_digest(), Some(&digest));
        assert!(owners.authorize_source(&pins.caller, &self.key).await.is_err());
        verify(&next.attempt).await.unwrap();
        assert_eq!(replacement.identity().plan_digest(), verified.identity().plan_digest());
    }
}

async fn publish_replacement<S: trogon_decider_runtime::StreamRead<SessionKey> + StreamAppend<SessionKey>>(
    broker: &Broker,
    js: &jetstream::Context,
    routes: &mut Routes,
    verified: &VerifiedReadyRoute,
    next: &StartCommandPins,
    digest: [u8; 32],
    execution: &SupervisedAttempt<S, plan::RecoveryOwners, Codec>,
) {
    let signer = SigningKey::generate(&mut OsRng);
    let key = AttemptConfirmationKey::generate().unwrap();
    let launch = ReadyLaunch {
        attempt: next.attempt.clone(),
        start_digest: digest,
        supervisor_key: signer.verifying_key(),
        confirmation_key: key.public_key(),
        ..verified.launch().clone()
    };
    assert_ne!(launch.confirmation_key, verified.launch().confirmation_key);
    assert_ne!(launch.supervisor_key, verified.launch().supervisor_key);
    let writer = JetStreamReadyEvidencePublisher::bind(
        js,
        ClaimBucket::new("READY").unwrap(),
        verified.launch().tenant.clone(),
        next.key.namespace().clone(),
    )
    .await
    .unwrap();
    let config = ReadyConfiguration::from_plan(verified.identity()).unwrap();
    let supervisor = Arc::new(key.prepare(launch.clone(), config, writer).unwrap());
    let signature = signer.sign(&supervisor.supervisor_message());
    let claim = supervisor.publish(signature).await.unwrap();
    assert!(
        execution
            .register_ready(routes.launches.clone(), supervisor.clone())
            .is_err()
    );
    let (approval, _) = broker.approve_attempt_launch(launch).await;
    execution.register_ready(approval.clone(), supervisor).unwrap();
    routes.launches = approval;
    let mut ready = wire::MarkExecutionAttemptReady {
        session_id: next.key.session_id().into(),
        execution_attempt_id: next.attempt.clone(),
        ready_attestation_ref: claim.into(),
        ..Default::default()
    };
    ready.ready_at.get_or_insert_default().seconds = 6;
    execution.mark_ready(&ready.encode_to_vec()).await.unwrap();
}
