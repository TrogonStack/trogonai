use async_nats::jetstream;
use async_nats::jetstream::stream::{DiscardPolicy, PersistenceMode, RetentionPolicy, StorageType};
use trogon_decider_nats::{
    JetStreamStore, StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, subject_current_position,
};
use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_nats::NatsToken;

use crate::SessionKey;

#[derive(Clone, Debug)]
pub struct SessionStreamProfile {
    stream_name: String,
    namespace: NatsToken,
    minimum_replicas: usize,
    scope: SubjectScope,
}

impl SessionStreamProfile {
    pub fn new(
        stream_name: impl Into<String>,
        namespace: NatsToken,
        minimum_replicas: usize,
    ) -> Result<Self, SessionNativeError> {
        let stream_name = stream_name.into();
        if !(1..=5).contains(&minimum_replicas)
            || stream_name.is_empty()
            || stream_name.len() > 128
            || !stream_name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(SessionNativeError::InvalidProfile);
        }
        let scope = SubjectScope::new(format!("{namespace}.session.sessions"))?;
        Ok(Self {
            stream_name,
            namespace,
            minimum_replicas,
            scope,
        })
    }

    pub fn namespace(&self) -> &NatsToken {
        &self.namespace
    }

    pub fn stream_name(&self) -> &str {
        &self.stream_name
    }

    pub fn minimum_replicas(&self) -> usize {
        self.minimum_replicas
    }

    /// Attaches a reader to existing protected storage and checks its live profile on every read.
    pub async fn open_read_only(
        &self,
        js: jetstream::Context,
        snapshots_bucket: &str,
    ) -> Result<impl StreamRead<SessionKey> + 'static, SessionNativeError> {
        self.attach(js, snapshots_bucket).await
    }

    /// Attach to pre-provisioned Session storage using a writer workload.
    /// The runtime still requires independent admission for every command.
    pub async fn open_writer(
        &self,
        js: jetstream::Context,
        snapshots_bucket: &str,
    ) -> Result<impl StreamRead<SessionKey> + StreamAppend<SessionKey> + 'static + use<>, SessionNativeError> {
        self.attach(js, snapshots_bucket).await
    }

    async fn attach(
        &self,
        js: jetstream::Context,
        snapshots_bucket: &str,
    ) -> Result<JetStreamStore<SessionSubjectResolver>, SessionNativeError> {
        let stream = js
            .get_stream(&self.stream_name)
            .await
            .map_err(SessionNativeError::OpenStream)?;
        self.validate(&stream.cached_info().config)?;
        let snapshots = js
            .get_key_value(snapshots_bucket)
            .await
            .map_err(SessionNativeError::OpenSnapshots)?;
        Ok(JetStreamStore::builder(js, stream, snapshots)
            .with_subject_resolver(SessionSubjectResolver::new(self.clone())))
    }

    pub(crate) fn validate(&self, actual: &jetstream::stream::Config) -> Result<(), SessionNativeError> {
        if actual.name != self.stream_name
            || actual.subjects.as_slice() != [self.scope.pattern()]
            || actual.storage != StorageType::File
            || actual.retention != RetentionPolicy::Limits
            || actual.discard != DiscardPolicy::New
            || actual.max_bytes <= 0
            || actual.max_messages <= 0
            || !(1..=262144).contains(&actual.max_message_size)
            || actual.max_messages_per_subject > 0
            || actual.discard_new_per_subject
            || !actual.max_age.is_zero()
            || actual.allow_message_ttl
            || actual.subject_delete_marker_ttl.is_some()
            || !actual.deny_delete
            || !actual.deny_purge
            || actual.allow_rollup
            || !actual.allow_atomic_publish
            || actual.no_ack
            || actual.sealed
            || actual.num_replicas < self.minimum_replicas
            || actual.allow_message_schedules
            || actual.allow_message_counter
            || actual.persist_mode == Some(PersistenceMode::Async)
            || actual.mirror.is_some()
            || actual.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || actual.subject_transform.is_some()
            || actual.republish.is_some()
            || !actual.template_owner.is_empty()
        {
            return Err(SessionNativeError::ProfileMismatch);
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct SessionSubjectResolver {
    profile: SessionStreamProfile,
}

impl SessionSubjectResolver {
    pub fn new(profile: SessionStreamProfile) -> Self {
        Self { profile }
    }
}

impl StreamSubjectResolver<SessionKey> for SessionSubjectResolver {
    type Error = SessionNativeError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.profile.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &jetstream::stream::Stream,
        key: &SessionKey,
    ) -> Result<SubjectState, Self::Error> {
        if key.namespace() != &self.profile.namespace {
            return Err(SessionNativeError::NamespaceMismatch);
        }
        // Configuration can change while this handle's cached metadata stays unchanged.
        self.profile.validate(&stream.get_info().await?.config)?;
        let subject = StreamSubject::new(key.subject())?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SessionNativeError {
    #[error("invalid Session stream profile")]
    InvalidProfile,
    #[error("Session stream no longer meets the protected profile")]
    ProfileMismatch,
    #[error("Session key is outside the protected namespace")]
    NamespaceMismatch,
    #[error("cannot inspect the current Session stream profile")]
    Inspect(#[from] jetstream::stream::InfoError),
    #[error("cannot open the protected Session stream")]
    OpenStream(#[source] jetstream::context::GetStreamError),
    #[error("cannot open the Session snapshot bucket")]
    OpenSnapshots(#[source] jetstream::context::KeyValueError),
    #[error(transparent)]
    Scope(#[from] SubjectScopeError),
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    CurrentPosition(#[from] StreamStoreError),
}
