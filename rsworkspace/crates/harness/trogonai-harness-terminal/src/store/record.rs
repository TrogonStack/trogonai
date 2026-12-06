//! What a store writes down for one terminal session.

use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::attention::{Attention, AttentionState};
use crate::authority::AuthorityGeneration;
use crate::checkpoint::ScreenRecovery;
use crate::cursor::{RawCursor, RawGap};
use crate::lifecycle::Lifecycle;
use crate::render::Dimensions;
use crate::request::SessionTimeout;
use crate::shell::Backend;
use trogonai_harness_types::{ProcessInstanceToken, SessionId};

use super::wire::JournalFile;
use super::{PER_SESSION_PAYLOAD_LIMIT, RECORD_SCHEMA_VERSION};

/// A [`PersistedTermination`] outside the range a process's real exit status
/// or terminating signal could ever be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("an exit code has to be in 0..=255, and a signal in 1..=255")]
pub struct InvalidPersistedTerminationError;

/// The name [`InvalidPersistedTerminationError`] had before every error type ended in `Error`.
pub type InvalidPersistedTermination = InvalidPersistedTerminationError;

/// How a session's child ended, as a store writes it down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedTermination {
    /// It ran to completion with this status.
    Exited(i32),
    /// It was ended by this signal.
    Signal(u32),
}

impl PersistedTermination {
    /// Whether this is a status or a signal a real process could report.
    ///
    /// # Errors
    ///
    /// [`InvalidPersistedTerminationError`] when an exit code is outside `0..=255`
    /// or a signal is outside `1..=255`.
    pub const fn validate(&self) -> Result<(), InvalidPersistedTerminationError> {
        match self {
            Self::Exited(code) => {
                if *code < 0 || *code > 255 {
                    return Err(InvalidPersistedTerminationError);
                }
            }
            Self::Signal(signal) => {
                if *signal == 0 || *signal > 255 {
                    return Err(InvalidPersistedTerminationError);
                }
            }
        }
        Ok(())
    }
}

/// A [`Record`] that does not hang together on its own terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a terminal record does not hang together")]
pub struct InvalidRecordError;

/// The name [`InvalidRecordError`] had before every error type ended in `Error`.
pub type InvalidRecord = InvalidRecordError;

