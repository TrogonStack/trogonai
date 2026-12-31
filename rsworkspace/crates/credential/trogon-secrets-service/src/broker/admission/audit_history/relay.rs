use async_nats::jetstream;
use trogon_connection_audit::relay_journal::{
    JetStreamRelayJournal, RelayInvocationKey, RelayJournal, RestoreFence, jetstream_journal,
};
use trogon_decider::Terminal as _;
use trogon_decider_nats::require_protected_history;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{AuditCorrelationId, ConnectionGrantRef};

use super::{
    AdmissionError, ConnectionCorrelationEvidence, CorrelationProof, InvocationAcknowledgement, InvocationQuery,
};

/// Owner-backed `CorrelationProof` for Broker audit queries.
///
/// The relay journal is read by its exact tenant, grant project, grant and
/// invocation key. The acceptance row must be present and must carry the
/// query's correlation and durable audit coordinates. This proves only the
/// correlation binding; `ConnectionAuditHistory` still reads the accepted
/// fact from the protected audit stream.
#[derive(Clone, Debug)]
pub struct RelayJournalCorrelation<J> {
    journal: J,
}

impl<J> RelayJournalCorrelation<J> {
    #[must_use]
    pub const fn new(journal: J) -> Self {
        Self { journal }
    }
}

impl<J> RelayJournalCorrelation<J>
where
    J: RelayJournal,
{
    async fn receipt(&self, query: &InvocationQuery) -> Result<InvocationAcknowledgement, AdmissionError> {
        let key = invocation_key(query).ok_or(AdmissionError::Denied("audit correlation"))?;
        let state = self.journal.load(&key).await.map_err(|_| AdmissionError::Unavailable)?;
        if state.key() != Some(&key) {
            return Err(AdmissionError::Denied("audit correlation"));
        }
        if state.terminal_outcome().is_some() {
            return Err(AdmissionError::Denied("invocation not active"));
        }
        let acceptance = state.acceptance().ok_or(AdmissionError::Denied("audit correlation"))?;
        if acceptance.event_id != key.acceptance_event_id()
            || acceptance.acknowledged_event_id != key.acceptance_event_id()
            || acceptance.stream.is_empty()
            || acceptance.sequence == 0
            || acceptance.invocation_id != query.invocation_id.value
            || acceptance.correlation_id != query.correlation_id.value
        {
            return Err(AdmissionError::Denied("audit correlation"));
        }
        Ok(InvocationAcknowledgement {
            event_id: acceptance.acknowledged_event_id.clone(),
            stream: acceptance.stream.clone(),
            sequence: acceptance.sequence,
            invocation_id: query.invocation_id.clone(),
            correlation_id: AuditCorrelationId {
                value: acceptance.correlation_id.clone(),
            },
        })
    }
}

fn invocation_key(query: &InvocationQuery) -> Option<RelayInvocationKey> {
    let grant_id = grant_id(&query.grant_ref)?;
    let grant_project = grant_project(&query.grant_ref)?;
    RelayInvocationKey::new(
        query.tenant_id.value.as_str(),
        grant_project,
        grant_id,
        query.invocation_id.value.as_str(),
    )
    .ok()
}

fn grant_id(reference: &ConnectionGrantRef) -> Option<&str> {
    reference
        .grant_id
        .as_option()
        .map(|id| id.value.as_str())
        .filter(|id| !id.is_empty())
}

fn grant_project(reference: &ConnectionGrantRef) -> Option<&str> {
    reference
        .resource_parent
        .as_option()
        .and_then(|parent| parent.project_id.as_option())
        .map(|project| project.value.as_str())
        .filter(|project| !project.is_empty())
}

impl<J> CorrelationProof for RelayJournalCorrelation<J>
where
    J: RelayJournal,
{
    async fn prove(&self, query: &InvocationQuery) -> Result<AuditCorrelationId, AdmissionError> {
        Ok(self.receipt(query).await?.correlation_id)
    }

    async fn prove_with_receipt(
        &self,
        query: &InvocationQuery,
    ) -> Result<ConnectionCorrelationEvidence, AdmissionError> {
        let receipt = self.receipt(query).await?;
        Ok(ConnectionCorrelationEvidence {
            correlation: receipt.correlation_id.clone(),
            receipt: Some(receipt),
        })
    }
}

impl RelayJournalCorrelation<JetStreamRelayJournal> {
    /// Opens the existing owner histories without provisioning or mutating either authority.
    pub async fn open(
        history: &jetstream::Context,
        stream_name: &str,
        snapshots_bucket: &str,
        subject_prefix: &str,
        restore_authority: &jetstream::Context,
    ) -> Result<Self, RelayCorrelationOpenError> {
        let stream = history
            .get_stream(stream_name)
            .await
            .map_err(RelayCorrelationOpenError::Stream)?;
        let config = &stream.cached_info().config;
        require_protected_history(config).map_err(RelayCorrelationOpenError::History)?;
        if !config.subjects.contains(&format!("{subject_prefix}.>")) {
            return Err(RelayCorrelationOpenError::Scope);
        }
        let snapshots = history
            .get_key_value(snapshots_bucket)
            .await
            .map_err(RelayCorrelationOpenError::Snapshots)?;
        let restore = RestoreFence::open(restore_authority)
            .await
            .map_err(RelayCorrelationOpenError::Restore)?;
        let journal = jetstream_journal(history.clone(), stream, snapshots, subject_prefix, restore)
            .map_err(RelayCorrelationOpenError::Journal)?;
        Ok(Self::new(journal))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RelayCorrelationOpenError {
    #[error("relay receipt history is unavailable")]
    Stream(#[source] jetstream::context::GetStreamError),
    #[error("relay receipt history is not protected")]
    History(#[source] trogon_decider_nats::ProtectedHistoryError),
    #[error("relay receipt history is missing the configured subject scope")]
    Scope,
    #[error("relay receipt snapshot bucket is unavailable")]
    Snapshots(#[source] jetstream::context::KeyValueError),
    #[error("relay restore authority is unavailable")]
    Restore(#[source] trogon_connection_audit::relay_journal::RestoreFenceError),
    #[error("relay receipt history could not be composed")]
    Journal(#[source] trogon_connection_audit::relay_journal::JournalError),
}
