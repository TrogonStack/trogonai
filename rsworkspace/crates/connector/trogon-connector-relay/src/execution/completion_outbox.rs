use std::time::Duration;
use trogon_decider::Terminal as _;

use async_nats::jetstream::consumer::{AckPolicy, DeliverPolicy, PullConsumer, pull};
use async_nats::jetstream::{AckKind, Message};
use buffa::MessageField;
use buffa_types::google::protobuf::{Duration as ProtoDuration, Timestamp};
use futures::StreamExt;
use tokio_util::sync::CancellationToken;
use trogon_connection_audit::{AuditAuthorization, AuditReadQuery, ConnectionAuditWriter};
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionUseCompleted, ProviderRequestAbsence, connection_audit_fact, connection_use_completed,
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionUseMode;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuditCorrelationId, ConnectionGrantId, ConnectionGrantRef, ConnectionUseResult, InvocationId,
    ProjectResourceParent, ProviderStatusClass,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;

use crate::journal::{
    JetStreamRelayJournal, RELAY_TERMINAL_EVENT_TYPE, RelayInvocationKey, RelayInvocationOutcome, RelayInvocationState,
};

use super::journaled_mcp::MCP_TOOL_RESULT;

mod constants;

type OutboxError = Box<dyn std::error::Error + Send + Sync>;

pub(super) struct CompletionAuditOutbox {
    journal: JetStreamRelayJournal,
    writer: ConnectionAuditWriter,
    consumer: PullConsumer,
    subject_prefix: String,
}

impl CompletionAuditOutbox {
    pub(super) async fn open(
        journal: JetStreamRelayJournal,
        writer: ConnectionAuditWriter,
        subject_prefix: String,
    ) -> Result<Self, OutboxError> {
        let filter_subject = format!("{subject_prefix}.>");
        let config = pull::Config {
            durable_name: Some(constants::DURABLE.to_owned()),
            filter_subject: filter_subject.clone(),
            deliver_policy: DeliverPolicy::All,
            ack_policy: AckPolicy::Explicit,
            ack_wait: constants::ACK_WAIT,
            max_deliver: -1,
            ..Default::default()
        };
        let consumer: PullConsumer = journal
            .store()
            .events_stream()
            .get_or_create_consumer(constants::DURABLE, config)
            .await?;
        let current = &consumer.cached_info().config;
        if current.filter_subject != filter_subject
            || !current.filter_subjects.is_empty()
            || current.deliver_policy != DeliverPolicy::All
            || current.ack_policy != AckPolicy::Explicit
            || current.max_deliver > 0
        {
            return Err(CompletionError::InvalidConsumer.into());
        }
        Ok(Self {
            journal,
            writer,
            consumer,
            subject_prefix,
        })
    }

    pub(super) async fn run(self, shutdown: CancellationToken) -> Result<(), OutboxError> {
        let mut messages = self.consumer.messages().await?;
        loop {
            let message = tokio::select! {
                () = shutdown.cancelled() => return Ok(()),
                delivered = messages.next() => delivered.ok_or(CompletionError::ConsumerClosed)??,
            };
            let ack = match self.publish_delivery(&message).await {
                Ok(()) => AckKind::Ack,
                Err(error) => {
                    tracing::warn!(%error, "relay completion audit is pending");
                    AckKind::Nak(Some(constants::RETRY_DELAY))
                }
            };
            message.ack_with(ack).await?;
        }
    }

