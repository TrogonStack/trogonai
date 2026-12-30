use std::{
    convert::Infallible,
    num::NonZeroU32,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use super::super::{
    ApprovedLaunch, AttemptApprovals, EndCommandPins, GrantError, HandoffReady, IssuedExecutionCommand, IssuedLaunch,
    StartCommandPins, SupervisedAttempt, SupervisorReady,
};
use super::managed::Broker;
use async_nats::jetstream;
use buffa::{Message, MessageName};

use tokio::sync::watch;
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{
    AppendStreamRequest, CommandId, Event, EventId, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_key_custody::session_invalidation::SessionHolderWatermark;
use trogon_key_management::{
    KeyPurpose, KeyRef, TenantId,
    test_support::{InMemoryKeyManagement, TestAdmission},
};
use trogon_nats::NatsToken;
use trogon_sealing::{
    DataKeyRef, Generation, SealingKeySet, SealingKeySource, SealingUnits, SeriesId, ShareWraps, StreamName,
};
use trogon_session_plan::{ManagedPlanAdmission, RegisteredPlanDecoder};
use trogon_session_store::{
    KeyManagementSealing, SealedSessionFactCodec, SessionDataKeyRef, SessionError, SessionFactCodec,
    SessionFactContext, SessionKey, SessionKeyWrap, SessionRuntime, SessionSealingKeySet, SessionSealingKeySource,
    SessionStreamProfile, SessionSubjectResolver, wire,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::provider_connection::session_writer::ManagedSessionFactCodec;

use super::{
    TenantAccount,
    plan::{self, Owners, host_artifact_ref},
};

pub(super) type Store = JetStreamStore<SessionSubjectResolver>;
type LocalCodec = SealedSessionFactCodec<KeyManagementSealing<TrustedKeys, InMemoryKeyManagement>>;
type LeasedCodec = ManagedSessionFactCodec<SessionHolderWatermark>;
/// Dispatches local in-memory sealing or an optional Ready-pair leased creator codec.
pub(super) enum Codec {
    Local(LocalCodec),
    Leased(Arc<LeasedCodec>, Arc<InMemoryKeyManagement>),
}

impl Codec {
    pub(super) fn stream_name(&self) -> &'static str {
        match self {
            Self::Local(_) => SESSION_STREAM,
            Self::Leased(..) => trogon_secrets_client::SESSION_EVENTS_STORE,
        }
    }
}

impl SessionFactCodec for Codec {
    type Error = std::io::Error;

    async fn seal(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
        original_plaintext: &[u8],
    ) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Local(codec) => codec
                .seal(key, event_id, event_type, original_plaintext)
                .await
                .map_err(std::io::Error::other),
            Self::Leased(codec, _) => codec
                .seal(key, event_id, event_type, original_plaintext)
                .await
                .map_err(std::io::Error::other),
        }
    }

    async fn open(
        &self,
        key: &SessionKey,
        event_id: EventId,
        event_type: &str,
        envelope: &[u8],
    ) -> Result<Vec<u8>, Self::Error> {
        match self {
            Self::Local(codec) => codec
                .open(key, event_id, event_type, envelope)
                .await
                .map_err(std::io::Error::other),
            Self::Leased(codec, _) => codec
                .open(key, event_id, event_type, envelope)
                .await
                .map_err(std::io::Error::other),
        }
    }
}

pub(super) const SESSION_STREAM: &str = "PROVIDER_SESSION_HISTORY";
pub(super) const SESSION_SNAPSHOTS: &str = "PROVIDER_SESSION_SNAPSHOTS";

mod supervisor_loss_tests;

enum Schedule {
    Local {
        _owner: watch::Sender<bool>,
    },
    Broker {
        pins: StartCommandPins,
        revision: u64,
        live: watch::Receiver<bool>,
    },
}

fn expiry() -> u64 {
    (SystemTime::now() + super::AUTHORITY_LIFETIME)
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis()
        .try_into()
        .unwrap()
}

pub(super) struct History {
    pub(super) runtime: Arc<SessionRuntime<Store, ManagedPlanAdmission<Owners>, Codec>>,
    pub(super) key: SessionKey,
    pub(super) caller: SubjectPrincipal,
    store: Arc<Store>,
    pub(super) codec: Arc<Codec>,
    pub(super) admission: Arc<ManagedPlanAdmission<Owners>>,
    pub(super) execution: SupervisedAttempt<Store, Owners, Codec>,
    pub(super) handoff: Option<HandoffReady>,
    pub(super) owners: Arc<Owners>,
    schedule: Schedule,
    head: StreamPosition,
    plan_digest: wire::Digest,
}

