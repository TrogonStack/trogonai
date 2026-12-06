//! Showing a session to the person who asked about one.
//!
//! Every document is declared as a struct, so the key order is held by the type
//! rather than by the order of the writes.

use crate::constants::SERIALIZE_CANNOT_FAIL;
use crate::constants::SNAPSHOT_WRITE_CANNOT_FAIL as WRITE_CANNOT_FAIL;
use crate::constants::TERMINAL_SAFE_NO_CEILING;
use std::fmt::Write as _;

use serde::Serialize;
use serde_json::Value;
use trogonai_harness_text::TerminalSafe;
use trogonai_harness_types::OutputFormat;
use trogonai_harness_types::format_session_list_timestamp;

use crate::history_report::{history_turn_report_json, write_history_turn_text};
use crate::store_types::{
    FALLBACK_TITLE, SessionListScope, SessionMigrationResult, SessionMigrationStatus, SessionRecoveryResult,
    SessionRecoveryStatus, SessionSummary,
};
use crate::stored_session::StoredSession;

/// That there are more sessions than this page holds.
///
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continuation<'a> {
    /// There is more, and this is where the next page starts.
    From(&'a str),
    /// There is more, and nothing named where it starts.
    Unavailable,
}

impl<'a> Continuation<'a> {
    /// Where the next page starts, if anything said.
    #[must_use]
    pub const fn cursor(self) -> Option<&'a str> {
        match self {
            Self::From(cursor) => Some(cursor),
            Self::Unavailable => None,
        }
    }
}

/// A page of saved sessions.
#[derive(Debug, Clone, Copy)]
pub struct SessionListSnapshot<'a> {
    sessions: &'a [SessionSummary],
    more: Option<Continuation<'a>>,
    skipped_invalid: usize,
    scope: SessionListScope,
}

impl<'a> SessionListSnapshot<'a> {
    /// A page holding these sessions and nothing else to say about it.
    #[must_use]
    pub const fn new(sessions: &'a [SessionSummary]) -> Self {
        Self {
            sessions,
            more: None,
            skipped_invalid: 0,
            scope: SessionListScope::CurrentWorkspace,
        }
    }

    /// Says there are more sessions after this page.
    #[must_use]
    pub const fn with_more(mut self, more: Continuation<'a>) -> Self {
        self.more = Some(more);
        self
    }

    /// Says how many sessions on this page could not be read.
    #[must_use]
    pub const fn with_skipped_invalid(mut self, skipped_invalid: usize) -> Self {
        self.skipped_invalid = skipped_invalid;
        self
    }

    /// Says which sessions the listing was asked for.
    ///
    /// It reaches the output only as part of the command offered for the next
    /// page, which has to name the same scope or it would list something else.
    #[must_use]
    pub const fn for_scope(mut self, scope: SessionListScope) -> Self {
        self.scope = scope;
        self
    }

    /// The page, in whichever form was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The page as lines.
    #[must_use]
    pub fn render_text(&self) -> String {
        if self.sessions.is_empty() && self.skipped_invalid == 0 {
            return "[sessions] no saved sessions\n".to_owned();
        }

        let mut out = String::new();
        if self.sessions.is_empty() {
            out.push_str("[sessions] no readable saved sessions\n");
        } else {
            writeln!(out, "[sessions] {} saved", self.sessions.len()).expect(WRITE_CANNOT_FAIL);
            for entry in self.sessions {
                write!(out, " - ").expect(WRITE_CANNOT_FAIL);
                write_terminal_safe(&mut out, entry.display_title());
                out.push('\n');
                write_session_list_details(&mut out, entry);
            }
        }

        match self.more {
            Some(Continuation::From(cursor)) => {
                let scope = match self.scope {
                    SessionListScope::AllWorkspaces => "--all ",
                    SessionListScope::CurrentWorkspace => "",
                };
                writeln!(
                    out,
                    "[sessions] more saved sessions; continue with `trogonai-agent sessions {scope}--cursor {cursor}`"
                )
                .expect(WRITE_CANNOT_FAIL);
            }
            Some(Continuation::Unavailable) => {
                out.push_str("[sessions] more saved sessions\n");
            }
            None => {}
        }

        if self.skipped_invalid > 0 {
            let plural = if self.skipped_invalid == 1 { "" } else { "s" };
            writeln!(
                out,
                "[sessions] warning: skipped {} unreadable saved session{plural}; run `trogonai-agent doctor` for recovery guidance",
                self.skipped_invalid
            )
            .expect(WRITE_CANNOT_FAIL);
        }

        out
    }

