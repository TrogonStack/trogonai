//! Protected JetStream histories for policy-plane egress permissions.

use async_nats::jetstream::{Context, kv, stream};
use trogon_decider::{EventDecodeOutcome, Evolve};
use trogon_decider_nats::{
    JetStreamStore, ProtectedHistoryError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError,
    SubjectState, require_protected_history, subject_current_position,
};
use trogon_decider_runtime::{CommandId, ReadFrom, ReadStreamRequest, StreamPosition, StreamRead};
use trogon_policy_eval::Subject;
use trogon_policy_eval::egress_history::{
    ChangeEgressHistory, EgressPermissionDispatchError, EgressPermissionEvent, EgressPermissionState,
    InitializeEgressHistory,
};
use trogonai_identity_proto::trogonai::policy::subjects::v1alpha1::PolicySubject;

mod constants;

use constants::MAX_EGRESS_PERMISSION_EVENTS;

#[derive(Debug, thiserror::Error)]
pub enum EgressPermissionHistoryError {
    #[error(transparent)]
    Stream(#[from] ProtectedHistoryError),
    #[error(transparent)]
    Scope(#[from] SubjectScopeError),
    #[error("egress permission history has an unexpected subject scope or source")]
    StreamScope,
    #[error("egress permission history subject is invalid")]
    Subject,
    #[error("egress permission history could not be read")]
    Read(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("egress permission history contains an invalid or unsupported event")]
    InvalidEvent,
    #[error("egress permission history belongs to a different subject")]
    HistoryScope,
    #[error("egress permission history exceeds the bounded read limit")]
    TooManyEvents,
}

#[derive(Clone)]
struct EgressPermissionSubjects(SubjectScope);

impl StreamSubjectResolver<Subject> for EgressPermissionSubjects {
    type Error = EgressPermissionHistoryError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.0)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &stream::Stream,
        subject: &Subject,
    ) -> Result<SubjectState, Self::Error> {
        let (kind, id) = match subject {
            Subject::Agent(id) => ("agent", id.as_str().to_owned()),
            Subject::Node(id) => ("node", id.as_str().to_owned()),
            Subject::Workload(role) => ("workload", role.to_string()),
        };
        let subject = StreamSubject::new(format!("{}{kind}.{}", self.0.as_prefix(), hex::encode(id.as_bytes())))
            .map_err(|_| EgressPermissionHistoryError::Subject)?;
        let current_position = subject_current_position(events_stream, &subject)
            .await
            .map_err(|error| EgressPermissionHistoryError::Read(Box::new(error)))?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

/// A permission folded from its authoritative subject stream.
pub struct EgressPermissionRead {
    pub state: EgressPermissionState,
    pub revision: Option<StreamPosition>,
}

/// Attaches to a protected stream provisioned by Policy.
#[derive(Clone)]
pub struct JetStreamEgressPermissions {
    store: JetStreamStore<EgressPermissionSubjects>,
}

impl JetStreamEgressPermissions {
    pub fn new(
        js: Context,
        events: stream::Stream,
        snapshots: kv::Store,
        subject_prefix: &str,
    ) -> Result<Self, EgressPermissionHistoryError> {
        let scope = SubjectScope::new(subject_prefix)?;
        let config = &events.cached_info().config;
        require_protected_history(config)?;
        if config.subjects != [scope.pattern()]
            || config.mirror.is_some()
            || config.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || config.republish.is_some()
        {
            return Err(EgressPermissionHistoryError::StreamScope);
        }
        let store =
            JetStreamStore::builder(js, events, snapshots).with_subject_resolver(EgressPermissionSubjects(scope));
        Ok(Self { store })
    }

    pub async fn load(&self, subject: &PolicySubject) -> Result<EgressPermissionRead, EgressPermissionHistoryError> {
        let stream_id = Subject::try_from(subject).map_err(|_| EgressPermissionHistoryError::Subject)?;
        let response = self
            .store
            .read_stream_bounded(
                ReadStreamRequest {
                    stream_id: &stream_id,
                    from: ReadFrom::Beginning,
                },
                MAX_EGRESS_PERMISSION_EVENTS + 1,
            )
            .await
            .map_err(|error| EgressPermissionHistoryError::Read(Box::new(error)))?;
        if response.events.len() as u64 > MAX_EGRESS_PERMISSION_EVENTS {
            return Err(EgressPermissionHistoryError::TooManyEvents);
        }

        let mut state = EgressPermissionState::default();
        for event in &response.events {
            let EventDecodeOutcome::Decoded(decoded) = event
                .decode::<EgressPermissionEvent>()
                .map_err(|_| EgressPermissionHistoryError::InvalidEvent)?
            else {
                return Err(EgressPermissionHistoryError::InvalidEvent);
            };
            state = state
                .evolve(&decoded)
                .map_err(|_| EgressPermissionHistoryError::InvalidEvent)?;
        }
        if let Some(genesis) = state.genesis()
            && genesis.subject.as_option() != Some(subject)
        {
            return Err(EgressPermissionHistoryError::HistoryScope);
        }
        Ok(EgressPermissionRead {
            state,
            revision: response.current_position,
        })
    }

    /// Applies an already authorized genesis through the policy owner's connection.
    pub async fn initialize(
        &self,
        command: &InitializeEgressHistory,
        command_id: CommandId,
    ) -> Result<StreamPosition, EgressPermissionDispatchError> {
        command.dispatch(&self.store, command_id).await
    }

    /// Applies an already authorized change at the original stream revision.
    pub async fn update(
        &self,
        command: &ChangeEgressHistory,
        command_id: CommandId,
        expected: StreamPosition,
    ) -> Result<StreamPosition, EgressPermissionDispatchError> {
        command.dispatch(&self.store, command_id, expected).await
    }
}

#[cfg(test)]
mod tests;
