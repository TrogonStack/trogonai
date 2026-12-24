//! Keeps the `PROJECT_MEMBERSHIPS` bucket equal to the membership events: a put
//! of the role text on a grant (and on establishment, for the administrator), a
//! delete on a revoke. The key and value are exactly what the Agent Vault
//! service reads.
//!
//! Applying an event is idempotent (a put of the same value, a delete of an
//! absent key), so a checkpoint that lags the bucket after a crash only repeats
//! work. The checkpoint lives in its own bucket, so a restarted process resumes
//! where the last one stopped.

use async_nats::jetstream::{self, kv};
use trogon_decider_nats::projector::{
    CatchUpError, CatchUpOutcome, CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector,
};
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogon_project_membership_domain::{PrincipalId, ProjectId, ProjectRole};
use trogonai_proto::project_memberships::{ProjectMembershipEventCase, v1alpha1};

use crate::constants::{PROJECTOR_CHECKPOINT_KEY, PROJECTOR_NAME};

pub use trogon_project_membership_domain::membership_key;

#[derive(Debug, thiserror::Error)]
pub enum CheckpointError {
    #[error("checkpoint bucket: {0}")]
    Bucket(String),
    #[error("checkpoint value is not a sequence")]
    Malformed,
}

/// The checkpoint, one key in a bucket of its own.
pub struct KvCheckpoint {
    bucket: kv::Store,
    key: String,
}

impl KvCheckpoint {
    pub(crate) fn new(bucket: kv::Store, key: impl Into<String>) -> Self {
        Self {
            bucket,
            key: key.into(),
        }
    }
}

impl ProjectionCheckpointStore for KvCheckpoint {
    type Error = CheckpointError;

    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        let entry = self
            .bucket
            .entry(self.key.as_str())
            .await
            .map_err(|error| CheckpointError::Bucket(error.to_string()))?;
        let Some(entry) = entry.filter(|entry| entry.operation == kv::Operation::Put) else {
            return Ok(CheckpointSequence::NONE);
        };
        std::str::from_utf8(&entry.value)
            .ok()
            .and_then(|text| text.parse::<u64>().ok())
            .map(CheckpointSequence::new)
            .ok_or(CheckpointError::Malformed)
    }

    async fn save(&self, checkpoint: CheckpointSequence) -> Result<(), Self::Error> {
        self.bucket
            .put(self.key.as_str(), checkpoint.as_u64().to_string().into())
            .await
            .map(|_| ())
            .map_err(|error| CheckpointError::Bucket(error.to_string()))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("could not decode the event on '{subject}': {message}")]
    Decode { subject: String, message: String },
    #[error("the event on '{subject}' carries an invalid {field}")]
    Invalid { subject: String, field: &'static str },
    #[error("membership bucket: {0}")]
    Bucket(String),
}

struct Apply<'a> {
    memberships: &'a kv::Store,
}

impl Apply<'_> {
    async fn put(&self, key: String, role: ProjectRole) -> Result<(), ApplyError> {
        self.memberships
            .put(key, role.as_str().to_owned().into())
            .await
            .map(|_| ())
            .map_err(|error| ApplyError::Bucket(error.to_string()))
    }

    async fn delete(&self, key: String) -> Result<(), ApplyError> {
        self.memberships
            .delete(key)
            .await
            .map_err(|error| ApplyError::Bucket(error.to_string()))
    }
}

impl ProjectionApply for Apply<'_> {
    type Error = ApplyError;

    async fn apply(&mut self, event: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(event.stream_position);
        let subject = event.stream_id.clone();
        let decoded = event
            .decode::<v1alpha1::ProjectMembershipEvent>()
            .map_err(|error| ApplyError::Decode {
                subject: subject.clone(),
                message: error.to_string(),
            })?;
        let EventDecodeOutcome::Decoded(decoded) = decoded else {
            return Ok(sequence);
        };
        let invalid = |field| ApplyError::Invalid {
            subject: subject.clone(),
            field,
        };
        let project = |id: &trogonai_proto::project_memberships::projects_v1alpha1::ProjectId| {
            ProjectId::try_from(id).map_err(|_| invalid("project_id"))
        };
        let principal = |id: &v1alpha1::PrincipalId| PrincipalId::try_from(id).map_err(|_| invalid("principal_id"));
        match decoded.event.as_ref() {
            Some(ProjectMembershipEventCase::ProjectMembershipEstablished(established)) => {
                let project = project(
                    established
                        .project_id
                        .as_option()
                        .ok_or_else(|| invalid("project_id"))?,
                )?;
                let admin = principal(
                    established
                        .administrator
                        .as_option()
                        .ok_or_else(|| invalid("administrator"))?,
                )?;
                self.put(membership_key(&project, &admin), ProjectRole::Administrator)
                    .await?;
            }
            Some(ProjectMembershipEventCase::ProjectRoleGranted(granted)) => {
                let project = project(granted.project_id.as_option().ok_or_else(|| invalid("project_id"))?)?;
                let who = principal(
                    granted
                        .principal_id
                        .as_option()
                        .ok_or_else(|| invalid("principal_id"))?,
                )?;
                let role = ProjectRole::try_from(&granted.role).map_err(|_| invalid("role"))?;
                self.put(membership_key(&project, &who), role).await?;
            }
            Some(ProjectMembershipEventCase::ProjectRoleRevoked(revoked)) => {
                let project = project(revoked.project_id.as_option().ok_or_else(|| invalid("project_id"))?)?;
                let who = principal(
                    revoked
                        .principal_id
                        .as_option()
                        .ok_or_else(|| invalid("principal_id"))?,
                )?;
                self.delete(membership_key(&project, &who)).await?;
            }
            None => return Err(invalid("event")),
        }
        Ok(sequence)
    }
}

pub type CatchUpFailure = CatchUpError<CheckpointError, ApplyError>;

/// The projector and the one gate that lets a single catch-up run at a time.
pub struct MembershipProjector {
    projector: Projector<KvCheckpoint>,
    memberships: kv::Store,
    gate: tokio::sync::Mutex<()>,
}

impl MembershipProjector {
    pub fn new(events: jetstream::stream::Stream, checkpoints: kv::Store, memberships: kv::Store) -> Self {
        Self {
            projector: Projector::new(
                events,
                PROJECTOR_NAME,
                KvCheckpoint::new(checkpoints, PROJECTOR_CHECKPOINT_KEY),
            ),
            memberships,
            gate: tokio::sync::Mutex::new(()),
        }
    }

    /// Applies every event not yet applied. Two callers never apply an event
    /// twice at once.
    pub async fn catch_up(&self) -> Result<CatchUpOutcome, CatchUpFailure> {
        let _gate = self.gate.lock().await;
        self.projector
            .catch_up(Apply {
                memberships: &self.memberships,
            })
            .await
    }
}
