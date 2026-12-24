//! A newer nested value must not look like corruption to an older recovery reader.

use trogonai_harness_types::execution::ExecutionMemory;
use trogonai_harness_types::history::HistoryTurn;

use crate::durable_state::{DurableSessionState, RecoveryCheckpoint};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum FormatRequirement {
    Base,
    ExtendedExecution,
    ExternalObservation,
    ToolMemory,
    /// A preference change that names a provider.
    ///
    /// Only the event log tells it apart: a reader older than this refuses
    /// the frame's unknown key as corruption, so the frame takes a schema
    /// that reader refuses cleanly instead. Every other format already
    /// allowed the key, and stays where tool memory put it.
    ProviderChange,
    /// A turn that names the agent definition it ran under.
    ///
    /// The digest lives on the turn, not in its execution memory, so execution
    /// and recovery schemas stay where they were; every format that stores
    /// whole turns moves past the readers that would refuse the turn's new key
    /// as corruption.
    TurnDefinition,
}

impl FormatRequirement {
    /// The newest requirement any writer may publish, and so the newest schema any reader accepts.
    pub(crate) const NEWEST: Self = Self::TurnDefinition;

    pub(crate) fn execution(execution: &ExecutionMemory) -> Self {
        if execution
            .tool_steps
            .iter()
            .flat_map(|step| &step.tool_results)
            .any(|result| {
                let memory = &result.memory;
                !memory.images().is_empty()
                    || memory.images_unavailable()
                    || memory.image_unavailable_cause().is_some()
                    || memory.coverage() != memory.observations().and_then(|value| value.coverage)
            })
        {
            return Self::ToolMemory;
        }
        if !execution.external_observations.is_empty() {
            return Self::ExternalObservation;
        }
        if !execution.context_notes.is_empty()
            || execution.initial_runtime_context.is_some()
            || execution
                .tool_steps
                .iter()
                .flat_map(|step| &step.tool_results)
                .any(|result| {
                    result
                        .memory
                        .committed_file()
                        .is_some_and(|file| file.review_lines.is_some())
                })
        {
            Self::ExtendedExecution
        } else {
            Self::Base
        }
    }

    pub(crate) fn turn(turn: &HistoryTurn) -> Self {
        let requirement = turn.execution().map_or(Self::Base, Self::execution);
        if turn.definition().is_some() {
            requirement.max(Self::TurnDefinition)
        } else {
            requirement
        }
    }

    pub(crate) fn checkpoint(checkpoint: &RecoveryCheckpoint) -> Self {
        if checkpoint.disposition == crate::RecoveryCheckpointDisposition::HistoryOnly
            || matches!(
                checkpoint.authority.credential_source,
                Some(
                    trogonai_harness_types::CredentialSource::Configured
                        | trogonai_harness_types::CredentialSource::HostManaged
                )
            )
        {
            Self::ExtendedExecution.max(Self::execution(&checkpoint.execution))
        } else {
            Self::execution(&checkpoint.execution)
        }
    }

    pub(crate) fn state(state: &DurableSessionState) -> Self {
        let floor = if !state.reply_usage.is_empty()
            || !state.task_contract.is_empty()
            || !state.adopted_transcript.is_empty()
            || !state.component_images.is_empty()
        {
            Self::ExtendedExecution
        } else {
            Self::Base
        };
        state
            .history
            .turns()
            .iter()
            .map(Self::turn)
            .chain(state.recovery_checkpoint.iter().map(Self::checkpoint))
            .max()
            .unwrap_or(floor)
            .max(floor)
    }

    pub(crate) const fn execution_schema(self) -> u64 {
        match self {
            Self::Base => 13,
            Self::ExtendedExecution => 14,
            Self::ExternalObservation => 15,
            Self::ToolMemory => 16,
            Self::ProviderChange => 16,
            Self::TurnDefinition => 16,
        }
    }

    pub(crate) const fn event_schema(self) -> u64 {
        match self {
            Self::Base => 1,
            Self::ExtendedExecution => 2,
            Self::ExternalObservation => 3,
            Self::ToolMemory => 4,
            Self::ProviderChange => 5,
            Self::TurnDefinition => 6,
        }
    }

    pub(crate) const fn projection_schema(self) -> u64 {
        match self {
            Self::Base => 1,
            Self::ExtendedExecution => 2,
            Self::ExternalObservation => 3,
            Self::ToolMemory => 4,
            Self::ProviderChange => 4,
            Self::TurnDefinition => 5,
        }
    }

    pub(crate) const fn recovery_schema(self) -> u64 {
        match self {
            Self::Base => 2,
            Self::ExtendedExecution => 3,
            Self::ExternalObservation => 4,
            Self::ToolMemory => 5,
            Self::ProviderChange => 5,
            Self::TurnDefinition => 5,
        }
    }

    pub(crate) const fn metadata_schema(self) -> u8 {
        match self {
            Self::Base => 4,
            Self::ExtendedExecution => 5,
            Self::ExternalObservation => 6,
            Self::ToolMemory => 9,
            Self::ProviderChange => 9,
            Self::TurnDefinition => 10,
        }
    }
}
