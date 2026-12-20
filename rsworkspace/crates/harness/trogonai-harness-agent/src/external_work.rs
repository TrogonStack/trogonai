//! Identified external completions admitted independently of worker execution.

use std::num::NonZeroU64;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use trogonai_harness_host::handoff::HandoffError;
use trogonai_harness_host::journal::{JournalId, JournalSequence, JournalStoreError};
use trogonai_harness_types::{ContentHash, ToolCall};

use crate::portable_journal::{JournalError, JournalToolResult};

pub use crate::constants::{MAX_EXTERNAL_OPERATIONS, MAX_EXTERNAL_RESULT_BYTES, MAX_EXTERNAL_RETAINED_BYTES};

/// A producer selected by the host's admitted transport binding.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ProducerId(JournalId);

impl ProducerId {
    /// Validates a producer identity with the portable namespace bounds.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The admitted producer's opaque identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A host-issued identity for one admitted external operation.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExternalOperationId(JournalId);

impl ExternalOperationId {
    /// Validates an operation identity with the portable namespace bounds.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The original operation identity, preserved across dispatch retries.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A producer-issued identity preserved across redelivery of one result.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeliveryId(JournalId);

impl DeliveryId {
    /// Validates a delivery identity with the portable namespace bounds.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The producer's stable delivery identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// An opaque durable acceptance identity returned by the admitted service.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ExternalAcceptanceId(JournalId);

impl ExternalAcceptanceId {
    /// Validates a service acceptance identity with portable namespace bounds.
    pub fn new(value: impl Into<String>) -> Result<Self, JournalStoreError> {
        JournalId::new(value).map(Self)
    }

    /// The service's retained acceptance identity.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// Service evidence bound to the producer and exact host-admitted request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalAcceptance {
    /// The producer admitted by host configuration.
    pub producer: ProducerId,
    /// Original idempotency identity supplied to dispatch.
    pub operation: ExternalOperationId,
    /// Digest of the exact admitted request accepted by the service.
    pub request_digest: ContentHash,
    /// Service-issued durable acceptance identity.
    pub id: ExternalAcceptanceId,
}

/// Durable dispatch evidence; attempted work requires reconciliation before resend.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchState {
    /// Recorded intent has not crossed a dispatch attempt boundary.
    #[default]
    Prepared,
    /// An attempt was durable; its remote outcome is not yet acknowledged.
    Attempted,
    /// The admitted service acknowledged the exact original request.
    Accepted(ExternalAcceptance),
    /// The transport could not establish the remote outcome.
    Indeterminate,
    /// A trusted status lookup proved that no operation exists remotely.
    ReconciledAbsent,
    /// A terminal result was durably accepted for the operation.
    Completed,
}

impl DispatchState {
    fn is_prepared(&self) -> bool {
        matches!(self, Self::Prepared)
    }
}

/// A claim-authorized transition in one registered operation's dispatch evidence.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalDispatchTransition {
    /// Producer selected by host configuration.
    pub producer: ProducerId,
    /// Original operation identity; transitions never replace its request.
    pub operation: ExternalOperationId,
    /// A permitted successor dispatch state.
    pub state: DispatchState,
}

/// Evidence returned by a status lookup through the admitted service binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalLookup {
    /// The exact operation exists at the service.
    Accepted(ExternalAcceptance),
    /// The service confirms that the original operation was never accepted.
    Absent,
    /// The service cannot prove acceptance or absence.
    Unknown,
}

/// A transport cannot silently turn uncertainty into permission to resend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ExternalTransportError {
    /// The operation may have been accepted before communication failed.
    #[error("external transport outcome indeterminate")]
    Indeterminate,
    /// The service refused a changed payload under an existing identity.
    #[error("external operation payload conflict")]
    Conflict,
}

/// Host-owned authority checked at each distinct external I/O boundary.
///
/// Implementations use the current host claim, never callback or persisted data.
#[async_trait(?Send)]
pub trait ExternalDispatchAuthority {
    /// Refuses I/O after the current execution claim loses authority.
    fn check(&self) -> Result<(), HandoffError>;

    /// Awaits one confirmation of the current claim.
    ///
    /// The default is fail-closed: one synchronous check, including a busy lock.
    /// A host that can wait does so in its own override. Callers do not spin.
    async fn confirm(&self) -> Result<(), HandoffError> {
        self.check()
    }
}

/// Host-admitted external service I/O, independent of the portable executor.
#[async_trait(?Send)]
pub trait ExternalTransport {
    /// Producer identity bound by host configuration, never callback JSON.
    fn producer(&self) -> &ProducerId;

    /// Sends the exact registered operation with its original idempotency identity.
    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError>;