    /// The page as one JSON document.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = SessionListJson {
            kind: "sessions",
            count: self.sessions.len(),
            skipped_invalid: (self.skipped_invalid > 0).then_some(self.skipped_invalid),
            has_more: self.more.map(|_| true),
            next_cursor: self.more.map(Continuation::cursor),
            sessions: self.sessions.iter().map(SessionEntryJson::of).collect(),
        };
        serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL)
    }
}

/// The second line a listing prints for one session.
fn write_session_list_details(out: &mut String, entry: &SessionSummary) {
    let turns = if entry.history_len == 1 { "turn" } else { "turns" };
    write!(out, "   id={} | {} {turns}", entry.id, entry.history_len,).expect(WRITE_CANNOT_FAIL);
    if let Some(label) = entry.conversation_language.session_list_label() {
        write!(out, " | ").expect(WRITE_CANNOT_FAIL);
        write_terminal_safe(out, &label);
    }
    writeln!(
        out,
        " | updated {}",
        format_session_list_timestamp(entry.updated_at_ms.as_millis())
    )
    .expect(WRITE_CANNOT_FAIL);
}

fn write_terminal_safe(out: &mut String, raw: &str) {
    out.push_str(&TerminalSafe::encode(raw.as_bytes(), TERMINAL_SAFE_NO_CEILING).into_string());
}

#[derive(Debug, Serialize)]
struct SessionListJson<'a> {
    kind: &'static str,
    count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    skipped_invalid: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_more: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<Option<&'a str>>,
    sessions: Vec<SessionEntryJson<'a>>,
}

/// One session, as it appears both inside a listing and on its own.
#[derive(Debug, Serialize)]
struct SessionEntryJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    id: &'a str,
    title: &'a str,
    preview: Option<&'a str>,
    workspace_root: Option<&'a str>,
    origin_workspace_root: Option<&'a str>,
    created_at_ms: i64,
    updated_at_ms: i64,
    history_len: usize,
    conversation_language: &'a str,
}

impl<'a> SessionEntryJson<'a> {
    fn of(summary: &'a SessionSummary) -> Self {
        Self {
            kind: None,
            id: summary.id.as_str(),
            title: summary.title.as_deref().unwrap_or(FALLBACK_TITLE),
            preview: summary.preview.as_deref(),
            workspace_root: summary.workspace_root.as_ref().map(|root| root.as_str()),
            origin_workspace_root: summary.origin_workspace_root.as_ref().map(|root| root.as_str()),
            created_at_ms: summary.created_at_ms.as_millis(),
            updated_at_ms: summary.updated_at_ms.as_millis(),
            history_len: summary.history_len,
            conversation_language: summary.conversation_language.as_str(),
        }
    }
}

/// One session, on its own.
#[derive(Debug, Clone, Copy)]
pub struct SessionSummarySnapshot<'a> {
    summary: &'a SessionSummary,
}

impl<'a> SessionSummarySnapshot<'a> {
    /// A snapshot of this session.
    #[must_use]
    pub const fn new(summary: &'a SessionSummary) -> Self {
        Self { summary }
    }

