mod approved_turn_tests;
mod assigned_binding;
pub(super) use assigned_binding::EndBinding;
mod grants;
mod native;
mod personal_tests;
mod ready_owner_tests;
pub(super) use ready_owner_tests::ReadyOwner;
mod ready_pair_tests;
pub(super) use ready_pair_tests::{Broker, JoinedRpc, Stop};
mod team_membership;
mod team_publication;

use std::time::Instant;

use async_nats::jetstream::{Context, object_store::Config};
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use trogon_key_management::test_support::TestAdmission;
use trogon_nats::jetstream::ClaimBucket;

use super::{history::History, plan, *};

pub(super) type Routes = SessionRoutes<JetStreamReadyEvidenceReader, ApprovedLaunch>;

pub(super) struct ManagedSession {
    expected_turn: plan::ExpectedTurn,
    launch_owner: watch::Sender<bool>,
    model_policy: watch::Sender<bool>,
    launch_revision: Option<u64>,
    guest: Option<Arc<ManagedComponent>>,
    js: Context,
    pub(super) history: History,
    pub(super) driver: trogon_session_plan::wire::plan::ModelDriverRef,
    digest: wire::Digest,
    /// Exact AgentConfiguration bytes behind the pinned digest for this Session.
    original_configuration: Vec<u8>,
    agent_revision: trogon_session_plan::wire::agent::AgentRevisionRef,
    supervisor: Arc<SupervisorReady>,
    relay_key: trogon_connector_relay::RelayConfirmationKey,
    signature: ed25519_dalek::Signature,
}

impl ManagedSession {
    pub(super) async fn start(
        js: &Context,
        tenant: &TenantAccount,
        project: &str,
        route: ResolvedModelRoute,
        provider: ProviderConnectionHistory,
        guest: Option<Arc<ManagedComponent>>,
    ) -> (Self, Routes) {
        Self::start_named(js, tenant, project, route, provider, ("session", "agent", None), guest).await
    }

