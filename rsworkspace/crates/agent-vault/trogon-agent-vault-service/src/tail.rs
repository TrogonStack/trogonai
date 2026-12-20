//! Keeps the projection equal to the events stream.
//!
//! A process that runs on JetStream does not fold what its own commands
//! append. It replays `agent_vault.events.>` through the decider Projector
//! before every read and every processor pass, so a restarted process sees
//! history it did not write and two processes see each other's events. The
//! checkpoint lives in memory: a new process catches up from the first event.

use std::future::Future;
use std::pin::Pin;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use async_nats::jetstream;
use trogon_decider_nats::projector::{
    CatchUpError, CheckpointSequence, ProjectionApply, ProjectionCheckpointStore, Projector,
};
use trogon_decider_runtime::{EventDecodeOutcome, StreamEvent};
use trogonai_proto::agent_vault::{VaultUseAttemptEventCase, VaultUseGrantEventCase, v1alpha1};

use crate::constants::{ATTEMPT_SUBJECT_PREFIX, GRANT_SUBJECT_PREFIX, ITEM_SUBJECT_PREFIX, VAULT_SUBJECT_PREFIX};
use crate::error::ServiceError;
use crate::projection::Projection;

pub(crate) type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Brings a projection up to the end of the events stream.
pub(crate) trait ProjectionTail: Send + Sync {
    fn refresh<'a>(&'a self, projection: &'a Mutex<Projection>) -> BoxFuture<'a, Result<usize, ServiceError>>;
}

#[derive(Default)]
struct MemoryCheckpoint(AtomicU64);

#[derive(Debug, thiserror::Error)]
#[error("memory checkpoint")]
struct NeverFails;

impl ProjectionCheckpointStore for MemoryCheckpoint {
    type Error = NeverFails;

    async fn load(&self) -> Result<CheckpointSequence, Self::Error> {
        Ok(CheckpointSequence::new(self.0.load(Ordering::SeqCst)))
    }

    async fn save(&self, checkpoint: CheckpointSequence) -> Result<(), Self::Error> {
        self.0.store(checkpoint.as_u64(), Ordering::SeqCst);
        Ok(())
    }
}

/// The JetStream tail of the events stream.
pub(crate) struct JetStreamTail {
    projector: Projector<MemoryCheckpoint>,
    /// One catch-up at a time, so two readers never apply an event twice.
    gate: tokio::sync::Mutex<()>,
}

impl JetStreamTail {
    pub(crate) fn new(events: jetstream::stream::Stream) -> Self {
        Self {
            projector: Projector::new(events, "agent-vault-service", MemoryCheckpoint::default()),
            gate: tokio::sync::Mutex::new(()),
        }
    }
}

impl ProjectionTail for JetStreamTail {
    fn refresh<'a>(&'a self, projection: &'a Mutex<Projection>) -> BoxFuture<'a, Result<usize, ServiceError>> {
        Box::pin(async move {
            let _one_at_a_time = self.gate.lock().await;
            let outcome = self
                .projector
                .catch_up(Apply { projection })
                .await
                .map_err(|error: CatchUpError<NeverFails, TailError>| ServiceError::Storage(error.to_string()))?;
            Ok(outcome.events_applied)
        })
    }
}

#[derive(Debug, thiserror::Error)]
enum TailError {
    #[error("could not decode the event on '{subject}': {message}")]
    Decode { subject: String, message: String },
    #[error("could not fold the event on '{subject}': {message}")]
    Fold { subject: String, message: String },
}

struct Apply<'a> {
    projection: &'a Mutex<Projection>,
}

impl ProjectionApply for Apply<'_> {
    type Error = TailError;

    async fn apply(&mut self, event: StreamEvent) -> Result<CheckpointSequence, Self::Error> {
        let sequence = CheckpointSequence::from(event.stream_position);
        let subject = event.stream_id.clone();
        let mut projection = self.projection.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        fold_event(&mut projection, &subject, &event)?;
        Ok(sequence)
    }
}

fn fold_event(projection: &mut Projection, subject: &str, event: &StreamEvent) -> Result<(), TailError> {
    let decode = |error: &dyn std::fmt::Display| TailError::Decode {
        subject: subject.to_owned(),
        message: error.to_string(),
    };
    let fold = |error: &dyn std::fmt::Display| TailError::Fold {
        subject: subject.to_owned(),
        message: error.to_string(),
    };
    if let Some(vault_id) = subject.strip_prefix(VAULT_SUBJECT_PREFIX) {
        if let EventDecodeOutcome::Decoded(decoded) =
            event.decode::<v1alpha1::AgentVaultEvent>().map_err(|e| decode(&e))?
        {
            projection
                .apply_vault(vault_id, std::slice::from_ref(&decoded))
                .map_err(|e| fold(&e))?;
        }
    } else if subject.starts_with(ITEM_SUBJECT_PREFIX) {
        if let EventDecodeOutcome::Decoded(decoded) =
            event.decode::<v1alpha1::VaultItemEvent>().map_err(|e| decode(&e))?
        {
            projection
                .apply_items(std::slice::from_ref(&decoded))
                .map_err(|e| fold(&e))?;
        }
    } else if let Some(grant_id) = subject.strip_prefix(GRANT_SUBJECT_PREFIX) {
        if let EventDecodeOutcome::Decoded(decoded) =
            event.decode::<v1alpha1::VaultUseGrantEvent>().map_err(|e| decode(&e))?
        {
            if let Some(VaultUseGrantEventCase::VaultUseGranted(granted)) = decoded.event.as_ref()
                && let Some(vault) = granted.vault_id.as_option()
            {
                projection.remember_grant(grant_id, &vault.value);
            }
            if let Some(vault_id) = projection.grant_vault(grant_id).map(str::to_owned) {
                projection
                    .apply_grants(&vault_id, std::slice::from_ref(&decoded))
                    .map_err(|e| fold(&e))?;
            }
        }
    } else if let Some(attempt_id) = subject.strip_prefix(ATTEMPT_SUBJECT_PREFIX)
        && let EventDecodeOutcome::Decoded(decoded) = event
            .decode::<v1alpha1::VaultUseAttemptEvent>()
            .map_err(|e| decode(&e))?
    {
        if let Some(VaultUseAttemptEventCase::VaultUseAttemptStarted(started)) = decoded.event.as_ref()
            && let (Some(item), Some(agent)) = (started.item_id.as_option(), started.agent_id.as_option())
            && let Some(vault) = projection.item_vault(&item.value).cloned()
        {
            projection.remember_attempt(attempt_id, &vault, &agent.value);
        }
        if let Some((vault, agent)) = projection.attempt_owner(attempt_id) {
            projection
                .apply_attempts(&vault, &agent, std::slice::from_ref(&decoded))
                .map_err(|e| fold(&e))?;
        }
    }
    Ok(())
}
