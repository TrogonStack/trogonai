use std::error::Error;
use std::future::Future;

use async_nats::jetstream::{self, kv};
use trogon_decider::Evolve as _;
use trogon_decider_nats::{
    JetStreamStore, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectState, ensure_bucket, ensure_stream,
    require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{
    EventDecodeOutcome, ReadFrom, ReadStreamRequest, StreamAppend, StreamEvent, StreamPosition, StreamRead,
};
use trogonai_proto::connections::types::v1alpha1::{CredentialResourceParent, credential_resource_parent};
use trogonai_proto::secrets::credentials::state::v1alpha1::Credential;
use trogonai_proto::secrets::credentials::v1alpha1::{CredentialKind, CredentialLifecycle, CredentialPurpose};
use trogonai_proto::secrets::v1alpha1::SecretRef;

use super::codec::CredentialHistoryEvent;
use super::error::CredentialHistoryStoreError;
use super::state::{CredentialHistoryState, is_valid_resource_parent, is_valid_secret_ref};

/// JetStream stream holding the native credential histories.
pub const CREDENTIAL_HISTORY_STREAM: &str = "SECRETS_CREDENTIAL_HISTORY";
/// Subject prefix for native credential history events.
pub const CREDENTIAL_HISTORY_SUBJECT_PREFIX: &str = "secrets.credentials.v1";
/// KV bucket holding credential history snapshots.
pub const CREDENTIAL_HISTORY_SNAPSHOT_BUCKET: &str = "SECRETS_CREDENTIAL_HISTORY_SNAPSHOTS";

/// Stream and bucket names plus the custody namespace of one history adapter.
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialHistoryStoreConfig {
    pub stream: String,
    pub snapshot_bucket: String,
    pub resource_parent: CredentialResourceParent,
}

impl CredentialHistoryStoreConfig {
    /// Uses the default stream and bucket names for `resource_parent`.
    pub fn new(resource_parent: CredentialResourceParent) -> Self {
        Self {
            stream: CREDENTIAL_HISTORY_STREAM.to_owned(),
            snapshot_bucket: CREDENTIAL_HISTORY_SNAPSHOT_BUCKET.to_owned(),
            resource_parent,
        }
    }
}

/// The folded state of one credential and the stream position it was read at.
#[derive(Clone, Debug, PartialEq)]
pub struct CredentialHistorySnapshot {
    pub state: CredentialHistoryState,
    pub revision: Option<StreamPosition>,
    pub stream_id: String,
}

impl CredentialHistorySnapshot {
    /// Returns the present credential, if any.
    pub fn present(&self) -> Option<&Credential> {
        self.state.present()
    }

    /// Returns the stream revision as a plain integer, if the stream exists.
    pub fn revision_u64(&self) -> Option<u64> {
        self.revision.map(StreamPosition::as_u64)
    }
}

/// The authoritative facts a caller may use before reading token material.
#[derive(Clone, Debug, PartialEq)]
pub struct RefreshAdmission {
    pub secret_ref: SecretRef,
    pub resource_parent: CredentialResourceParent,
    pub bundle_generation: u64,
    pub last_fence: u64,
    pub current_version: trogonai_proto::secrets::v1alpha1::SecretVersionRef,
}

/// Reads native credential history before any token material is read.
pub trait CredentialHistoryRead: Send + Sync {
    /// Error raised when the history cannot answer.
    type Error: Error + Send + Sync + 'static;

    /// Loads and folds one credential history.
    fn load(
        &self,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<CredentialHistorySnapshot, Self::Error>> + Send;

    /// Admits an ordinary refresh from folded state alone, before a caller
    /// reads the sealed token set.
    fn admit_refresh(
        &self,
        secret_ref: &SecretRef,
    ) -> impl Future<Output = Result<RefreshAdmission, Self::Error>> + Send;
}

/// Resolves native credential history streams onto their custody namespace.
#[derive(Clone, Debug)]
pub struct CredentialHistorySubjects {
    scope: SubjectScope,
}

impl CredentialHistorySubjects {
    /// Creates the resolver over the native credential history subject subtree.
    pub fn new() -> Result<Self, trogon_decider_nats::SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(CREDENTIAL_HISTORY_SUBJECT_PREFIX)?,
        })
    }
}

