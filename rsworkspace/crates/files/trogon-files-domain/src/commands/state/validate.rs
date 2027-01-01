use std::collections::HashSet;

use trogonai_base_proto::convert::datetime_from_timestamp;
use trogonai_files_proto::imports::{AttemptOutcomeKind, state_v1alpha1 as state};
use trogonai_files_proto::types_v1alpha1 as types;

use super::StateInvariantError as Error;
use crate::commands::domain::{
    AbandonmentCause, AttemptNumber, ClaimCheck, ConnectionResourceName, DeclaredFile, FetchFailureReason,
    FileImportId, ProviderFileRef, ProviderLocation, RequesterRef,
};

/// Check the entire decoded snapshot once. Evolution checks only the data an
/// event adds, so replay never scans the accumulated attempts at every step.
pub(super) fn snapshot(state: &state::State) -> Result<(), Error> {
    let Some(id) = state.file_import_id.as_option() else {
        return if state == &state::State::default() {
            Ok(())
        } else {
            Err(Error::PartialImport)
        };
    };
    FileImportId::try_from(id).map_err(|_| Error::InvalidField("file_import_id"))?;
    state.max_bytes.ok_or(Error::MissingMaxBytes)?;
    let provider = state.provider_ref.as_option().ok_or(Error::MissingProviderRef)?;
    ProviderFileRef::try_from(provider).map_err(|_| Error::UnreadableProviderRef)?;
    let declared = state.declared.as_option().ok_or(Error::InvalidField("declared"))?;
    DeclaredFile::try_from(declared).map_err(|_| Error::InvalidField("declared"))?;
    if let Some(location) = state.location_hint.as_option() {
        ProviderLocation::try_from(location).map_err(|_| Error::InvalidField("location_hint"))?;
    }
    let connection = state.connection.as_option().ok_or(Error::MissingConnection)?;
    ConnectionResourceName::try_from(connection).map_err(|_| Error::InvalidField("connection"))?;
    if state.requesters.is_empty() {
        return Err(Error::NoRequesters);
    }
    let mut seen = HashSet::new();
    for recorded in &state.requesters {
        requester(recorded)?;
        if !seen.insert(&recorded.value) {
            return Err(Error::DuplicateRequester);
        }
    }

    let latest = state.attempts.last().ok_or(Error::NoAttempts)?;
    for (attempt, expected) in state.attempts.iter().zip(AttemptNumber::FIRST.get()..) {
        let number = attempt.number;
        if number != expected {
            return Err(Error::AttemptOutOfSequence {
                attempt: number,
                expected,
            });
        }
        timing(attempt)?;
        let Some(outcome) = attempt.outcome.as_option() else {
            if number != latest.number {
                return Err(Error::OpenBeforeLatest { attempt: number });
            }
            continue;
        };
        match &outcome.kind {
            Some(AttemptOutcomeKind::Stored(value)) => {
                if number != latest.number {
                    return Err(Error::StoredBeforeLatest { attempt: number });
                }
                stored(number, value)?;
            }
            Some(AttemptOutcomeKind::Failed(value)) => failed(number, value)?,
            None => return Err(Error::EmptyOutcome { attempt: number }),
        }
    }
    Ok(())
}

pub(super) fn requester(value: &types::RequesterRef) -> Result<(), Error> {
    RequesterRef::try_from(value)
        .map(|_| ())
        .map_err(|_| Error::InvalidField("requester_ref"))
}

pub(super) fn timing(value: &state::Attempt) -> Result<(), Error> {
    let attempt = value.number;
    match (value.started_at.as_option(), value.attempt_deadline.as_option()) {
        (None, None) => Ok(()),
        (Some(start), Some(deadline)) => {
            let start = datetime_from_timestamp(start).map_err(|_| Error::InvalidAttemptField {
                attempt,
                field: "started_at",
            })?;
            let deadline = datetime_from_timestamp(deadline).map_err(|_| Error::UnreadableDeadline { attempt })?;
            if deadline <= start {
                return Err(Error::InvalidAttemptField {
                    attempt,
                    field: "attempt_deadline",
                });
            }
            Ok(())
        }
        (Some(_), None) => Err(Error::StartedWithoutDeadline { attempt }),
        (None, Some(_)) => Err(Error::DeadlineWithoutStart { attempt }),
    }
}

pub(super) fn stored(attempt: u32, value: &state::StoredOutcome) -> Result<(), Error> {
    let invalid = |field| Error::InvalidAttemptField { attempt, field };
    let claim = value.claim_check.as_option().ok_or_else(|| invalid("claim_check"))?;
    ClaimCheck::try_from(claim).map_err(|_| invalid("claim_check"))?;
    let stored_at = value.stored_at.as_option().ok_or_else(|| invalid("stored_at"))?;
    datetime_from_timestamp(stored_at).map_err(|_| invalid("stored_at"))?;
    Ok(())
}

pub(super) fn failed(attempt: u32, value: &state::FailedOutcome) -> Result<(), Error> {
    let invalid = |field| Error::InvalidAttemptField { attempt, field };
    let reason = FetchFailureReason::try_from(&value.reason).map_err(|_| invalid("reason"))?;
    if let Some(observed_at) = value.observed_at.as_option() {
        datetime_from_timestamp(observed_at).map_err(|_| invalid("observed_at"))?;
    }
    match (reason, value.abandonment_cause.as_ref()) {
        (FetchFailureReason::AttemptAbandoned, Some(cause)) => {
            AbandonmentCause::try_from(cause).map_err(|_| invalid("abandonment_cause"))?;
        }
        (FetchFailureReason::AttemptAbandoned, None) | (_, Some(_)) => return Err(invalid("abandonment_cause")),
        (_, None) => {}
    }
    Ok(())
}