    async fn publish_delivery(&self, message: &Message) -> Result<(), OutboxError> {
        if message
            .headers
            .as_ref()
            .and_then(|headers| headers.get(TROGON_EVENT_TYPE))
            .map(|value| value.as_str())
            != Some(RELAY_TERMINAL_EVENT_TYPE)
        {
            return Ok(());
        }
        let stream_id = message
            .subject
            .as_str()
            .strip_prefix(&self.subject_prefix)
            .and_then(|suffix| suffix.strip_prefix('.'))
            .ok_or(CompletionError::InvalidReceipt)?;
        if stream_id.len() != 64 || !stream_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(CompletionError::InvalidReceipt.into());
        }
        let state = self.journal.load_stream_id(stream_id).await?;
        let key = state.key().ok_or(CompletionError::InvalidReceipt)?;
        if key.stream_id() != stream_id {
            return Err(CompletionError::InvalidReceipt.into());
        }
        let published = message.info()?.published;
        let timestamp = Timestamp {
            seconds: published.unix_timestamp(),
            nanos: i32::try_from(published.nanosecond())?,
            ..Default::default()
        };
        publish_completion(&self.writer, &state, timestamp).await
    }
}

pub(super) async fn publish_completion(
    writer: &ConnectionAuditWriter,
    state: &RelayInvocationState,
    timestamp: Timestamp,
) -> Result<(), OutboxError> {
    let key = state.key().ok_or(CompletionError::InvalidReceipt)?;
    let outcome = state.terminal_outcome().ok_or(CompletionError::InvalidReceipt)?;
    let event_id = state.completion_event_id().ok_or(CompletionError::InvalidReceipt)?;
    if event_id != key.completion_event_id() {
        return Err(CompletionError::InvalidReceipt.into());
    }
    let Some(accepted) = state.acceptance() else {
        // The journal consumed the nonce before an accepted use was recorded.
        return Ok(());
    };
    if writer.stream_name() != accepted.stream
        || accepted.acknowledged_event_id != key.acceptance_event_id()
        || accepted.invocation_id != key.invocation()
    {
        return Err(CompletionError::InvalidReceipt.into());
    }
    let authorization = match (state.is_workload(), state.workload_use(), accepted.model_use.as_ref()) {
        (true, Some(files), None) => AuditAuthorization::Workload(files.clone()),
        (true, None, Some(model)) => AuditAuthorization::ModelInference(model.clone()),
        (false, None, None) => AuditAuthorization::Granted(grant_ref(key)),
        _ => return Err(CompletionError::InvalidReceipt.into()),
    };
    let query = AuditReadQuery::new(
        NodeId {
            value: key.tenant().to_owned(),
        },
        InvocationId {
            value: key.invocation().to_owned(),
        },
        authorization,
        AuditCorrelationId {
            value: accepted.correlation_id.clone(),
        },
        None,
    )?;
    let receipt = writer
        .reader()
        .accepted_receipt(&query, accepted.sequence, &accepted.acknowledged_event_id)
        .await?;
    let mut fact = receipt.fact;
    let accepted_at = fact.occurred_at.as_option().ok_or(CompletionError::InvalidReceipt)?;
    let total_duration = audit_duration(accepted_at, &timestamp)?;
    let is_mcp_tool = fact.mode == Some(ConnectionUseMode::McpSession.into()) && fact.mcp_tool.as_option().is_some();
    let completed = completed_fact(
        outcome,
        state.terminal_provider_status(),
        state.terminal_provider_bytes_read(),
        total_duration,
        is_mcp_tool,
    )?;
    fact.occurred_at = MessageField::some(timestamp);
    fact.fact = Some(connection_audit_fact::Fact::Completed(Box::new(completed)));
    writer
        .append_completion_after(&receipt.acknowledgement, event_id, &fact)
        .await?;
    Ok(())
}

fn grant_ref(key: &RelayInvocationKey) -> ConnectionGrantRef {
    ConnectionGrantRef {
        grant_id: MessageField::some(ConnectionGrantId {
            value: key.grant().to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: key.grant_project().to_owned(),
            }),
        }),
    }
}

fn audit_duration(from: &Timestamp, until: &Timestamp) -> Result<ProtoDuration, CompletionError> {
    let seconds = until
        .seconds
        .checked_sub(from.seconds)
        .ok_or(CompletionError::InvalidTimestamp)?;
    let nanos = until
        .nanos
        .checked_sub(from.nanos)
        .ok_or(CompletionError::InvalidTimestamp)?;
    let seconds = seconds
        .checked_add(i64::from(nanos.div_euclid(1_000_000_000)))
        .filter(|seconds| *seconds >= 0)
        .ok_or(CompletionError::InvalidTimestamp)?;
    Ok(ProtoDuration {
        seconds,
        nanos: nanos.rem_euclid(1_000_000_000),
        ..Default::default()
    })
}

