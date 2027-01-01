use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{AuditCorrelationId, InvocationId};

/// The durable audit acknowledgement for one accepted invocation.
///
/// The audit writer creates this only after the acceptance fact is
/// acknowledged. It is evidence for the executor's own fail-closed gate; the
/// broker independently reloads and verifies the authoritative fact.
#[derive(Clone, Debug, PartialEq)]
pub struct RelayAuditAcknowledgement {
    event_id: String,
    stream: String,
    sequence: u64,
    invocation_id: InvocationId,
    correlation_id: AuditCorrelationId,
}

impl RelayAuditAcknowledgement {
    pub fn from_durable_ack(
        event_id: impl Into<String>,
        stream: impl Into<String>,
        sequence: u64,
        invocation_id: InvocationId,
        correlation_id: AuditCorrelationId,
    ) -> Option<Self> {
        let event_id = event_id.into();
        let stream = stream.into();
        if event_id.is_empty() {
            return None;
        }
        if stream.is_empty() {
            return None;
        }
        if sequence == 0 {
            return None;
        }
        if invocation_id.value.is_empty() || correlation_id.value.is_empty() {
            return None;
        }
        Some(Self {
            event_id,
            stream,
            sequence,
            invocation_id,
            correlation_id,
        })
    }

    pub fn event_id(&self) -> &str {
        &self.event_id
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub const fn sequence(&self) -> u64 {
        self.sequence
    }

    pub const fn invocation_id(&self) -> &InvocationId {
        &self.invocation_id
    }

    pub const fn correlation_id(&self) -> &AuditCorrelationId {
        &self.correlation_id
    }
}