impl StreamSubjectResolver<str> for CredentialHistorySubjects {
    type Error = CredentialHistoryStoreError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        if stream_id.is_empty()
            || stream_id
                .split('.')
                .any(|token| token.is_empty() || token.contains(['*', '>', '\t', '\n', '\r', ' ']))
        {
            return Err(CredentialHistoryStoreError::InvalidStreamId(stream_id.to_owned()));
        }
        let subject = StreamSubject::new(format!("{}{stream_id}", self.scope.as_prefix()))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// A native credential history store scoped to one custody resource parent.
#[derive(Clone)]
pub struct CredentialHistoryStore<S> {
    store: S,
    resource_parent: CredentialResourceParent,
}

impl<S> CredentialHistoryStore<S> {
    /// Wraps an existing stream store and its immutable custody parent.
    pub fn new(store: S, resource_parent: CredentialResourceParent) -> Self {
        Self { store, resource_parent }
    }

    /// Returns the custody parent this adapter is scoped to.
    pub fn resource_parent(&self) -> &CredentialResourceParent {
        &self.resource_parent
    }

    /// Returns the underlying stream store.
    pub fn inner(&self) -> &S {
        &self.store
    }
}

impl CredentialHistoryStore<JetStreamStore<CredentialHistorySubjects>> {
    /// Opens or creates the protected credential history stream and snapshots.
    pub async fn open(
        jetstream: jetstream::Context,
        config: CredentialHistoryStoreConfig,
    ) -> Result<Self, CredentialHistoryStoreError> {
        if !is_valid_resource_parent(&config.resource_parent) {
            return Err(CredentialHistoryStoreError::InvalidStreamId(
                "resource parent is invalid".to_owned(),
            ));
        }
        let events = ensure_stream(
            &jetstream,
            jetstream::stream::Config {
                name: config.stream,
                subjects: vec![format!("{CREDENTIAL_HISTORY_SUBJECT_PREFIX}.>")],
                allow_atomic_publish: true,
                deny_delete: true,
                deny_purge: true,
                ..Default::default()
            },
        )
        .await?;
        require_protected_history(&events.cached_info().config)?;
        let snapshots = ensure_bucket(
            &jetstream,
            kv::Config {
                bucket: config.snapshot_bucket,
                ..Default::default()
            },
        )
        .await?;
        let store = JetStreamStore::builder(jetstream, events, snapshots)
            .with_subject_resolver(CredentialHistorySubjects::new()?);
        Ok(Self {
            store,
            resource_parent: config.resource_parent,
        })
    }
}

impl<S> CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    /// Loads and folds one credential history.
    pub async fn load(&self, secret_ref: &SecretRef) -> Result<CredentialHistorySnapshot, CredentialHistoryStoreError> {
        let (snapshot, _) = self.load_with_events(secret_ref).await?;
        Ok(snapshot)
    }

    pub(super) async fn load_with_events(
        &self,
        secret_ref: &SecretRef,
    ) -> Result<(CredentialHistorySnapshot, Vec<StreamEvent>), CredentialHistoryStoreError> {
        let stream_id = credential_history_stream_id(&self.resource_parent, secret_ref)?;
        let response = self
            .store
            .read_stream(ReadStreamRequest {
                stream_id: &stream_id,
                from: ReadFrom::Beginning,
            })
            .await
            .map_err(|error| CredentialHistoryStoreError::Read(error.to_string()))?;
        let mut state = CredentialHistoryState::default();
        for event in &response.events {
            match event
                .decode::<CredentialHistoryEvent>()
                .map_err(|error| CredentialHistoryStoreError::Decode(error.to_string()))?
            {
                EventDecodeOutcome::Decoded(event) => {
                    state = state
                        .evolve(&event)
                        .map_err(|error| CredentialHistoryStoreError::Evolve(error.to_string()))?;
                }
                EventDecodeOutcome::Skipped => {
                    return Err(CredentialHistoryStoreError::UnsupportedEvent);
                }
            }
        }
        if let Some(credential) = state.present()
            && (credential.secret_ref.as_option() != Some(secret_ref)
                || credential.resource_parent.as_option() != Some(&self.resource_parent))
        {
            return Err(CredentialHistoryStoreError::ScopeMismatch);
        }
        Ok((
            CredentialHistorySnapshot {
                state,
                revision: response.current_position,
                stream_id,
            },
            response.events,
        ))
    }