impl History {
    pub(super) async fn create(
        js: &jetstream::Context,
        tenant: &TenantAccount,
        owners: Arc<Owners>,
        command: &wire::CreateSession,
        broker: Option<&Broker>,
    ) -> Self {
        let namespace = NatsToken::new("workspace").unwrap();
        let key = SessionKey::new(namespace.clone(), &command.session_id).unwrap();
        let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
        let codec = Arc::new(
            match broker {
                Some(broker) => broker.creator_codec().await,
                None => None,
            }
            .unwrap_or_else(|| Codec::Local(sealed_codec(tenant, SESSION_STREAM))),
        );
        let name = codec.stream_name();
        // One account-level history stream and snapshot bucket serve every Session in the fixture.
        let stream = js
            .get_or_create_stream(jetstream::stream::Config {
                name: name.into(),
                subjects: vec![format!("{namespace}.session.sessions.>")],
                allow_atomic_publish: true,
                storage: jetstream::stream::StorageType::File,
                retention: jetstream::stream::RetentionPolicy::Limits,
                max_messages: 1024,
                max_bytes: 4 * 1024 * 1024,
                max_message_size: 262144,
                discard: jetstream::stream::DiscardPolicy::New,
                deny_delete: true,
                deny_purge: true,
                num_replicas: 1,
                ..Default::default()
            })
            .await
            .unwrap();
        let snapshots = match js.get_key_value(SESSION_SNAPSHOTS).await {
            Ok(store) => store,
            Err(_) => js
                .create_key_value(jetstream::kv::Config {
                    bucket: SESSION_SNAPSHOTS.into(),
                    ..Default::default()
                })
                .await
                .unwrap(),
        };
        let resolver = SessionSubjectResolver::new(SessionStreamProfile::new(name, namespace, 1).unwrap());
        let store = Arc::new(JetStreamStore::builder(js.clone(), stream, snapshots).with_subject_resolver(resolver));
        let admission = Arc::new(
            ManagedPlanAdmission::new(RegisteredPlanDecoder::managed_primary_contract(), owners.clone()).unwrap(),
        );
        let runtime = SessionRuntime::new(store.clone(), admission.clone(), codec.clone());
        let head = runtime
            .create_session(&caller, &key, CommandId::new(Uuid::new_v4()), &command.encode_to_vec())
            .await
            .unwrap();
        let mut start = wire::StartExecutionAttempt {
            session_id: key.session_id().into(),
            execution_attempt_id: plan::ATTEMPT_ID.into(),
            session_execution_plan_digest: command.execution_plan.plan_digest.clone(),
            attempt_number: 1,
            authenticated_remote_subject: Some(plan::REMOTE_SUBJECT.into()),
            host_artifact_ref: host_artifact_ref().into(),
            ..Default::default()
        };
        start.started_at.get_or_insert_default().seconds = 1;
        let (execution, schedule) = if let Some(broker) = broker {
            let scheduler = AttemptApprovals::open(&broker.scheduler().await, tenant.clone())
                .await
                .unwrap();
            let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
                .await
                .unwrap();
            let pins = StartCommandPins {
                tenant: tenant.clone(),
                key: key.clone(),
                attempt: plan::ATTEMPT_ID.into(),
                caller: plan::launch_owner(),
                original: start.encode_to_vec(),
            };
            assert!(reader.watch_start(pins.clone()).await.is_err());
            let revision = scheduler.approve_start(&pins, expiry()).await.unwrap();
            let approval = reader.watch_start(pins.clone()).await.unwrap();
            let live = approval.live.clone();
            let execution =
                SupervisedAttempt::from_approval(store.clone(), owners.clone(), codec.clone(), tenant, approval)
                    .unwrap();
            (execution, Schedule::Broker { pins, revision, live })
        } else {
            let (owner, live) = watch::channel(true);
            let launch = IssuedLaunch {
                tenant: tenant.clone(),
                key: key.clone(),
                caller: plan::launch_owner(),
                start: IssuedExecutionCommand::bind(
                    start.encode_to_vec(),
                    live,
                    Instant::now() + super::AUTHORITY_LIFETIME,
                )
                .unwrap(),
            };
            (
                SupervisedAttempt::new(store.clone(), owners.clone(), codec.clone(), launch),
                Schedule::Local { _owner: owner },
            )
        };
        Self {
            runtime: Arc::new(runtime),
            key,
            caller,
            store,
            codec,
            admission,
            execution,
            handoff: None,
            owners,
            schedule,
            head,
            plan_digest: command.execution_plan.plan_digest.as_option().unwrap().clone(),
        }
    }