fn completed_fact(
    outcome: &RelayInvocationOutcome,
    status: Option<u16>,
    provider_bytes_read: Option<u64>,
    total_duration: ProtoDuration,
    is_mcp_tool: bool,
) -> Result<ConnectionUseCompleted, CompletionError> {
    let (result, response_bytes, absence) = match outcome {
        RelayInvocationOutcome::Completed { result, response_bytes }
            if result == MCP_TOOL_RESULT && is_mcp_tool && status.is_none() && provider_bytes_read.is_none() =>
        {
            (
                ConnectionUseResult::Completed,
                *response_bytes,
                ProviderRequestAbsence::McpToolResponse,
            )
        }
        RelayInvocationOutcome::Completed { result, response_bytes } => {
            let result = match result.as_str() {
                "upstream" if status.is_some() => ConnectionUseResult::Completed,
                "CREDENTIAL_RESPONSE_REJECTED" => ConnectionUseResult::CredentialResponseRejected,
                "PROVIDER_RESPONSE_REJECTED" => ConnectionUseResult::ProviderResponseRejected,
                "RESPONSE_TOO_LARGE" => ConnectionUseResult::ResponseTooLarge,
                _ => return Err(CompletionError::MissingOutcomeEvidence),
            };
            let absence = if status.is_some() {
                ProviderRequestAbsence::NotProvidedByProvider
            } else {
                ProviderRequestAbsence::NoResponse
            };
            (result, provider_bytes_read.unwrap_or(*response_bytes), absence)
        }
        RelayInvocationOutcome::NotSent { reason } => {
            let result = match reason.as_str() {
                "INPUT_REJECTED" => ConnectionUseResult::InputRejected,
                "authorization generation was superseded" => ConnectionUseResult::ConnectionSuperseded,
                "credential acquisition did not complete" => ConnectionUseResult::ConnectionUnavailable,
                "live authority revalidation failed" => ConnectionUseResult::NotPermitted,
                _ => ConnectionUseResult::InternalConnectionFailure,
            };
            (result, 0, ProviderRequestAbsence::NotDispatched)
        }
        RelayInvocationOutcome::OutcomeUnknown { .. } => (
            ConnectionUseResult::ProviderOutcomeUnknown,
            0,
            ProviderRequestAbsence::NoResponse,
        ),
    };
    let provider_status_class = match status {
        None => None,
        Some(200..=299) => Some(ProviderStatusClass::Success.into()),
        Some(300..=399) => Some(ProviderStatusClass::Redirection.into()),
        Some(400..=499) => Some(ProviderStatusClass::ClientError.into()),
        Some(500..=599) => Some(ProviderStatusClass::ServerError.into()),
        Some(_) => return Err(CompletionError::MissingOutcomeEvidence),
    };
    Ok(ConnectionUseCompleted {
        result: result.into(),
        response_bytes,
        provider_status_code: status.map(u32::from),
        provider_status_class,
        provider_request: Some(connection_use_completed::ProviderRequest::ProviderRequestAbsence(
            absence.into(),
        )),
        total_duration: MessageField::some(total_duration),
        ..Default::default()
    })
}

#[derive(Debug, thiserror::Error)]
enum CompletionError {
    #[error("relay completion audit consumer configuration is unsafe")]
    InvalidConsumer,
    #[error("relay completion audit consumer closed")]
    ConsumerClosed,
    #[error("relay completion audit receipt does not match its protected history")]
    InvalidReceipt,
    #[error("relay completion audit timestamps are inconsistent")]
    InvalidTimestamp,
    #[error("relay completion audit receipt lacks a typed outcome")]
    MissingOutcomeEvidence,
}
