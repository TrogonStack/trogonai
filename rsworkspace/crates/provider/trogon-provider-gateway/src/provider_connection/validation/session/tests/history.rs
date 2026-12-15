use std::{io, sync::Arc};

use async_nats::jetstream;
use buffa::{Message, MessageName};
use sha2::{Digest as _, Sha256};
use trogon_decider_nats::JetStreamStore;
use trogon_decider_runtime::{
    AppendStreamRequest, CommandId, Event, EventId, Headers, StreamAppend, StreamPosition, StreamWritePrecondition,
};
use trogon_identity_types::SubjectPrincipal;
use trogon_nats::NatsToken;
use trogon_session_plan::ManagedPlanAdmission;
use trogon_session_store::{
    SessionFactCodec, SessionKey, SessionRuntime, SessionStreamProfile, SessionSubjectResolver, wire,
};
use uuid::Uuid;

use super::plan::Owners;

type Store = JetStreamStore<SessionSubjectResolver>;

pub(super) struct History {
    pub(super) runtime: Arc<SessionRuntime<Store, ManagedPlanAdmission<Owners>, FixtureCodec>>,
    pub(super) key: SessionKey,
    pub(super) caller: SubjectPrincipal,
    store: Arc<Store>,
    head: StreamPosition,
    plan_digest: wire::Digest,
}

impl History {
    pub(super) async fn create(
        js: &jetstream::Context,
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
        let runtime = SessionRuntime::new(store.clone(), Arc::new(admission), Arc::new(FixtureCodec));
        let head = runtime
            .create_session(&caller, &key, CommandId::new(Uuid::new_v4()), &command.encode_to_vec())
            .await
            .unwrap();
        Self {
            runtime: Arc::new(runtime),
            key,
            caller,
            store,
            head,
            plan_digest: command.execution_plan.plan_digest.as_option().unwrap().clone(),
        }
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

    async fn append<T: Message + MessageName>(&mut self, fact: T) -> Vec<u8> {
        let bytes = fact.encode_to_vec();
        let id = CommandId::new(Uuid::new_v4()).event_id(0);
        let event = Event {
            id,
            r#type: T::FULL_NAME.into(),
            content: FixtureCodec.seal(&self.key, id, T::FULL_NAME, &bytes).await.unwrap(),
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

// Preserve the exact plaintext while making cross-session or cross-event
// substitutions observable in this test store.
pub(super) struct FixtureCodec;

impl SessionFactCodec for FixtureCodec {
    type Error = io::Error;

    async fn seal(&self, key: &SessionKey, id: EventId, kind: &str, plain: &[u8]) -> io::Result<Vec<u8>> {
        let mut envelope = format!("{key}\0{id}\0{kind}\0").into_bytes();
        envelope.extend_from_slice(plain);
        Ok(envelope)
    }

    async fn open(&self, key: &SessionKey, id: EventId, kind: &str, sealed: &[u8]) -> io::Result<Vec<u8>> {
        sealed
            .strip_prefix(format!("{key}\0{id}\0{kind}\0").as_bytes())
            .map(ToOwned::to_owned)
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }
}