    pub(super) fn set_sealing_admission(&self, admission: TestAdmission) {
        let kms = match &*self.codec {
            Codec::Local(codec) => codec.authority().kms(),
            Codec::Leased(_, kms) => kms.as_ref(),
        };
        kms.set_admission(admission).unwrap();
    }

    /// Starts the fixture attempt through the authorized Session command path.
    /// Returns the digest of the exact STARTED plaintext sealed by the runtime.
    pub(super) async fn start(&mut self) -> [u8; 32] {
        let (head, digest) = self.execution.start().await.unwrap();
        self.head = head;
        digest
    }

    pub(super) async fn ready(
        &mut self,
        claim: wire::ClaimCheck,
        launch: ApprovedLaunch,
        supervisor: Arc<SupervisorReady>,
    ) {
        let mut command = wire::MarkExecutionAttemptReady {
            session_id: self.key.session_id().into(),
            execution_attempt_id: plan::ATTEMPT_ID.into(),
            ready_at: Default::default(),
            ready_attestation_ref: claim.into(),
        };
        command.ready_at.get_or_insert_default().seconds = 2;
        let original = command.encode_to_vec();
        assert!(matches!(
            self.execution.mark_ready(&original).await,
            Err(SessionError::SourceChanged)
        ));
        let mut wrong_tenant = launch.clone();
        let expected = launch.launch.clone();
        wrong_tenant.launch.tenant = TenantAccount::parse(&nkeys::KeyPair::new_account().public_key()).unwrap();
        assert!(self.execution.register_ready(wrong_tenant, supervisor.clone()).is_err());
        self.execution
            .register_ready(launch.clone(), supervisor.clone())
            .unwrap();
        assert!(self.execution.register_ready(launch, supervisor).is_err());
        command
            .ready_attestation_ref
            .get_or_insert_default()
            .storage_ref
            .get_or_insert_default()
            .value
            .push('x');
        assert!(matches!(
            self.execution.mark_ready(&command.encode_to_vec()).await,
            Err(SessionError::Admission(_))
        ));
        match self.schedule {
            Schedule::Broker { .. } => {
                let (head, handoff) = self.execution.mark_ready_for_handoff(&original).await.unwrap();
                assert!(matches!(
                    handoff.supervisor_for(&self.caller, &expected),
                    Err(GrantError::Denied)
                ));
                assert!(handoff.supervisor_for(&plan::launch_owner(), &expected).is_ok());
                self.head = head;
                self.handoff = Some(handoff);
            }
            Schedule::Local { .. } => {
                assert!(matches!(
                    self.execution.mark_ready_for_handoff(&original).await,
                    Err(SessionError::SourceChanged)
                ));
                self.head = self.execution.mark_ready(&original).await.unwrap();
            }
        }
    }

