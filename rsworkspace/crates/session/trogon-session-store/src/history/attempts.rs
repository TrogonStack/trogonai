use std::collections::BTreeSet;

use super::{History, valid_id, validate_claim};
use crate::{SessionError, SessionKey, wire};

/// Attempt IDs stay reserved after retirement. Replay and the command path
/// use the same predecessor and evidence checks.
#[derive(Default)]
pub(super) struct Attempts {
    ids: BTreeSet<String>,
    last: Option<String>,
}

impl Attempts {
    pub(super) fn validate_start(
        &self,
        key: &SessionKey,
        session: &wire::SessionStarted,
        value: &wire::ExecutionAttemptStarted,
    ) -> Result<(), SessionError> {
        if value.session_id != key.session_id()
            || !valid_id(&value.execution_attempt_id)
            || self.ids.contains(&value.execution_attempt_id)
            || value.session_execution_plan_digest != session.execution_plan.plan_digest
            || value.attempt_number != self.ids.len() as u64 + 1
            || value.previous_attempt_id.as_deref().unwrap_or_default() != self.last.as_deref().unwrap_or_default()
            || value.restored_checkpoint.is_set()
            || !value.started_at.is_set()
            || !valid_time(value.started_at.seconds, value.started_at.nanos)
            || !value.host_artifact_ref.is_set()
        {
            return Err(SessionError::UnsupportedHistory);
        }
        validate_claim(&value.host_artifact_ref)
    }

    pub(super) fn observe(&mut self, id: &str) {
        self.ids.insert(id.to_owned());
        self.last = Some(id.to_owned());
    }
}

fn valid_time(seconds: i64, nanos: i32) -> bool {
    (-62_135_596_800..=253_402_300_799).contains(&seconds) && (0..1_000_000_000).contains(&nanos)
}

pub(super) fn validate_ready(
    key: &SessionKey,
    started: &wire::ExecutionAttemptStarted,
    value: &wire::ExecutionAttemptReady,
) -> Result<(), SessionError> {
    if value.session_id != key.session_id()
        || value.execution_attempt_id != started.execution_attempt_id
        || !value.ready_at.is_set()
        || !valid_time(value.ready_at.seconds, value.ready_at.nanos)
        || !value.ready_attestation_ref.is_set()
    {
        return Err(SessionError::UnsupportedHistory);
    }
    validate_claim(&value.ready_attestation_ref)
}

impl History {
    pub(crate) fn validate_start(
        &self,
        key: &SessionKey,
        value: &wire::ExecutionAttemptStarted,
    ) -> Result<(), SessionError> {
        if self.terminal || self.attempt.is_some() {
            return Err(SessionError::SourceChanged);
        }
        self.attempts.validate_start(key, &self.started.value, value)
    }

    pub(crate) fn validate_ready(
        &self,
        key: &SessionKey,
        value: &wire::ExecutionAttemptReady,
    ) -> Result<(), SessionError> {
        if self.terminal || self.ready.is_some() {
            return Err(SessionError::SourceChanged);
        }
        let started = self.attempt.as_ref().ok_or(SessionError::SourceChanged)?;
        validate_ready(key, &started.value, value)
    }
}

pub(crate) struct Retired {
    pub(super) start: super::OriginalFact<wire::ExecutionAttemptStarted>,
    pub(super) ready: Option<super::OriginalFact<wire::ExecutionAttemptReady>>,
    pub(crate) end: super::OriginalFact<wire::ExecutionAttemptEnded>,
}

impl History {
    pub(crate) fn end_source(&self) -> Option<crate::AttemptSource<'_>> {
        self.attempt_source().or_else(|| {
            self.retired.as_ref().map(|retired| crate::AttemptSource {
                started: &retired.start.value,
                original_started: &retired.start.original,
                ready: retired.ready.as_ref().map(|fact| &fact.value),
                original_ready: retired.ready.as_ref().map(|fact| fact.original.as_slice()),
            })
        })
    }
}

pub(crate) fn validate_end(
    key: &SessionKey,
    started: &wire::ExecutionAttemptStarted,
    value: &wire::ExecutionAttemptEnded,
) -> Result<(), SessionError> {
    if value.session_id != key.session_id()
        || value.execution_attempt_id != started.execution_attempt_id
        || value
            .outcome
            .as_known()
            .is_none_or(|outcome| outcome == wire::AttemptOutcome::ATTEMPT_OUTCOME_UNSPECIFIED)
        || !value.ended_at.is_set()
        || !valid_time(value.ended_at.seconds, value.ended_at.nanos)
    {
        return Err(SessionError::UnsupportedHistory);
    }
    Ok(())
}