    /// The session, in whichever form was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The session as lines.
    #[must_use]
    pub fn render_text(&self) -> String {
        let summary = self.summary;
        format!(
            "[session] {}\ncreated_at_ms: {}\nupdated_at_ms: {}\nlanguage: {}\nhistory_len: {}\n",
            summary.id,
            summary.created_at_ms.as_millis(),
            summary.updated_at_ms.as_millis(),
            summary.conversation_language,
            summary.history_len,
        )
    }

    /// The session as one JSON document.
    #[must_use]
    pub fn render_json(&self) -> String {
        let mut document = SessionEntryJson::of(self.summary);
        document.kind = Some("session_summary");
        serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL)
    }
}

/// One session opened up, every turn of it.
///
/// Neither is ever read here, and a snapshot that holds what it does not render is a snapshot
/// nobody can tell has stopped needing something.
#[derive(Debug, Clone, Copy)]
pub struct SessionDetailSnapshot<'a> {
    session: &'a StoredSession,
}

impl<'a> SessionDetailSnapshot<'a> {
    /// A snapshot of this session and everything in it.
    #[must_use]
    pub const fn new(session: &'a StoredSession) -> Self {
        Self { session }
    }

    /// The session, in whichever form was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The session as lines, one block per turn.
    #[must_use]
    pub fn render_text(&self) -> String {
        let session = self.session;
        let mut out = String::new();

        writeln!(out, "[session] {}", session.id).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "created_at_ms: {}", session.created_at.as_millis()).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "updated_at_ms: {}", session.updated_at.as_millis()).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "language: {}", session.conversation_language).expect(WRITE_CANNOT_FAIL);
        writeln!(out, "history_len: {}", session.history.len()).expect(WRITE_CANNOT_FAIL);

        if session.history.is_empty() {
            out.push_str("\n(no history yet)\n");
            return out;
        }

        for (index, turn) in session.history.iter().enumerate() {
            writeln!(out, "\n[turn {}]", index + 1).expect(WRITE_CANNOT_FAIL);
            write_history_turn_text(&mut out, turn);
        }

        out
    }

    /// The session as one JSON document.
    #[must_use]
    pub fn render_json(&self) -> String {
        let session = self.session;
        let document = SessionDetailJson {
            kind: "session_detail",
            id: session.id.as_str(),
            created_at_ms: session.created_at.as_millis(),
            updated_at_ms: session.updated_at.as_millis(),
            history_len: session.history.len(),
            conversation_language: session.conversation_language.as_str(),
            history: session.history.iter().map(history_turn_report_json).collect(),
        };
        serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL)
    }
}

/// One session opened up, whose field order is the key order it renders in.
#[derive(Debug, Serialize)]
struct SessionDetailJson<'a> {
    /// Which command wrote this.
    kind: &'static str,
    /// What the session is called.
    id: &'a str,
    /// When it was started.
    created_at_ms: i64,
    /// When it was last written.
    updated_at_ms: i64,
    /// How many turns it holds.
    history_len: usize,
    /// The language it is being held in.
    conversation_language: &'a str,
    /// Every turn, oldest first.
    history: Vec<Value>,
}

/// What a storage migration did to one session.
#[derive(Debug, Clone, Copy)]
pub struct SessionMigrationSnapshot<'a> {
    result: &'a SessionMigrationResult,
}

impl<'a> SessionMigrationSnapshot<'a> {
    /// A snapshot of this migration.
    #[must_use]
    pub const fn new(result: &'a SessionMigrationResult) -> Self {
        Self { result }
    }

    /// The migration, in whichever form was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The migration as lines.
    #[must_use]
    pub fn render_text(&self) -> String {
        let result = self.result;
        format!(
            "[session migration] {}\nstatus: {}\nsource_schema_version: {}\nsource_bytes: {}\n",
            result.session_id,
            migration_status_label(result.status),
            result.source_schema_version,
            result.source_bytes,
        )
    }