    pub(super) async fn terminate_attempt(&self, broker: &Broker, launch: &super::super::ReadyLaunch) {
        let mut command = wire::EndExecutionAttempt {
            session_id: self.key.session_id().into(),
            execution_attempt_id: plan::ATTEMPT_ID.into(),
            outcome: wire::AttemptOutcome::ATTEMPT_OUTCOME_TERMINATED.into(),
            ..Default::default()
        };
        command.ended_at.get_or_insert_default().seconds = 4;
        let Schedule::Broker { pins, revision, live } = &self.schedule else {
            panic!("retirement requires an authenticated scheduler");
        };
        let tenant = &pins.tenant;
        let scheduler = AttemptApprovals::open(&broker.scheduler().await, tenant.clone())
            .await
            .unwrap();
        let observer = AttemptApprovals::open(&broker.exit_observer().await, tenant.clone())
            .await
            .unwrap();
        let reader = AttemptApprovals::open(&broker.approval_reader().await, tenant.clone())
            .await
            .unwrap();
        scheduler.revoke_start(pins, *revision).await.unwrap();
        let mut live = live.clone();
        tokio::time::timeout(Duration::from_secs(5), live.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(!*live.borrow());
        assert!(matches!(self.execution.start().await, Err(SessionError::Admission(_))));
        assert!(scheduler.approve_start(pins, expiry()).await.is_err());

        let end = EndCommandPins {
            tenant: tenant.clone(),
            key: self.key.clone(),
            attempt: plan::ATTEMPT_ID.into(),
            caller: plan::launch_owner(),
            original: command.encode_to_vec(),
        };
        let (_owner, live) = watch::channel(true);
        let local =
            IssuedExecutionCommand::bind(end.original.clone(), live, Instant::now() + super::AUTHORITY_LIFETIME)
                .unwrap();
        assert!(matches!(
            self.execution.end(&local).await,
            Err(SessionError::SourceChanged)
        ));
        assert!(reader.watch_end(end.clone()).await.is_err());
        let revision = observer.approve_end(&end, expiry()).await.unwrap();
        let mut exit = reader.watch_end(end.clone()).await.unwrap();
        let handoff = self.handoff.as_ref().unwrap();
        assert!(handoff.supervisor_for(&pins.caller, launch).is_ok());
        self.execution.end_approved(&exit).await.unwrap();
        assert!(matches!(
            handoff.supervisor_for(&pins.caller, launch),
            Err(GrantError::Revoked)
        ));
        self.execution.end_approved(&exit).await.unwrap();
        observer.revoke_end(&end, revision).await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), exit.live.changed())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            self.execution.end_approved(&exit).await,
            Err(SessionError::Admission(_))
        ));
    }

    async fn write(
        &self,
        attempt: &str,
        digest: &wire::Digest,
        command: &wire::StartAssistantMessage,
    ) -> Result<StreamPosition, SessionError> {
        self.runtime
            .start_assistant_message(&self.caller, &self.key, attempt, digest, &command.encode_to_vec())
            .await
    }

    async fn prompt(&self, turn: &str, text: &str) -> Result<StreamPosition, SessionError> {
        let mut message = wire::CanonicalMessage {
            message_id: Uuid::new_v4().to_string(),
            role: wire::MessageRole::User.into(),
            content: vec![wire::ContentBlock {
                kind: Some(wire::content_block::Kind::Text(text.to_owned())),
                ..Default::default()
            }],
            ..Default::default()
        };
        message.created_at.get_or_insert_default().seconds = 3;
        let command = wire::RecordUserMessage {
            session_id: self.key.session_id().into(),
            turn_id: turn.into(),
            message: message.into(),
        };
        self.runtime
            .record_user_message(
                &self.caller,
                &self.key,
                plan::ATTEMPT_ID,
                &self.plan_digest,
                &command.encode_to_vec(),
            )
            .await
    }

    pub(super) async fn write_turns(&mut self, model: &str) {
        let mut command = wire::StartAssistantMessage {
            session_id: self.key.session_id().into(),
            turn_id: "same-grant".into(),
            message_id: Uuid::new_v4().to_string(),
            model: model.to_owned(),
            ..Default::default()
        };
        let mut wrong = self.plan_digest.clone();
        wrong.value[0] ^= 1;
        for (attempt, digest) in [("another", &self.plan_digest), (plan::ATTEMPT_ID, &wrong)] {
            assert!(matches!(
                self.write(attempt, digest, &command).await,
                Err(SessionError::SourceChanged)
            ));
        }
        for mutation in 0..3 {
            let mut invalid = command.clone();
            match mutation {
                0 => invalid.turn_id = "denied".into(),
                1 => invalid.model = "openai/other".into(),
                _ => invalid.settings.get_or_insert_default().max_output_tokens = Some(1),
            }
            assert!(matches!(
                self.write(plan::ATTEMPT_ID, &self.plan_digest, &invalid).await,
                Err(SessionError::Admission(_))
            ));
        }
        assert!(matches!(
            self.prompt("no-input", "test").await,
            Err(SessionError::Admission(_))
        ));
        self.prompt(&command.turn_id, "test").await.unwrap();
        self.head = self.write(plan::ATTEMPT_ID, &self.plan_digest, &command).await.unwrap();
        assert_eq!(
            self.write(plan::ATTEMPT_ID, &self.plan_digest, &command).await.unwrap(),
            self.head
        );
        command.message_id = Uuid::new_v4().to_string();
        assert!(matches!(
            self.write(plan::ATTEMPT_ID, &self.plan_digest, &command).await,
            Err(SessionError::AssistantMessageConflict)
        ));
        for turn in [
            "cross-grant",
            "host",
            "host-withdraw",
            "host-interrupt",
            "complete",
            "recover",
            "restart",
            "oversize",
            "cancelled",
            "withdraw",
            "dispatch",
            "wrong-media",
            "interrupted",
            "revoked",
            "unauthorized",
            "rotated",
            "connection-revocation",
            "no-input",
        ] {
            if turn != "no-input" {
                let text = if matches!(
                    turn,
                    "host"
                        | "host-withdraw"
                        | "host-interrupt"
                        | "complete"
                        | "withdraw"
                        | "recover"
                        | "restart"
                        | "oversize"
                ) {
                    "hello"
                } else {
                    "test"
                };
                self.prompt(turn, text).await.unwrap();
            }
            command.turn_id = turn.into();
            command.message_id = Uuid::new_v4().to_string();
            self.head = self.write(plan::ATTEMPT_ID, &self.plan_digest, &command).await.unwrap();
        }
    }

    pub(super) async fn cancel(&mut self) {
        self.head = self
            .runtime
            .verify_ready_attempt(&self.caller, &self.key, plan::ATTEMPT_ID, &self.plan_digest)
            .await
            .unwrap()
            .unwrap();
        self.append(wire::SessionCancelled {
            session_id: self.key.session_id().into(),
            reason: wire::SessionCancellationReason::SESSION_CANCELLATION_REASON_POLICY.into(),
            ..Default::default()
        })
        .await;
    }

    /// Raw sealed append for tests that must inject malformed or out-of-band facts.
    /// Prefer [`Self::start`] / [`Self::ready`] for the authorized attempt lifecycle.
    pub(super) async fn append<T: Message + MessageName>(&mut self, fact: T) -> Vec<u8> {
        let bytes = fact.encode_to_vec();
        let id = CommandId::new(Uuid::new_v4()).event_id(0);
        let event = Event {
            id,
            r#type: T::FULL_NAME.into(),
            content: self.codec.seal(&self.key, id, T::FULL_NAME, &bytes).await.unwrap(),
            headers: Headers::empty(),
        };
        self.head = self
            .store
            .append_stream(AppendStreamRequest {
                stream_id: &self.key,
                stream_write_precondition: StreamWritePrecondition::At(self.head),
                events: vec![event],
            })
            .await
            .unwrap()
            .stream_position;
        bytes
    }
}