    /// Admits an ordinary refresh from folded state alone.
    ///
    /// This is the deny-before-read boundary: the caller receives the current
    /// generation and fence only when the credential is an active live token
    /// set with no unsettled refresh. The sealed token set must not be read
    /// before this admission succeeds.
    pub async fn admit_refresh(&self, secret_ref: &SecretRef) -> Result<RefreshAdmission, CredentialHistoryStoreError> {
        let snapshot = self.load(secret_ref).await?;
        let credential = snapshot.present().ok_or(CredentialHistoryStoreError::ScopeMismatch)?;
        if credential.kind.as_known() != Some(CredentialKind::OauthTokenSet)
            || credential.purpose.as_known() != Some(CredentialPurpose::Live)
            || credential.lifecycle.as_known() != Some(CredentialLifecycle::Active)
        {
            return Err(CredentialHistoryStoreError::Command(
                super::error::CredentialHistoryCommandError::NotActive,
            ));
        }
        if credential.unsettled_refresh.is_set() {
            return Err(CredentialHistoryStoreError::Command(
                super::error::CredentialHistoryCommandError::RefreshPending,
            ));
        }
        let current_version = credential
            .current_version
            .as_option()
            .cloned()
            .ok_or(CredentialHistoryStoreError::ScopeMismatch)?;
        Ok(RefreshAdmission {
            secret_ref: secret_ref.clone(),
            resource_parent: self.resource_parent.clone(),
            bundle_generation: credential.bundle_generation.unwrap_or_default(),
            last_fence: credential.last_fence.unwrap_or_default(),
            current_version,
        })
    }
}

impl<S> CredentialHistoryRead for CredentialHistoryStore<S>
where
    S: StreamRead<str> + StreamAppend<str>,
{
    type Error = CredentialHistoryStoreError;

    async fn load(&self, secret_ref: &SecretRef) -> Result<CredentialHistorySnapshot, Self::Error> {
        CredentialHistoryStore::load(self, secret_ref).await
    }

    async fn admit_refresh(&self, secret_ref: &SecretRef) -> Result<RefreshAdmission, Self::Error> {
        CredentialHistoryStore::admit_refresh(self, secret_ref).await
    }
}

/// Builds the stream id for one credential in its custody namespace.
pub fn credential_history_stream_id(
    parent: &CredentialResourceParent,
    secret_ref: &SecretRef,
) -> Result<String, CredentialHistoryStoreError> {
    if !is_valid_resource_parent(parent) {
        return Err(CredentialHistoryStoreError::InvalidStreamId(
            "resource parent is invalid".to_owned(),
        ));
    }
    if !is_valid_secret_ref(secret_ref) {
        return Err(CredentialHistoryStoreError::InvalidStreamId(
            "secret_ref is invalid".to_owned(),
        ));
    }
    let parent_token = match parent.scope.as_ref() {
        Some(credential_resource_parent::Scope::Platform(_)) => "platform".to_owned(),
        Some(credential_resource_parent::Scope::Project(project)) => {
            let project_id = project
                .project_id
                .as_option()
                .ok_or_else(|| CredentialHistoryStoreError::InvalidStreamId("missing project id".to_owned()))?;
            format!("project.{}", hex(project_id.value.as_bytes()))
        }
        None => {
            return Err(CredentialHistoryStoreError::InvalidStreamId(
                "resource parent is missing".to_owned(),
            ));
        }
    };
    Ok(format!("{parent_token}.{}", secret_ref.id))
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 0x0f)] as char);
    }
    out
}