    /// Resolves an uncertain operation without creating another remote effect.
    async fn lookup(&self, operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError>;

    /// Dispatches under host authority; composite transports must guard each I/O.
    async fn dispatch_claimed(
        &self,
        operation: &RegisteredOperation,
        authority: &dyn ExternalDispatchAuthority,
    ) -> Result<ExternalAcceptance, ExternalTransportError> {
        // Confirmation is one awaited host decision. A busy lock is not retried
        // here, and a completed dispatch is not polled again while the second
        // confirmation is outstanding.
        authority
            .confirm()
            .await
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        let result = self.dispatch(operation).await;
        authority
            .confirm()
            .await
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        result
    }

    /// Looks up under host authority without creating a new remote effect.
    async fn lookup_claimed(
        &self,
        operation: &RegisteredOperation,
        authority: &dyn ExternalDispatchAuthority,
    ) -> Result<ExternalLookup, ExternalTransportError> {
        authority
            .confirm()
            .await
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        let result = self.lookup(operation).await;
        authority
            .confirm()
            .await
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        result
    }
}

/// An operation bound to an already recorded tool intent and admitted request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegisteredOperation {
    /// Host-issued operation identity.
    pub id: ExternalOperationId,
    /// The exact recorded tool call, including its original arguments.
    pub call: ToolCall,
    /// Digest of the host-admitted request, including its endpoint binding.
    pub request_digest: ContentHash,
}

/// An acknowledged durable input position, never execution authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalReceipt {
    /// Host-admitted producer binding.
    pub producer: ProducerId,
    /// The operation whose result was accepted.
    pub operation: ExternalOperationId,
    /// Stable producer delivery identity.
    pub delivery: DeliveryId,
    /// Journal position that acknowledged the result.
    pub sequence: JournalSequence,
}

/// An accepted external completion awaiting explicit claimed application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PendingExternalResult {
    /// The original durable acceptance receipt.
    pub receipt: ExternalReceipt,
    /// Exact model-facing completion, distinct from a follow-up prompt.
    pub result: JournalToolResult,
}

/// A host registration's retained completion and closure accounting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalOperation {
    pub(crate) producer: ProducerId,
    pub(crate) registration: RegisteredOperation,
    pub(crate) turn: NonZeroU64,
    pub(crate) closed: bool,
    pub(crate) result: Option<PendingExternalResult>,
    pub(crate) applied: bool,
    #[serde(default, skip_serializing_if = "DispatchState::is_prepared")]
    pub(crate) dispatch: DispatchState,
}

impl ExternalOperation {
    /// Durable dispatch evidence, with accepted terminal results taking precedence.
    #[must_use]
    pub fn dispatch_state(&self) -> DispatchState {
        if self.result.is_some() {
            DispatchState::Completed
        } else {
            self.dispatch.clone()
        }
    }
    /// The producer that may deliver this operation's completion.
    #[must_use]
    pub const fn producer(&self) -> &ProducerId {
        &self.producer
    }

    /// The exact request and tool intent admitted by the host.
    #[must_use]
    pub const fn registration(&self) -> &RegisteredOperation {
        &self.registration
    }

    /// Whether the original turn or completion has closed this registration.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// The retained receipt, including after application or turn closure.
    #[must_use]
    pub const fn accepted_result(&self) -> Option<&PendingExternalResult> {
        self.result.as_ref()
    }

    /// Whether the journal proves no request or result exists for this operation,
    /// so a call answered without it leaves no remote work behind.
    pub(crate) const fn never_sent(&self) -> bool {
        self.result.is_none() && matches!(self.dispatch, DispatchState::Prepared | DispatchState::ReconciledAbsent)
    }

    /// Whether the completion was explicitly applied by a claimed worker.
    #[must_use]
    pub const fn is_applied(&self) -> bool {
        self.applied
    }

    /// An accepted result that still belongs to its pending original turn.
    #[must_use]
    pub fn pending_result(&self) -> Option<&PendingExternalResult> {
        (!self.closed && !self.applied)
            .then_some(self.result.as_ref())
            .flatten()
    }
}

/// A producer binding and exact operation to register under worker authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalRegistration {
    /// Host-admitted producer identity.
    pub producer: ProducerId,
    /// Exact tool intent and host request digest.
    pub operation: RegisteredOperation,
}

/// A completion envelope whose session scope is supplied by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalDelivery {
    /// Producer selected by the admitted transport.
    pub producer: ProducerId,
    /// Previously registered external operation.
    pub operation: ExternalOperationId,
    /// Producer-issued redelivery identity.
    pub delivery: DeliveryId,
    /// Exact completion of the registered tool intent.
    pub result: JournalToolResult,
}

/// Why identified external work could not be admitted or applied.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ExternalWorkError {
    /// An earlier attempt must be reconciled before another dispatch is admitted.
    #[error("external dispatch requires reconciliation")]
    NeedsReconciliation,
    /// The host has no admitted operation for the supplied identity.
    #[error("unknown external operation")]
    UnknownOperation,
    /// A retained identity was reused with different request or completion bytes.
    #[error("conflicting external delivery")]
    Conflict,
    /// The admitted operation does not match retained tool intent.
    #[error("invalid external operation")]
    Invalid,
    /// An event or retained identity would exceed the admission bounds.
    #[error("external work capacity exceeded")]
    TooLarge,
    /// The host does not support external work at this boundary.
    #[error("external work unsupported")]
    Unsupported,
    /// A write may have persisted; reopen and retry only its original identity.
    #[error("external work acknowledgement indeterminate")]
    Indeterminate(JournalError),
    /// Journal persistence or replay could not acknowledge the transition.
    #[error(transparent)]
    Journal(#[from] JournalError),
    /// The worker has no current authority to register or apply work.
    #[error(transparent)]
    Authority(#[from] HandoffError),
}

#[cfg(test)]
mod tests;