/// What a store writes down for one terminal session.
#[derive(Debug, Clone, PartialEq)]
pub struct Record {
    /// The session this record belongs to.
    pub session_id: SessionId,
    /// The session that owns it, when it was opened on another's behalf.
    pub owner_session_id: SessionId,
    /// Which host it ran on.
    pub host_identity: String,
    /// Which backend ran it.
    pub backend_identity: String,
    /// The shell it ran.
    pub shell: String,
    /// Where it started.
    pub cwd: String,
    /// What it ran, when it was not a shell.
    pub command: Option<String>,
    /// How long it may run for, when it was opened with a limit.
    pub timeout_ms: Option<SessionTimeout>,
    /// When that limit falls due, once the child has started.
    pub timeout_at_ms: Option<i64>,
    /// Whether it was stopped for running past that limit.
    pub timed_out: bool,
    /// What runs the terminal.
    pub backend: Backend,
    /// Where its life stands.
    pub lifecycle: Lifecycle,
    /// Who is watching it and who may type.
    pub attention: AttentionState,
    /// How large its screen is.
    pub dimensions: Dimensions,
    /// The process id of the child, once it has one.
    pub pid: Option<String>,
    /// The token identifying that process, once it has one.
    pub process_token: Option<String>,
    /// The process id of whoever took it over from another session's holder.
    pub takeover_owner_pid: Option<String>,
    /// The token identifying that process.
    pub takeover_owner_process_token: Option<String>,
    /// How far a reader has got through its raw output.
    pub output_cursor: RawCursor,
    /// The earliest point in its raw output still available.
    pub available_from: RawCursor,
    /// The stretch of raw output that is missing, if any is.
    pub raw_gap: Option<RawGap>,
    /// Whether a reader starting from `available_from` sees exactly what was
    /// written, with nothing skipped.
    pub raw_replay_exact: bool,
    /// What its saved screen looks like, or why there is none.
    pub screen_recovery: ScreenRecovery,
    /// How many bytes its saved screen's payload is.
    pub checkpoint_payload_bytes: u64,
    /// How many bytes its journal files add up to.
    pub journal_payload_bytes: u64,
    /// The journal files holding its raw output.
    pub journal_files: Vec<JournalFile>,
    /// The journal file id through which cleanup has run.
    pub journal_cleanup_through: u64,
    /// How many times its saved screen has been replaced.
    pub checkpoint_generation: u64,
    /// The checkpoint generation cleanup has run through, if it has run.
    pub checkpoint_cleanup_generation: Option<u64>,
    /// The event id the next event written will carry.
    pub next_event_id: u64,
    /// The event id through which a reader has acknowledged events.
    pub acknowledged_event_id: u64,
    /// The event id through which events are missing.
    pub event_gap_through: u64,
    /// The event id through which cleanup has run.
    pub event_cleanup_through: u64,
    /// How many monitors are watching it.
    pub monitor_count: u16,
    /// Which hand-over of the terminal its authority belongs to.
    pub authority_generation: AuthorityGeneration,
    /// Whether its authority has been taken back.
    pub authority_revoked: bool,
    /// How its child ended, once it has.
    pub termination: Option<PersistedTermination>,
    /// When it was created.
    pub created_at_ms: i64,
    /// When it was last written.
    pub updated_at_ms: i64,
}

