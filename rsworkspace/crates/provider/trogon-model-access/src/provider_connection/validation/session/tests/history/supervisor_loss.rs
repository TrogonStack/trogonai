use super::super::super::{
    AttemptConfirmationKey, JetStreamReadyEvidencePublisher, ReadyConfiguration, ReadyLaunch, RecoveredExitPins,
    VerifiedReadyRoute,
};
use super::super::managed::Routes;
use super::super::{Check, Endpoint, StartedDigest, run_managed_session};
use super::*;
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use trogon_nats::jetstream::ClaimBucket;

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
        drop(self.execution);
        assert!(supervisor.upgrade().is_none());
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
        let snapshots = js.get_key_value(SESSION_SNAPSHOTS).await.unwrap();
        let resolver = SessionSubjectResolver::new(
            SessionStreamProfile::new(SESSION_STREAM, self.key.namespace().clone(), 1).unwrap(),
        );
        let store =
            Arc::new(JetStreamStore::builder(js.clone(), stream.clone(), snapshots).with_subject_resolver(resolver));
        let before = stream.get_info().await.unwrap().state.messages;
        let wrong = SubjectPrincipal::from_tokens("service", "another").unwrap();
        assert!(matches!(
            SupervisedAttempt::retire_after_loss(
                store.clone(),
                self.owners.clone(),
                self.codec.clone(),
                tenant,
                &wrong,
                &self.key,
                &approved
            )
            .await,
            Err(SessionError::SourceChanged)
        ));
        let retire = || {
            SupervisedAttempt::retire_after_loss(
                store.clone(),
                self.owners.clone(),
                self.codec.clone(),
                tenant,
                &pins.caller,
                &self.key,
                &approved,
            )
        };
        if matching {
            let recorded = retire().await.unwrap();
            assert_eq!(retire().await.unwrap(), recorded);
        } else {
            assert!(matches!(retire().await, Err(SessionError::Admission(_))));
        }
        let current = self
            .runtime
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
        let execution = SupervisedAttempt::from_approval(
            store,
            self.owners,
            self.codec,
            tenant,
            reader.watch_start(next.clone()).await.unwrap(),
        )
        .unwrap();
        let (_, digest) = execution.start().await.unwrap();
        assert_ne!(digest, start_digest);
        publish_replacement(broker, &js, routes, verified, &next, digest, &execution).await;
        let verify = |attempt| routes.verify_ready(&self.runtime, &self.caller, &self.key, attempt, &self.plan_digest);
        assert!(verify(&pins.attempt).await.is_err());
        let replacement = verify(&next.attempt).await.unwrap();
        assert_eq!(replacement.launch().start_digest, digest);
        assert_eq!(replacement.identity().plan_digest(), verified.identity().plan_digest());
    }
}

async fn publish_replacement(
    broker: &Broker,
    js: &jetstream::Context,
    routes: &mut Routes,
    verified: &VerifiedReadyRoute,
    next: &StartCommandPins,
    digest: [u8; 32],
    execution: &SupervisedAttempt<Store, Owners, Codec>,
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