    pub(super) async fn start_named(
        js: &Context,
        tenant: &TenantAccount,
        project: &str,
        route: ResolvedModelRoute,
        provider: ProviderConnectionHistory,
        (session_id, agent_id, broker): (&str, &str, Option<&Broker>),
        guest: Option<Arc<ManagedComponent>>,
    ) -> (Self, Routes) {
        let driver = plan::route_driver(&route);
        let expected_turn = plan::ExpectedTurn::default();
        let (model_policy, policy) = watch::channel(true);
        let (owners, command, plan, original_configuration) = Box::pin(plan::managed_named(
            js,
            project,
            route,
            session_id,
            agent_id,
            expected_turn.clone(),
            policy,
        ))
        .await;
        let mut history = History::create(js, tenant, owners, &command, broker).await;
        let start_digest = history.start().await;
        let namespace = history.key.namespace().clone();
        if js.get_object_store("READY").await.is_err() {
            js.create_object_store(Config {
                bucket: "READY".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        }
        let bucket = || ClaimBucket::new("READY").unwrap();
        let writer = || JetStreamReadyEvidencePublisher::bind(js, bucket(), tenant.clone(), namespace.clone());
        let reader = JetStreamReadyEvidenceReader::bind(js, bucket(), tenant.clone(), namespace.clone())
            .await
            .unwrap();
        let signer = SigningKey::generate(&mut OsRng);
        let (key, relay_key) = AttemptConfirmationKey::generate_with_relay_key().unwrap();
        let launch = ReadyLaunch {
            tenant: tenant.clone(),
            key: history.key.clone(),
            attempt: plan::ATTEMPT_ID.into(),
            execution_subject: plan::REMOTE_SUBJECT.into(),
            start_digest,
            host_artifact_digest: Sha256::digest(plan::HOST_BYTES).into(),
            supervisor_artifact_digest: Sha256::digest(b"supervisor").into(),
            product_artifact_digest: *guest
                .as_deref()
                .map_or_else(|| ContentHash::of(b"product"), ManagedComponent::digest)
                .as_bytes(),
            adapter_artifact_digest: Sha256::digest(b"adapter").into(),
            supervisor_key: signer.verifying_key(),
            confirmation_key: key.public_key(),
        };
        let digest = command.execution_plan.plan_digest.as_option().unwrap().clone();
        let configuration = || ReadyConfiguration {
            plan_digest: digest.value.as_slice().try_into().unwrap(),
            extension_id: "runtime",
            version: "1",
            definition_digest: plan
                .implementation
                .definition_digest
                .value
                .as_slice()
                .try_into()
                .unwrap(),
            configuration_digest: plan
                .effective_configuration
                .configuration_digest
                .value
                .as_slice()
                .try_into()
                .unwrap(),
            effective_runtime_digest: plan
                .effective_runtime_configuration
                .configuration_digest
                .value
                .as_slice()
                .try_into()
                .unwrap(),
        };
        let replacement = AttemptConfirmationKey::generate().unwrap();
        assert_ne!(key.public_key(), replacement.public_key());
        assert!(matches!(
            replacement.prepare(launch.clone(), configuration(), writer().await.unwrap()),
            Err(SessionRouteError::Attestation)
        ));
        let supervisor = key
            .prepare(launch.clone(), configuration(), writer().await.unwrap())
            .unwrap();
        let signature = signer.sign(&supervisor.supervisor_message());
        let (launch_owner, live) = watch::channel(true);
        // Even a matching supervisor cannot register another attempt using
        // this start digest. A rejected registration must leave the slot free.
        let mismatched_key = AttemptConfirmationKey::generate().unwrap();
        let mut other = launch.clone();
        other.attempt.push_str("-other");
        other.confirmation_key = mismatched_key.public_key();
        let mismatched = mismatched_key
            .prepare(other.clone(), configuration(), writer().await.unwrap())
            .unwrap();
        let approval = ApprovedLaunch {
            launch: other,
            live: live.clone(),
            deadline: Instant::now() + AUTHORITY_LIFETIME,
        };
        assert!(matches!(
            history.execution.register_ready(approval, Arc::new(mismatched)),
            Err(trogon_session_plan::PlanError::OriginalSourceMismatch)
        ));
        let (approval, launch_revision) = match broker {
            Some(broker) => {
                let (approved, revision) = broker.approve_attempt_launch(launch).await;
                (approved, Some(revision))
            }
            None => (
                ApprovedLaunch {
                    launch,
                    live,
                    deadline: Instant::now() + AUTHORITY_LIFETIME,
                },
                None,
            ),
        };
        let routes = SessionRoutes::new(
            tenant.clone(),
            namespace,
            SessionProviderStores {
                history: provider,
                receipts: ProviderValidationReceipts::open(js).await.unwrap(),
                inventory: ProviderCustodyInventory::open(js).await.unwrap(),
                invocations: PrimaryInvocationLedger::open(js).await.unwrap(),
            },
            reader,
            approval,
        );
        (
            Self {
                launch_owner,
                model_policy,
                launch_revision,
                relay_key,
                guest,
                js: js.clone(),
                history,
                driver,
                digest,
                original_configuration,
                agent_revision: plan.agent_revision.as_option().unwrap().clone(),
                expected_turn,
                supervisor: Arc::new(supervisor),
                signature,
            },
            routes,
        )
    }

    pub(super) async fn mark_ready(&mut self, routes: &Routes) {
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attempt)));
        let invalid = SigningKey::generate(&mut OsRng).sign(&self.supervisor.supervisor_message());
        assert!(matches!(
            self.supervisor.publish(invalid).await,
            Err(SessionRouteError::Attestation)
        ));
        let publish = || self.supervisor.publish(self.signature);
        let (first, retry) = tokio::join!(publish(), publish());
        let claim = first.unwrap();
        assert_eq!(retry.unwrap(), claim);
        assert_eq!(publish().await.unwrap(), claim);
        assert!(matches!(
            self.supervisor.publish(invalid).await,
            Err(SessionRouteError::Attestation)
        ));
        self.history
            .ready(claim, routes.launches.clone(), self.supervisor.clone())
            .await;
    }

    pub(super) async fn verify(&self, routes: &Routes) -> Result<VerifiedReadyRoute, SessionRouteError> {
        routes
            .verify_ready(
                &self.history.runtime,
                &self.history.caller,
                &self.history.key,
                plan::ATTEMPT_ID,
                &self.digest,
            )
            .await
    }

    pub(super) async fn check_supervisor_loss(self, broker: &Broker, routes: &mut Routes, matching: bool) {
        let verified = self.verify(routes).await.unwrap();
        let mut live = routes.launches.live.clone();
        broker
            .revoke_attempt_launch(&routes.launches.launch, self.launch_revision.unwrap())
            .await;
        tokio::time::timeout(Duration::from_secs(5), live.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(!*live.borrow());
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));
        let supervisor = Arc::downgrade(&self.supervisor);
        drop(self.supervisor);
        drop(self.relay_key);
        self.history
            .recover_exit(broker, supervisor, routes, &verified, matching)
            .await;
    }

    pub(super) async fn check_authority(&self, routes: &mut Routes) {
        let verified = self.verify(routes).await.unwrap();
        assert_eq!(verified.launch().key, self.history.key);
        assert_eq!(verified.identity().plan_digest().as_slice(), self.digest.value);
        assert_eq!(
            verified.launch().confirmation_key,
            routes.launches.launch.confirmation_key
        );
        assert!(!verified.confirmation_thumbprint().is_empty());
        self.model_policy.send_replace(false);
        assert!(self.verify(routes).await.is_err());
        self.model_policy.send_replace(true);
        self.verify(routes).await.unwrap();
        self.history.set_sealing_admission(TestAdmission::Paused);
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Unavailable)));
        self.history.set_sealing_admission(TestAdmission::Enabled);
        let restored = self.verify(routes).await.unwrap();
        assert_eq!(restored.identity().plan_digest(), verified.identity().plan_digest());
        let other = SubjectPrincipal::from_tokens("person", "other").unwrap();
        assert!(
            routes
                .verify_ready(
                    &self.history.runtime,
                    &other,
                    &self.history.key,
                    plan::ATTEMPT_ID,
                    &self.digest
                )
                .await
                .is_err()
        );
        let expected = routes.launches.launch.clone();
        for change in 0..5 {
            let launch = &mut routes.launches.launch;
            match change {
                0 => launch.start_digest[0] ^= 1,
                1 => launch.host_artifact_digest[0] ^= 1,
                2 => launch.execution_subject = "other".into(),
                3 => launch.confirmation_key = AttemptConfirmationKey::generate().unwrap().public_key(),
                _ => launch.adapter_artifact_digest[0] ^= 1,
            }
            assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));
            routes.launches.launch = expected.clone();
        }
        self.launch_owner.send_replace(false);
        if self.launch_revision.is_some() {
            // The local publisher has no authority over a broker-issued launch.
            // The withdrawal case revokes the real record under its issuer.
            assert!(!self.launch_owner.subscribe().same_channel(&routes.launches.live));
            self.verify(routes).await.unwrap();
        } else {
            assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));
        }
        self.launch_owner.send_replace(true);
    }

    pub(super) async fn check_grants(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        revoke: impl Future<Output = ()>,
    ) {
        grants::check_grants(self, routes, custody, model, revoke).await;
    }

    pub(super) async fn check_approved_turn(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        broker: &Broker,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        approved_turn_tests::check(self, routes, &access, custody, broker).await;
    }

    pub(super) async fn check_disconnect_during_reply(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        revoke: impl Future<Output = ()>,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        grants::harness::disconnect::during_reply(self, routes, &access, custody, revoke).await;
    }

    pub(super) async fn check_disconnect_before_confirmation(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        revoke: impl Future<Output = ()>,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        grants::harness::disconnect::before_confirmation(self, routes, &access, custody, revoke).await;
    }

    pub(super) async fn check_outage_before_confirmation(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        grants::harness::disconnect::during_outage(self, routes, &access, custody).await;
    }

    pub(super) async fn check_revocation_during_outage(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        revoke: impl Future<Output = ()>,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        grants::harness::disconnect::during_outage_with_revocation(self, routes, &access, custody, revoke).await;
    }

    pub(super) async fn check_revocation_while_authority_unavailable(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        model: &str,
        revoke: impl Future<Output = ()>,
    ) {
        let (_owner, access) = grants::approve(self, routes, model);
        grants::harness::disconnect::revoked_while_authority_unavailable(self, routes, &access, custody, revoke).await;
    }

    pub(super) async fn check_changed_evidence(&self, js: &Context, routes: &Routes) {
        let claim = self.supervisor.publish(self.signature).await.unwrap();
        let name = ready_evidence_object_name(
            &ClaimBucket::new("READY").unwrap(),
            &routes.tenant,
            &self.history.key,
            plan::ATTEMPT_ID,
            &claim.storage_ref,
        )
        .unwrap();
        let store = js.get_object_store("READY").await.unwrap();
        let mut changed = b"changed".as_slice();
        store.put(name.as_str(), &mut changed).await.unwrap();
        assert!(matches!(
            self.supervisor.publish(self.signature).await,
            Err(SessionRouteError::Attestation)
        ));
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));
        js.delete_object_store("READY").await.unwrap();
        js.create_object_store(Config {
            bucket: "READY".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        assert!(self.supervisor.publish(self.signature).await.is_err());
    }
}