    /// The migration as one JSON document.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = SessionMigrationJson {
            kind: "session_migration",
            id: self.result.session_id.as_str(),
            status: migration_status_label(self.result.status),
            source_schema_version: self.result.source_schema_version,
            source_bytes: self.result.source_bytes,
        };
        serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL)
    }
}

#[derive(Debug, Serialize)]
struct SessionMigrationJson<'a> {
    kind: &'static str,
    id: &'a str,
    status: &'static str,
    source_schema_version: u8,
    source_bytes: u64,
}

/// How a migration outcome is named in the output.
#[must_use]
pub const fn migration_status_label(status: SessionMigrationStatus) -> &'static str {
    match status {
        SessionMigrationStatus::Migrated => "migrated",
        SessionMigrationStatus::AlreadyCurrent => "already_current",
    }
}

/// How a recovery outcome is named in the output.
#[must_use]
pub const fn recovery_status_label(status: SessionRecoveryStatus) -> &'static str {
    match status {
        SessionRecoveryStatus::Recovered => "recovered",
        SessionRecoveryStatus::RecoveredWithUnverifiedArtifacts => "recovered_with_unverified_artifacts",
        SessionRecoveryStatus::Indeterminate => "indeterminate",
    }
}

/// What a recovery produced, and what to do next about it.
#[derive(Debug, Clone, Copy)]
pub struct SessionRecoverySnapshot<'a> {
    result: &'a SessionRecoveryResult,
}

impl<'a> SessionRecoverySnapshot<'a> {
    /// A snapshot of this recovery.
    #[must_use]
    pub const fn new(result: &'a SessionRecoveryResult) -> Self {
        Self { result }
    }

    /// The recovery, in whichever form was asked for.
    #[must_use]
    pub fn render(&self, format: OutputFormat) -> String {
        match format {
            OutputFormat::Text => self.render_text(),
            OutputFormat::Json => self.render_json(),
        }
    }

    /// The recovery as lines.
    ///
    /// Each outcome ends in the one thing worth doing about it: a recovery the runtime
    /// cannot confirm sends the person to `doctor` and says the damaged session
    /// is untouched, and the other two hand back the command that opens what was
    /// recovered.
    #[must_use]
    pub fn render_text(&self) -> String {
        let result = self.result;
        let source = &result.source_session_id;
        let recovered = &result.recovered_session_id;
        match result.status {
            SessionRecoveryStatus::Indeterminate => format!(
                "[session recovery] could not confirm target {recovered}\n\
                 source: {source} (unchanged)\n\
                 resolve: trogonai-agent --resume {recovered}\n\
                 inspect: trogonai-agent doctor\n"
            ),
            SessionRecoveryStatus::RecoveredWithUnverifiedArtifacts => format!(
                "[session recovery] copied {source} to {recovered}\n\
                 history_turns: {}\n\
                 warning: legacy command artifacts could not be authenticated\n\
                 resume: trogonai-agent --resume {recovered}\n",
                result.history_len
            ),
            SessionRecoveryStatus::Recovered => format!(
                "[session recovery] copied {source} to {recovered}\n\
                 history_turns: {}\n\
                 resume: trogonai-agent --resume {recovered}\n",
                result.history_len
            ),
        }
    }

    /// The recovery as one JSON document.
    #[must_use]
    pub fn render_json(&self) -> String {
        let document = SessionRecoveryJson {
            kind: "session_recovery",
            source_id: self.result.source_session_id.as_str(),
            recovered_id: self.result.recovered_session_id.as_str(),
            status: recovery_status_label(self.result.status),
            history_turns: self.result.history_len,
        };
        serde_json::to_string(&document).expect(SERIALIZE_CANNOT_FAIL)
    }
}

#[derive(Debug, Serialize)]
struct SessionRecoveryJson<'a> {
    kind: &'static str,
    source_id: &'a str,
    recovered_id: &'a str,
    status: &'static str,
    history_turns: usize,
}

#[cfg(test)]
#[path = "snapshot_tests.rs"]
mod tests;
