use trogon_semconv::attribute;

use crate::execution::write_precondition_attribute;
use crate::{
    AdmissionError, CommandId, Headers, ReplayBounds, StreamPosition, StreamWritePrecondition, WritePrecondition,
    resolve_write_precondition,
};

/// Inputs shared by the attempts of one admitted command. Only the runtime
/// constructs this value, after acquiring a permit and checking authorization.
#[non_exhaustive]
pub struct Attempt<'a, E, C, S, G> {
    /// Stream store used for replay and the guarded append.
    pub store: &'a E,
    /// The command authorized for this invocation.
    pub command: &'a C,
    /// Snapshot store and policies selected for the adapter.
    pub snapshots: &'a S,
    /// Source of event IDs when no explicit or derived ID is available.
    pub generator: &'a G,
    /// Limits on the total replay and each individual read.
    pub bounds: ReplayBounds,
    /// Write requirement after applying any empty-stream constraint.
    pub declared: WritePrecondition,
    pub(super) expected_revision: Option<StreamPosition>,
    /// Metadata to attach to each event in the batch.
    pub headers: Headers,
    /// Identity used to derive stable event IDs across retries.
    pub command_id: Option<CommandId>,
}

impl<E, C, S, G> Attempt<'_, E, C, S, G> {
    /// Combines the command's write requirement with the caller's revision
    /// and the tail observed by this attempt.
    pub fn resolve_precondition(
        &self,
        observed: Option<StreamPosition>,
    ) -> Result<StreamWritePrecondition, AdmissionError> {
        let precondition = resolve_write_precondition(self.declared, self.expected_revision, observed)
            .map_err(AdmissionError::PreconditionConflict)?;
        tracing::Span::current().record(
            attribute::WRITE_PRECONDITION,
            write_precondition_attribute(precondition).as_str(),
        );
        Ok(precondition)
    }
}
