mod grants;

use std::time::Instant;

use async_nats::jetstream::{Context, object_store::Config};
use ed25519_dalek::{Signer, SigningKey};
use rand_core::OsRng;
use sha2::{Digest as _, Sha256};
use tokio::sync::watch;
use trogon_key_management::test_support::TestAdmission;
use trogon_nats::jetstream::ClaimBucket;

use super::super::attestation::tests::Lease;
use super::{history::History, plan, *};

pub(super) struct LaunchOwner {
    launch: ReadyLaunch,
    live: watch::Sender<bool>,
    deadline: Instant,
}

impl ReadyLaunchAuthority for LaunchOwner {
    type Lease = Lease;

    async fn authorize(
        &self,
        tenant: &TenantAccount,
        key: &SessionKey,
        attempt: &str,
    ) -> Result<Option<(ReadyLaunch, Lease)>, SessionRouteError> {
        if tenant != &self.launch.tenant || key != &self.launch.key || attempt != self.launch.attempt {
            return Ok(None);
        }
        Ok(Some((
            self.launch.clone(),
            Lease {
                live: self.live.subscribe(),
                deadline: self.deadline,
            },
        )))
    }
}

type Routes = SessionRoutes<JetStreamReadyEvidenceReader, LaunchOwner>;

pub(super) struct ManagedSession {
    guest: Option<ManagedComponent>,
    js: Context,
    pub(super) history: History,
    digest: wire::Digest,
    supervisor: Arc<SupervisorReady>,
    signature: ed25519_dalek::Signature,
}

impl ManagedSession {
    pub(super) async fn start(
        js: &Context,
        tenant: &TenantAccount,
        project: &str,
        route: ResolvedModelRoute,
        provider: ProviderConnectionHistory,
        guest: Option<ManagedComponent>,
    ) -> (Self, Routes) {
        let (admission, command, plan) = plan::managed(project, route);
        let mut history = History::create(js, tenant, admission, &command).await;
        let started = history.start().await;
        let namespace = history.key.namespace().clone();
        js.create_object_store(Config {
            bucket: "READY".into(),
            ..Default::default()
        })
        .await
        .unwrap();
        let bucket = || ClaimBucket::new("READY").unwrap();
        let writer = || JetStreamReadyEvidencePublisher::bind(js, bucket(), tenant.clone(), namespace.clone());
        let reader = JetStreamReadyEvidenceReader::bind(js, bucket(), tenant.clone(), namespace.clone())
            .await
            .unwrap();
        let signer = SigningKey::generate(&mut OsRng);
        let key = AttemptConfirmationKey::generate().unwrap();
        let launch = ReadyLaunch {
            tenant: tenant.clone(),
            key: history.key.clone(),
            attempt: "attempt".into(),
            execution_subject: "supervisor".into(),
            start_digest: Sha256::digest(started).into(),
            host_artifact_digest: Sha256::digest(b"host").into(),
            supervisor_artifact_digest: Sha256::digest(b"supervisor").into(),
            product_artifact_digest: *guest
                .as_ref()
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
            LaunchOwner {
                launch,
                live: watch::channel(true).0,
                deadline: Instant::now() + Duration::from_secs(60),
            },
        );
        (
            Self {
                guest,
                js: js.clone(),
                history,
                digest,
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
        self.history.ready(claim).await;
    }

    pub(super) async fn verify(&self, routes: &Routes) -> Result<VerifiedReadyRoute, SessionRouteError> {
        routes
            .verify_ready(
                &self.history.runtime,
                &self.history.caller,
                &self.history.key,
                "attempt",
                &self.digest,
            )
            .await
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
                    "attempt",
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
        routes.launches.live.send_replace(false);
        assert!(matches!(self.verify(routes).await, Err(SessionRouteError::Attestation)));
        routes.launches.live.send_replace(true);
    }

    pub(super) async fn check_grants(
        &self,
        routes: &Arc<Routes>,
        custody: &SessionCustody,
        revoke: impl Future<Output = ()>,
    ) {
        grants::check_grants(self, routes, custody, revoke).await;
    }

    pub(super) async fn check_changed_evidence(&self, js: &Context, routes: &Routes) {
        let claim = self.supervisor.publish(self.signature).await.unwrap();
        let name = ready_evidence_object_name(
            &ClaimBucket::new("READY").unwrap(),
            &routes.tenant,
            &self.history.key,
            "attempt",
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