// Pin one generation independently of the stored envelope. KeyManagementSealing checks
// the requested series, generation and wrapping key against this selection on every open.
pub(super) struct TrustedKeys(SessionSealingKeySet);

impl SessionSealingKeySource for TrustedKeys {
    type Error = Infallible;

    async fn current_key(&self, _: &SessionFactContext) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }

    async fn stored_key(
        &self,
        _: &SessionFactContext,
        _: &SessionDataKeyRef,
        _: &[SessionKeyWrap],
    ) -> Result<SessionSealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }
}

fn ephemeral_kms(tenant: &TenantAccount) -> (InMemoryKeyManagement, KeyRef) {
    let kms = InMemoryKeyManagement::default();
    let key = KeyRef::new(Uuid::new_v4().to_string()).unwrap();
    let mut material = Zeroizing::new([0u8; 32]);
    aws_lc_rs::rand::fill(material.as_mut_slice()).unwrap();
    kms.install_key(
        key.clone(),
        TenantId::new(tenant.as_str()).unwrap(),
        KeyPurpose::new("sealing").unwrap(),
        material,
    )
    .unwrap();
    (kms, key)
}

fn sealed_codec(tenant: &TenantAccount, stream: &str) -> LocalCodec {
    let (kms, key) = ephemeral_kms(tenant);
    let keys = SessionSealingKeySet::new(format!("{tenant}.{stream}"), NonZeroU32::MIN, vec![key]).unwrap();
    let authority = KeyManagementSealing::new(TrustedKeys(keys), kms);
    LocalCodec::new(authority, tenant.as_str(), stream).unwrap()
}

pub(super) struct JournalKeys(SealingKeySet);

impl SealingKeySource for JournalKeys {
    type Error = Infallible;

    async fn current_key(&self, _: &SeriesId, _: SealingUnits) -> Result<SealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }

    async fn stored_key(&self, _: &DataKeyRef, _: &ShareWraps) -> Result<SealingKeySet, Self::Error> {
        Ok(self.0.clone())
    }
}

pub(super) fn sealing_authority(
    tenant: &TenantAccount,
    stream: &str,
) -> trogon_sealing::KeyManagementSealing<JournalKeys, InMemoryKeyManagement> {
    let (kms, key) = ephemeral_kms(tenant);
    let series = SeriesId::new(
        tenant.as_str().parse().unwrap(),
        StreamName::new(stream).unwrap().into(),
    );
    let keys = SealingKeySet::new(series, Generation::new(1).unwrap(), vec![key]).unwrap();
    trogon_sealing::KeyManagementSealing::new(JournalKeys(keys), kms)
}
