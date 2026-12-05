//! JetStream topology for the key custody registration streams.

use async_nats::SubjectError;
use async_nats::jetstream;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use trogon_decider_nats::{
    EnsureStreamError, ProtectedHistoryError, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope,
    SubjectScopeError, SubjectState, ensure_stream, require_protected_history, subject_current_position,
};

/// The JetStream stream that records every registration's events.
pub const KEY_CUSTODY_STREAM: &str = "KEY_CUSTODY_EVENTS";
/// Subject prefix for registration streams.
pub const KEY_CUSTODY_EVENT_SUBJECT_PREFIX: &str = "trogon.key_custody.registration";
/// KV bucket holding the rebuildable admission projection.
pub const KEY_CUSTODY_PROJECTION_BUCKET: &str = "key_custody_projection";
/// KV bucket required by the decider store for snapshots.
pub const KEY_CUSTODY_SNAPSHOT_BUCKET: &str = "key_custody_snapshots";

#[derive(Clone, Debug)]
pub struct KeyCustodySubjectResolver {
    scope: SubjectScope,
}

impl KeyCustodySubjectResolver {
    pub fn new(prefix: impl AsRef<str>) -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(prefix)?,
        })
    }

    pub fn scope(&self) -> &SubjectScope {
        &self.scope
    }

    /// Resolves one registration id to its event subject. The id is encoded as
    /// one base64url token so an opaque id cannot widen the subject subtree.
    pub fn subject_for(&self, key_backend_id: &str) -> Result<StreamSubject, KeyCustodySubjectError> {
        if key_backend_id.is_empty() {
            return Err(KeyCustodySubjectError::EmptyBackendId);
        }
        let token = URL_SAFE_NO_PAD.encode(key_backend_id.as_bytes());
        Ok(StreamSubject::new(format!("{}{}", self.scope.as_prefix(), token))?)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum KeyCustodySubjectError {
    #[error("key backend id is empty")]
    EmptyBackendId,
    #[error(transparent)]
    Subject(#[from] SubjectError),
    #[error(transparent)]
    Stream(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for KeyCustodySubjectResolver {
    type Error = KeyCustodySubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let subject = self.subject_for(stream_id)?;
        let current_position = subject_current_position(events_stream, &subject)
            .await
            .map_err(KeyCustodySubjectError::Stream)?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum EnsureKeyCustodyStreamError {
    #[error(transparent)]
    Ensure(#[from] EnsureStreamError),
    #[error("key custody stream does not preserve its event history")]
    History(#[from] ProtectedHistoryError),
}

/// Creates or opens the registration stream with deletion and purge disabled.
pub async fn ensure_key_custody_stream(
    js: &jetstream::Context,
) -> Result<jetstream::stream::Stream, EnsureKeyCustodyStreamError> {
    let stream = ensure_stream(
        js,
        jetstream::stream::Config {
            name: KEY_CUSTODY_STREAM.to_string(),
            subjects: vec![format!("{KEY_CUSTODY_EVENT_SUBJECT_PREFIX}.>")],
            retention: jetstream::stream::RetentionPolicy::Limits,
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        },
    )
    .await?;
    require_protected_history(&stream.cached_info().config)?;
    Ok(stream)
}