impl Record {
    /// Whether this record hangs together on its own terms.
    ///
    /// # Errors
    #[expect(
        clippy::too_many_lines,
        reason = "Kept together so admission decisions retain their ordering."
    )]
    pub fn validate(&self) -> Result<(), InvalidRecordError> {
        if self.host_identity.is_empty()
            || self.backend_identity.is_empty()
            || self.shell.is_empty()
            || self.cwd.is_empty()
            || !self.cwd.starts_with('/')
        {
            return Err(InvalidRecordError);
        }
        if self.available_from > self.output_cursor {
            return Err(InvalidRecordError);
        }
        let timeout_hangs_together = match (self.timeout_ms, self.timeout_at_ms) {
            (None, None) => !self.timed_out,
            (Some(_), None) => !self.timed_out,
            (None, Some(_)) => false,
            (Some(_), Some(deadline)) => deadline >= self.created_at_ms,
        };
        if !timeout_hangs_together {
            return Err(InvalidRecordError);
        }
        if let Some(gap) = self.raw_gap {
            let is_prefix_gap = gap.available_from() == self.available_from;
            if (!is_prefix_gap && gap.missing_from() < self.available_from) || gap.available_from() > self.output_cursor
            {
                return Err(InvalidRecordError);
            }
        }
        match &self.screen_recovery {
            ScreenRecovery::Available(checkpoint) => {
                if self.checkpoint_generation == 0 || self.checkpoint_payload_bytes == 0 {
                    return Err(InvalidRecordError);
                }
                if u64::from(checkpoint.payload_len().get()) != self.checkpoint_payload_bytes {
                    return Err(InvalidRecordError);
                }
                if checkpoint.applied_cursor() > self.output_cursor {
                    return Err(InvalidRecordError);
                }
            }
            ScreenRecovery::Unavailable(_) => {
                if self.checkpoint_generation != 0 || self.checkpoint_payload_bytes != 0 {
                    return Err(InvalidRecordError);
                }
            }
        }
        if self.next_event_id == 0
            || self.acknowledged_event_id >= self.next_event_id
            || self.event_gap_through >= self.next_event_id
            || self.event_cleanup_through >= self.next_event_id
            || self.event_cleanup_through > self.acknowledged_event_id.max(self.event_gap_through)
        {
            return Err(InvalidRecordError);
        }
        let mut journal_bytes: u64 = 0;
        let mut internal_gap_seen = false;
        for (index, file) in self.journal_files.iter().enumerate() {
            file.validate().map_err(|_| InvalidRecordError)?;
            journal_bytes = journal_bytes
                .checked_add(file.payload_bytes)
                .ok_or(InvalidRecordError)?;
            if index == 0 {
                if file.range.start() != self.available_from {
                    return Err(InvalidRecordError);
                }
            } else {
                let previous = &self.journal_files[index - 1];
                if file.file_id <= previous.file_id {
                    return Err(InvalidRecordError);
                }
                if previous.range.end() != file.range.start() {
                    let gap = self.raw_gap.ok_or(InvalidRecordError)?;
                    if internal_gap_seen
                        || previous.range.end() != gap.missing_from()
                        || file.range.start() != gap.available_from()
                    {
                        return Err(InvalidRecordError);
                    }
                    internal_gap_seen = true;
                }
            }
        }
        if let Some(gap) = self.raw_gap {
            let prefix_gap = gap.available_from() == self.available_from;
            if !prefix_gap && !internal_gap_seen {
                return Err(InvalidRecordError);
            }
        }
        if journal_bytes != self.journal_payload_bytes {
            return Err(InvalidRecordError);
        }
        if self.journal_files.is_empty() {
            if self.journal_payload_bytes != 0 || self.available_from != self.output_cursor {
                return Err(InvalidRecordError);
            }
        } else if self.journal_files[self.journal_files.len() - 1].range.end() != self.output_cursor {
            return Err(InvalidRecordError);
        }
        if let Some(termination) = &self.termination {
            termination.validate().map_err(|_| InvalidRecordError)?;
        }
        if let Some(token) = &self.process_token {
            ProcessInstanceToken::from_str(token).map_err(|_| InvalidRecordError)?;
        }
        if self.takeover_owner_pid.is_none() != self.takeover_owner_process_token.is_none() {
            return Err(InvalidRecordError);
        }
        let human_takeover = self.attention.attention() == Attention::UserTakeover;
        if human_takeover != self.takeover_owner_pid.is_some() {
            return Err(InvalidRecordError);
        }
        if let Some(pid) = &self.takeover_owner_pid {
            pid.parse::<i32>().map_err(|_| InvalidRecordError)?;
            let token = self
                .takeover_owner_process_token
                .as_ref()
                .expect("checked to be present alongside takeover_owner_pid above");
            ProcessInstanceToken::from_str(token).map_err(|_| InvalidRecordError)?;
        }
        let payload_total = self
            .checkpoint_payload_bytes
            .checked_add(self.journal_payload_bytes)
            .ok_or(InvalidRecordError)?;
        if payload_total > PER_SESSION_PAYLOAD_LIMIT {
            return Err(InvalidRecordError);
        }
        Ok(())
    }
}

const fn default_record_schema_version() -> u16 {
    RECORD_SCHEMA_VERSION
}

