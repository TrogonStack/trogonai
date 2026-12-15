use std::{convert::Infallible, num::NonZeroU32, sync::Arc};

use async_nats::jetstream;
use buffa::{Message, MessageName};
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{
    AppendStreamRequest, CommandId, Event, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_key_management::{
    KeyPurpose, KeyRef, TenantId,
    test_support::{InMemoryKeyManagement, TestAdmission},
};
use trogon_nats::NatsToken;
use trogon_session_plan::ManagedPlanAdmission;
use trogon_session_store::{
    KeyManagementSealing, SealedSessionFactCodec, SessionDataKeyRef, SessionFactCodec, SessionFactContext, SessionKey,
    SessionKeyWrap, SessionRuntime, SessionSealingKeySet, SessionSealingKeySource, SessionStreamProfile,
    SessionSubjectResolver, wire,
};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{TenantAccount, plan::Owners};

type Store = JetStreamStore<SessionSubjectResolver>;
type Codec = SealedSessionFactCodec<KeyManagementSealing<TrustedKeys, InMemoryKeyManagement>>;

pub(super) struct History {
    pub(super) runtime: Arc<SessionRuntime<Store, ManagedPlanAdmission<Owners>, Codec>>,
    pub(super) key: SessionKey,
    pub(super) caller: SubjectPrincipal,
    store: Arc<Store>,
    codec: Arc<Codec>,
    head: StreamPosition,
    plan_digest: wire::Digest,
}

impl History {
    pub(super) async fn create(
        js: &jetstream::Context,
        tenant: &TenantAccount,
        admission: ManagedPlanAdmission<Owners>,
        command: &wire::CreateSession,
    ) -> Self {
        let namespace = NatsToken::new("workspace").unwrap();
        let key = SessionKey::new(namespace.clone(), &command.session_id).unwrap();
        let caller = SubjectPrincipal::from_tokens("person", "fixture").unwrap();
        let name = "PROVIDER_SESSION_HISTORY";
        let stream = js
            .create_stream(jetstream::stream::Config {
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
        let snapshots = js
            .create_key_value(jetstream::kv::Config {
                bucket: "PROVIDER_SESSION_SNAPSHOTS".into(),
                ..Default::default()
            })
            .await
            .unwrap();
        let resolver = SessionSubjectResolver::new(SessionStreamProfile::new(name, namespace, 1).unwrap());
        let store = Arc::new(JetStreamStore::builder(js.clone(), stream, snapshots).with_subject_resolver(resolver));
        let codec = Arc::new(sealed_codec(tenant, name));
        let runtime = SessionRuntime::new(store.clone(), Arc::new(admission), codec.clone());
        let head = runtime
            .create_session(&caller, &key, CommandId::new(Uuid::new_v4()), &command.encode_to_vec())
            .await
            .unwrap();
        Self {
            runtime: Arc::new(runtime),
            key,
            caller,
            store,
            codec,
            head,
            plan_digest: command.execution_plan.plan_digest.as_option().unwrap().clone(),
        }
    }

    pub(super) fn set_sealing_admission(&self, admission: TestAdmission) {
        self.codec.authority().kms().set_admission(admission).unwrap();
    }

    pub(super) async fn start(&mut self) -> Vec<u8> {
        let mut fact = wire::ExecutionAttemptStarted {
            session_id: self.key.session_id().into(),
            execution_attempt_id: "attempt".into(),
            session_execution_plan_digest: self.plan_digest.clone().into(),
            attempt_number: 1,
            authenticated_remote_subject: Some("supervisor".into()),
            host_artifact_ref: wire::ClaimCheck {
                storage_ref: wire::StorageLocator {
                    value: "fixture-host".into(),
                }
                .into(),
                digest: wire::Digest {
                    algorithm: "sha256".into(),
                    value: Sha256::digest(b"host").to_vec(),
                }
                .into(),
            }
            .into(),
            ..Default::default()
        };
        fact.started_at.get_or_insert_default().seconds = 1;
        self.append(fact).await
    }

    pub(super) async fn ready(&mut self, claim: wire::ClaimCheck) {
        let mut fact = wire::ExecutionAttemptReady {
            session_id: self.key.session_id().into(),
            execution_attempt_id: "attempt".into(),
            ready_at: Default::default(),
            ready_attestation_ref: claim.into(),
        };
        fact.ready_at.get_or_insert_default().seconds = 2;
        self.append(fact).await;
    }

    pub(super) async fn cancel(&mut self) {
        self.append(wire::SessionCancelled {
            session_id: self.key.session_id().into(),
            reason: wire::SessionCancellationReason::SESSION_CANCELLATION_REASON_POLICY.into(),
            ..Default::default()
        })
        .await;
    }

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

fn sealed_codec(tenant: &TenantAccount, stream: &str) -> Codec {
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
    let keys = SessionSealingKeySet::new(format!("{tenant}.{stream}"), NonZeroU32::MIN, vec![key]).unwrap();
    let authority = KeyManagementSealing::new(TrustedKeys(keys), kms);
    SealedSessionFactCodec::new(authority, tenant.as_str(), stream).unwrap()
}
