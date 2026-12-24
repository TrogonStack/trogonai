//! Letting go of the background commands an older runtime left behind.
//!
//! What happens once, on the way in, is a handover rather than a cleanup: a
//! record that still claims to be running is checked against the machine, and
//! the process is ended only when the identity it was filed under is still the
//! identity the process id names. A host that cannot say either way is counted
//! and left alone, because a process still serving requests must not be killed
//! on the strength of a host that would say that about anything.
//!
//! Either way the record and the log go, so the next session finds nothing to
//! migrate. That is what makes this safe to call on every activation.

use crate::constants::LEGACY_BACKGROUND_MIGRATION_LOCK_DEADLINE as LOCK_DEADLINE;
use crate::constants::LEGACY_BACKGROUND_MIGRATION_MAX_RECORD_BYTES as MAX_RECORD_BYTES;
use crate::constants::LEGACY_BACKGROUND_MIGRATION_MAX_RECORDS as MAX_RECORDS;
use crate::constants::LEGACY_BACKGROUND_MIGRATION_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::MIGRATION_LOCK_NAME;

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::process_token::{ProcessInstanceToken, TokenMatch};

use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};

/// What one pass over a session's leftovers came to.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Outcome {
    /// Records unfiled, whatever each of them turned out to say.
    pub records_removed: usize,
    /// Logs unfiled.
    pub logs_removed: usize,
    /// Processes this pass ended.
    pub processes_signaled: usize,
    /// Records whose process could not be identified either way.
    pub identities_unavailable: usize,
}

/// Why a session's leftovers could not be migrated.
#[derive(Debug, thiserror::Error)]
pub enum MigrationError {
    /// More records or logs are filed there than the runtime files.
    #[error("more legacy background entries than trogonai files")]
    TooLarge,
    /// What is filed as a record is not one.
    #[error("a legacy background record trogonai cannot read")]
    InvalidRecord,
    /// The session's private state refused.
    #[error(transparent)]
    Child(#[from] ChildStoreError),
}

/// Hands back every background process this session still claims.
///
/// Returns an empty [`Outcome`] for the session that has nothing filed, without
/// taking the lock: that is every session after the first pass, and the cost of
/// this call has to be nothing for it to sit on the activation path.
///
/// # Errors
///
/// Returns [`MigrationError::TooLarge`] when more is filed there than the runtime files,
/// and [`MigrationError::Child`] when the session's private state refuses. A
/// single record that cannot be read is traced and unfiled rather than failing
/// the pass, because a record the runtime cannot read is exactly the record that has to
/// go.
pub async fn migrate(
    capability: &mut SessionChildCapability,
    processes: &dyn BackgroundProcesses,
    clock: &dyn Clock,
    timer: &dyn Timer,
    cancel: &CancelToken,
    tracer: &Tracer,
) -> Result<Outcome, MigrationError> {
    let record_probe = capability.iterate(ManagedChildKind::BackgroundRecords).await?;
    let log_probe = capability.iterate(ManagedChildKind::BackgroundLogs).await?;
    let has_records = record_probe.iter().any(|name| name.as_str() != MIGRATION_LOCK_NAME);
    if !has_records && log_probe.is_empty() {
        return Ok(Outcome::default());
    }

    let lock_name = ManagedName::new(MIGRATION_LOCK_NAME)?;
    let _lock = capability
        .acquire_timed_advisory_lock(
            ManagedChildKind::BackgroundRecords,
            &lock_name,
            LOCK_DEADLINE,
            clock,
            timer,
            cancel,
        )
        .await?;

    let mut outcome = Outcome::default();
    let records = capability.iterate(ManagedChildKind::BackgroundRecords).await?;
    if records.len() > MAX_RECORDS {
        return Err(MigrationError::TooLarge);
    }
    for name in records {
        if name.as_str() == MIGRATION_LOCK_NAME {
            continue;
        }
        if let Err(error) = migrate_record(capability, processes, &name, &mut outcome).await {
            tracer.write_log(
                TRACE_SCOPE,
                format_args!(
                    "legacy background record migration degraded name={} err={error}",
                    name.as_str()
                ),
            );
        }
        unfile(capability, ManagedChildKind::BackgroundRecords, &name).await?;
        outcome.records_removed += 1;
    }

    let logs = capability.iterate(ManagedChildKind::BackgroundLogs).await?;
    if logs.len() > MAX_RECORDS {
        return Err(MigrationError::TooLarge);
    }
    for name in logs {
        unfile(capability, ManagedChildKind::BackgroundLogs, &name).await?;
        outcome.logs_removed += 1;
    }
    Ok(outcome)
}

/// Ends the process one record names, when the machine still agrees it is that
/// process.
async fn migrate_record(
    capability: &mut SessionChildCapability,
    processes: &dyn BackgroundProcesses,
    name: &ManagedName,
    outcome: &mut Outcome,
) -> Result<(), MigrationError> {
    let file = capability
        .open_file_read_only(ManagedChildKind::BackgroundRecords, name)
        .await?;
    let bytes = file.read_to_end(MAX_RECORD_BYTES).await?;
    let Ok(serde_json::Value::Object(object)) = serde_json::from_slice(&bytes) else {
        return Err(MigrationError::InvalidRecord);
    };
    let Some("running") = string_field(&object, "state") else {
        return Ok(());
    };
    let Some(pid) = string_field(&object, "pid") else {
        return Ok(());
    };
    let Some(token_text) = string_field(&object, "process_token") else {
        outcome.identities_unavailable += 1;
        return Ok(());
    };
    let Ok(token) = token_text.parse::<ProcessInstanceToken>() else {
        outcome.identities_unavailable += 1;
        return Ok(());
    };
    match processes.match_token(pid, &token) {
        TokenMatch::Matched => {
            if processes.signal_process(pid, &token).is_err() {
                outcome.identities_unavailable += 1;
                return Ok(());
            }
        }
        TokenMatch::Missing | TokenMatch::Mismatched => return Ok(()),
        TokenMatch::Unavailable => {
            outcome.identities_unavailable += 1;
            return Ok(());
        }
    }
    outcome.processes_signaled += 1;
    Ok(())
}

/// Unfiles an entry, treating one that is already gone as gone.
async fn unfile(
    capability: &mut SessionChildCapability,
    kind: ManagedChildKind,
    name: &ManagedName,
) -> Result<(), MigrationError> {
    match capability.delete(kind, name).await {
        Ok(()) | Err(ChildStoreError::NotFound) => Ok(()),
        Err(error) => Err(MigrationError::Child(error)),
    }
}

/// What a record says under `name`, when it says a string there.
fn string_field<'record>(
    object: &'record serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Option<&'record str> {
    object.get(name)?.as_str()
}

#[cfg(test)]
#[path = "legacy_background_migration_tests.rs"]
mod tests;