/// What a store writes down for one terminal session, as it sits on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordWire {
    /// The version this was written under.
    #[serde(default = "default_record_schema_version")]
    pub schema_version: u16,
    /// The session this record belongs to.
    pub session_id: SessionId,
    /// The session that owns it, when it was opened on another's behalf.
    pub owner_session_id: SessionId,
    /// Which host it ran on.
    pub host_identity: String,
    /// Which backend ran it.
    pub backend_identity: String,
    /// The shell it ran.
    pub shell: String,
    /// Where it started.
    pub cwd: String,
    /// What it ran, when it was not a shell.
    pub command: Option<String>,
    /// How long it may run for, when it was opened with a limit.
    #[serde(default)]
    pub timeout_ms: Option<SessionTimeout>,
    /// When that limit falls due, once the child has started.
    #[serde(default)]
    pub timeout_at_ms: Option<i64>,
    /// Whether it was stopped for running past that limit.
    #[serde(default)]
    pub timed_out: bool,
    /// What runs the terminal.
    pub backend: Backend,
    /// Where its life stands.
    pub lifecycle: Lifecycle,
    /// Who is watching it and who may type.
    pub attention: AttentionState,
    /// How large its screen is.
    pub dimensions: Dimensions,
    /// The process id of the child, once it has one.
    pub pid: Option<String>,
    /// The token identifying that process, once it has one.
    pub process_token: Option<String>,
    /// The process id of whoever took it over from another session's holder.
    #[serde(default)]
    pub takeover_owner_pid: Option<String>,
    /// The token identifying that process.
    #[serde(default)]
    pub takeover_owner_process_token: Option<String>,
    /// How far a reader has got through its raw output.
    pub output_cursor: RawCursor,
    /// The earliest point in its raw output still available.
    pub available_from: RawCursor,
    /// The stretch of raw output that is missing, if any is.
    pub raw_gap: Option<RawGap>,
    /// Whether a reader starting from `available_from` sees exactly what was
    /// written, with nothing skipped.
    #[serde(default)]
    pub raw_replay_exact: bool,
    /// What its saved screen looks like, or why there is none.
    pub screen_recovery: ScreenRecovery,
    /// How many bytes its saved screen's payload is.
    pub checkpoint_payload_bytes: u64,
    /// How many bytes its journal files add up to.
    pub journal_payload_bytes: u64,
    /// The journal files holding its raw output.
    pub journal_files: Vec<JournalFile>,
    /// The journal file id through which cleanup has run.
    pub journal_cleanup_through: u64,
    /// How many times its saved screen has been replaced.
    pub checkpoint_generation: u64,
    /// The checkpoint generation cleanup has run through, if it has run.
    pub checkpoint_cleanup_generation: Option<u64>,
    /// The event id the next event written will carry.
    pub next_event_id: u64,
    /// The event id through which a reader has acknowledged events.
    pub acknowledged_event_id: u64,
    /// The event id through which events are missing.
    pub event_gap_through: u64,
    /// The event id through which cleanup has run.
    pub event_cleanup_through: u64,
    /// How many monitors are watching it.
    pub monitor_count: u16,
    /// Which hand-over of the terminal its authority belongs to.
    pub authority_generation: AuthorityGeneration,
    /// Whether its authority has been taken back.
    pub authority_revoked: bool,
    /// How its child ended, once it has.
    pub termination: Option<PersistedTermination>,
    /// When it was created.
    pub created_at_ms: i64,
    /// When it was last written.
    pub updated_at_ms: i64,
}

/// A [`Record`], as it is written down.
pub(crate) fn record_wire(record: &Record) -> RecordWire {
    RecordWire {
        schema_version: RECORD_SCHEMA_VERSION,
        session_id: record.session_id.clone(),
        owner_session_id: record.owner_session_id.clone(),
        host_identity: record.host_identity.clone(),
        backend_identity: record.backend_identity.clone(),
        shell: record.shell.clone(),
        cwd: record.cwd.clone(),
        command: record.command.clone(),
        backend: record.backend,
        lifecycle: record.lifecycle,
        attention: record.attention,
        dimensions: record.dimensions,
        pid: record.pid.clone(),
        process_token: record.process_token.clone(),
        timeout_ms: record.timeout_ms,
        timeout_at_ms: record.timeout_at_ms,
        timed_out: record.timed_out,
        takeover_owner_pid: record.takeover_owner_pid.clone(),
        takeover_owner_process_token: record.takeover_owner_process_token.clone(),
        output_cursor: record.output_cursor,
        available_from: record.available_from,
        raw_gap: record.raw_gap,
        raw_replay_exact: record.raw_replay_exact,
        screen_recovery: record.screen_recovery,
        checkpoint_payload_bytes: record.checkpoint_payload_bytes,
        journal_payload_bytes: record.journal_payload_bytes,
        journal_files: record.journal_files.clone(),
        journal_cleanup_through: record.journal_cleanup_through,
        checkpoint_generation: record.checkpoint_generation,
        checkpoint_cleanup_generation: record.checkpoint_cleanup_generation,
        next_event_id: record.next_event_id,
        acknowledged_event_id: record.acknowledged_event_id,
        event_gap_through: record.event_gap_through,
        event_cleanup_through: record.event_cleanup_through,
        monitor_count: record.monitor_count,
        authority_generation: record.authority_generation,
        authority_revoked: record.authority_revoked,
        termination: record.termination,
        created_at_ms: record.created_at_ms,
        updated_at_ms: record.updated_at_ms,
    }
}

/// A stored terminal record that will not parse or does not hang together.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ParseRecordError {
    /// The bytes are not valid JSON for a [`RecordWire`].
    #[error("that is not valid JSON for a terminal record")]
    Invalid,
    /// The bytes were written under a schema this store cannot read.
    #[error("that terminal record was written under a schema this store cannot read")]
    UnsupportedSchema,
    /// The bytes parsed, but the record they describe does not hang together.
    #[error(transparent)]
    Record(#[from] InvalidRecordError),
}

/// A [`Record`], read back from what [`record_wire`] wrote down.
///
/// `serde_json::from_slice` already hands back an owned `RecordWire` with no arena to free, so
/// there is nothing left for a separate deep-copy pass to do: this just moves the wire's fields
/// into a `Record` directly.
pub(crate) fn parse_record(bytes: &[u8]) -> Result<Record, ParseRecordError> {
    let wire: RecordWire = serde_json::from_slice(bytes).map_err(|_| ParseRecordError::Invalid)?;
    if wire.schema_version != RECORD_SCHEMA_VERSION {
        return Err(ParseRecordError::UnsupportedSchema);
    }
    let record = Record {
        session_id: wire.session_id,
        owner_session_id: wire.owner_session_id,
        host_identity: wire.host_identity,
        backend_identity: wire.backend_identity,
        shell: wire.shell,
        cwd: wire.cwd,
        command: wire.command,
        backend: wire.backend,
        lifecycle: wire.lifecycle,
        attention: wire.attention,
        dimensions: wire.dimensions,
        pid: wire.pid,
        process_token: wire.process_token,
        takeover_owner_pid: wire.takeover_owner_pid,
        takeover_owner_process_token: wire.takeover_owner_process_token,
        output_cursor: wire.output_cursor,
        available_from: wire.available_from,
        raw_gap: wire.raw_gap,
        raw_replay_exact: wire.raw_replay_exact,
        timeout_ms: wire.timeout_ms,
        timeout_at_ms: wire.timeout_at_ms,
        timed_out: wire.timed_out,
        screen_recovery: wire.screen_recovery,
        checkpoint_payload_bytes: wire.checkpoint_payload_bytes,
        journal_payload_bytes: wire.journal_payload_bytes,
        journal_files: wire.journal_files,
        journal_cleanup_through: wire.journal_cleanup_through,
        checkpoint_generation: wire.checkpoint_generation,
        checkpoint_cleanup_generation: wire.checkpoint_cleanup_generation,
        next_event_id: wire.next_event_id,
        acknowledged_event_id: wire.acknowledged_event_id,
        event_gap_through: wire.event_gap_through,
        event_cleanup_through: wire.event_cleanup_through,
        monitor_count: wire.monitor_count,
        authority_generation: wire.authority_generation,
        authority_revoked: wire.authority_revoked,
        termination: wire.termination,
        created_at_ms: wire.created_at_ms,
        updated_at_ms: wire.updated_at_ms,
    };
    record.validate()?;
    Ok(record)
}

#[cfg(test)]
mod tests;
