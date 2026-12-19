//! What the session store answers with.

pub use crate::constants::AUTOMATIC_LEGACY_MAX_BYTES;
pub use crate::constants::FALLBACK_TITLE;
pub use crate::constants::MAX_SESSION_BYTES;
use trogonai_harness_types::ConversationLanguage;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::time::UnixMillis;

use crate::durable_state::{DurableSessionPreferences, DurableSessionState};
use crate::layout::WorkspaceRoot;
use crate::log::Options as LogOptions;

/// The shape a readable session was found in.
///
/// They have not, and a second enum with the same members is a conversion at every boundary
/// between them plus a way for the two to disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StorageFormat {
    /// The event log the runtime now writes new and migrated sessions into.
    Conversation,
    /// The previous event log with its projection. Still read directly, but a
    /// write to one migrates it to [`Conversation`](Self::Conversation).
    SchemaV3,
    /// The first single-file snapshot.
    LegacyV1,
    /// The second single-file snapshot.
    LegacyV2,
}

impl StorageFormat {
    /// Whether a session in this format is already where the runtime wants it.
    #[must_use]
    pub const fn is_current(self) -> bool {
        matches!(self, Self::Conversation)
    }

    /// How the format is spelled in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::SchemaV3 => "schema_v3",
            Self::LegacyV1 => "legacy_v1",
            Self::LegacyV2 => "legacy_v2",
        }
    }
}

/// How a session's cached projection stands against its event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProjectionState {
    /// The projection reflects every committed event.
    Current,
    /// The projection is behind the log.
    Stale,
    /// There is no projection.
    Missing,
    /// There is a projection and it did not decode.
    Invalid,
}

impl ProjectionState {
    /// How the state is spelled in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Current => "current",
            Self::Stale => "stale",
            Self::Missing => "missing",
            Self::Invalid => "invalid",
        }
    }
}

/// Why discovery kept, skipped, or chose a candidate.
///
/// Recorded for tracing only: nothing branches on it, so a cause the runtime adds later
/// changes what a trace says and nothing else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DiscoveryCause {
    /// The candidate belongs in the list.
    Listable,
    /// The candidate belongs to another workspace.
    WorkspaceMismatch,
    /// The candidate is mid-handover between two owners.
    AuthorityTransition,
    /// The candidate names no owner.
    MissingAuthority,
    /// The candidate names an owner the runtime could not read.
    InvalidAuthority,
    /// The candidate has no manifest.
    MissingManifest,
    /// The candidate has a manifest the runtime could not read.
    InvalidManifest,
    /// The candidate is written in a schema this runtime does not know.
    UnsupportedSchema,
    /// The candidate is a legacy snapshot too large to open automatically.
    LegacyTooLarge,
    /// The candidate's path escapes the sessions directory.
    UnsafePath,
}

impl DiscoveryCause {
    /// How the cause is spelled in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Listable => "listable",
            Self::WorkspaceMismatch => "workspace_mismatch",
            Self::AuthorityTransition => "authority_transition",
            Self::MissingAuthority => "missing_authority",
            Self::InvalidAuthority => "invalid_authority",
            Self::MissingManifest => "missing_manifest",
            Self::InvalidManifest => "invalid_manifest",
            Self::UnsupportedSchema => "unsupported_schema",
            Self::LegacyTooLarge => "legacy_too_large",
            Self::UnsafePath => "unsafe_path",
        }
    }
}

/// What a session listing says about one session.
///
/// `title` and `preview` are absent rather than empty when the session has no
/// display metadata yet, which is a different thing from a session whose title
/// is the fallback: [`display_metadata_present`](Self::display_metadata_present)
/// is what tells a caller which of the two it has.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SessionSummary {
    /// Which session this is.
    pub id: SessionId,
    /// The project the session is filed under, if it named one.
    #[serde(with = "summary_workspace")]
    pub workspace_root: Option<WorkspaceRoot>,
    /// The project the session was first started in, if that was another one.
    #[serde(with = "summary_workspace")]
    pub origin_workspace_root: Option<WorkspaceRoot>,
    /// What to call the session in a list.
    pub title: Option<String>,
    /// The line of the conversation shown under the title.
    pub preview: Option<String>,
    /// Whether the session has display metadata at all.
    pub display_metadata_present: bool,
    /// When the session was started.
    pub created_at_ms: UnixMillis,
    /// When the session was last written.
    pub updated_at_ms: UnixMillis,
    /// The language the conversation is being held in.
    pub conversation_language: ConversationLanguage,
    /// How many turns the session holds.
    pub history_len: usize,
    /// Whether the session has a context checkpoint recorded, so it can be
    /// resumed even if its turn history is otherwise empty.
    pub has_checkpoint: bool,
    /// Whether the session owns background work of its own.
    pub has_managed_children: bool,
}

impl SessionSummary {
    /// Whether this session would be listed without a title of its own.
    ///
    /// A session nobody has said anything in yet has nothing to take a title
    /// from, so it is not waiting on one.
    #[must_use]
    pub fn needs_display_metadata(&self) -> bool {
        self.history_len != 0 && (!self.display_metadata_present || self.title.is_none())
    }

    /// Whether this session has anything worth resuming into.
    ///
    /// A session can be resumable through a checkpoint, managed children or a
    /// name somebody gave it even when it has never taken a turn of its own.
    #[must_use]
    pub fn has_resumable_content(&self) -> bool {
        self.history_len != 0 || self.has_checkpoint || self.has_managed_children || self.is_named_without_turns()
    }

    /// Whether somebody named this session before anything was said in it.
    ///
    /// Titles are only derived from what was said, so a turnless session that
    /// carries one was named on purpose. The fallback title is the exception:
    /// older stores wrote it for sessions nobody named.
    #[must_use]
    pub fn is_named_without_turns(&self) -> bool {
        self.history_len == 0
            && self.display_metadata_present
            && self.title.as_deref().is_some_and(|title| {
                let title = title.trim();
                !title.is_empty() && title != FALLBACK_TITLE
            })
    }

    /// A summary of a session nobody has written display metadata for.
    #[must_use]
    pub fn new(id: SessionId, created_at_ms: UnixMillis, updated_at_ms: UnixMillis, history_len: usize) -> Self {
        Self {
            id,
            workspace_root: None,
            origin_workspace_root: None,
            title: None,
            preview: None,
            display_metadata_present: false,
            created_at_ms,
            updated_at_ms,
            conversation_language: ConversationLanguage::default(),
            history_len,
            has_checkpoint: false,
            has_managed_children: false,
        }
    }

    /// What to call this session, falling back when it has no title.
    #[must_use]
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or(FALLBACK_TITLE)
    }
}

/// Where a listing left off, so the next page starts after it.
///
/// Both halves are needed: sessions are ordered by when they were last written,
/// and the id breaks ties between sessions written in the same millisecond.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResumableSessionContinuation {
    /// When the last session on the page was written.
    pub updated_at_ms: UnixMillis,
    /// Which session that was.
    pub id: SessionId,
}

/// One page of sessions that can be resumed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResumableSessionPage {
    /// The sessions on this page.
    pub summaries: Vec<SessionSummary>,
    /// Whether there are more after them.
    pub has_more: bool,
}

/// Whether a listing covers this project or every project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionListScope {
    /// Only sessions filed under the workspace the runtime is running in.
    #[default]
    CurrentWorkspace,
    /// Every session on the machine.
    AllWorkspaces,
}

/// One page of a session listing.
///
/// A session the runtime could not read is counted rather than dropped silently, because
/// a listing that is quietly short is a listing a person trusts and should not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionListPage {
    /// The sessions on this page.
    pub summaries: Vec<SessionSummary>,
    /// Whether there are more after them.
    pub has_more: bool,
    /// How many sessions on this page did not decode.
    pub skipped_invalid: usize,
}

/// How many sessions there are and which was written last.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StateSummary {
    /// How many sessions the store holds.
    pub count: usize,
    /// The most recently written one, if there is one.
    pub latest_id: Option<SessionId>,
}

/// What a resume is allowed to do on the way to opening a session.
///
/// The two flags are about a session written by an older runtime: one says whether a
/// large snapshot may be read into memory at all, and the other supplies the
/// preferences such a snapshot has no record of, since migration has to write
/// something and the merged configuration is what a person would expect.
#[derive(Debug, Clone, Default)]
pub struct ResumeOptions {
    /// Whether a legacy snapshot over the automatic ceiling may still be read.
    pub allow_large_legacy: bool,
    /// What to record as the session's preferences when migration invents them.
    pub seed_preferences: Option<DurableSessionPreferences>,
    /// How the log underneath is written.
    pub log: LogOptions,
    /// Whether the session keeps the workspace it recorded even when this
    /// store is rooted somewhere else.
    ///
    /// A session opened from another root is normally moved to it, because a
    /// project that moved should follow. A child working in a worktree of its
    /// own is the exception: its root differs from its parent's store on
    /// purpose, and moving it would put it back in the checkout it was isolated
    /// from.
    pub keep_recorded_workspace: bool,
}

/// What a migration that opens nothing is allowed to do.
///
/// The same two questions as [`ResumeOptions`], asked by the caller that only
/// rewrites the storage and hands nothing back to an agent.
#[derive(Debug, Clone, Default)]
pub struct MigrationOptions {
    /// Whether a legacy snapshot over the automatic ceiling may still be read.
    pub allow_large: bool,
    /// What to record as the session's preferences when migration invents them.
    pub seed_preferences: Option<DurableSessionPreferences>,
    /// How the log underneath is written.
    pub log: LogOptions,
}

impl From<MigrationOptions> for ResumeOptions {
    fn from(options: MigrationOptions) -> Self {
        Self {
            allow_large_legacy: options.allow_large,
            seed_preferences: options.seed_preferences,
            log: options.log,
            keep_recorded_workspace: false,
        }
    }
}

/// A whole session read without taking it.
///
/// The summary is what a list would have shown, the state is everything the
/// session holds, and the format is how it was found on disk. A caller reading a
/// session it does not intend to write gets all three at once, because deciding
/// what to do with a legacy session needs the format and deciding whether to
/// bother needs the summary.
#[derive(Debug, Clone, PartialEq)]
pub struct ReadOnlyDetail {
    /// What a list would have shown for it.
    pub summary: SessionSummary,
    /// Everything written down about it.
    pub state: DurableSessionState,
    /// The shape it was found in.
    pub storage_format: StorageFormat,
}

/// Which session a resume is asking for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResumeTarget {
    /// Whichever was written last.
    Last,
    /// A particular one.
    Id(SessionId),
}

/// A chronological run of turns, owned by whoever asked for it.
///
/// The store stays the authority: this is a copy taken at
/// [`revision_ms`](Self::revision_ms), and a cursor that outlives a write to the
/// session is refused rather than resumed against different history.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryPage {
    /// Which session the turns came from.
    pub session_id: SessionId,
    /// The revision the page was taken at.
    pub revision_ms: UnixMillis,
    /// How many turns the session held at that revision.
    pub history_len: usize,
    /// The turns on this page.
    pub turns: Vec<HistoryTurn>,
    /// Where to resume from, if there is more.
    pub next_cursor: Option<String>,
}

/// Whether a migration moved anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionMigrationStatus {
    /// The session was rewritten in the current format.
    Migrated,
    /// The session was already in it.
    AlreadyCurrent,
}

/// What a storage-only migration did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMigrationResult {
    /// Which session was migrated.
    pub session_id: SessionId,
    /// The schema version it was read from.
    pub source_schema_version: u8,
    /// How large the source was.
    pub source_bytes: u64,
    /// Whether anything was written.
    pub status: SessionMigrationStatus,
}

/// How much of a session recovery could be vouched for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionRecoveryStatus {
    /// Everything recovered checked out.
    #[default]
    Recovered,
    /// The turns recovered, but some artifact they refer to did not verify.
    RecoveredWithUnverifiedArtifacts,
    /// Something recovered and the runtime cannot say whether it is the whole of it.
    Indeterminate,
}

/// What a session recovery produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecoveryResult {
    /// The damaged session that was read.
    pub source_session_id: SessionId,
    /// The new session that was written.
    pub recovered_session_id: SessionId,
    /// How many turns came across.
    pub history_len: usize,
    /// How much of it the runtime can vouch for.
    pub status: SessionRecoveryStatus,
}

/// One class of problem `doctor` reports about a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DoctorIssueKind {
    /// A session was created without anything claiming ownership of it.
    AuthorityLessCreationOrphan,
    /// A handover between owners started and did not finish.
    AuthorityTransitionPending,
    /// A handover between owners is written in a way the runtime cannot read.
    InvalidAuthorityTransition,
    /// The session names no owner.
    MissingAuthority,
    /// The session names an owner the runtime cannot read.
    InvalidAuthority,
    /// A write was announced and never committed.
    CommitIntentPending,
    /// A write announcement did not decode.
    InvalidCommitIntent,
    /// A legacy snapshot too large to migrate automatically.
    OversizedLegacySnapshot,
    /// There is no cached projection.
    ProjectionMissing,
    /// The cached projection did not decode.
    ProjectionInvalid,
    /// The cached projection is behind the log.
    ProjectionStale,
    /// Nothing records how far the log is committed.
    CommitWatermarkMissing,
    /// The commit watermark did not decode.
    CommitWatermarkInvalid,
    /// The commit watermark disagrees with the log.
    CommitWatermarkMismatched,
    /// The canonical state did not decode.
    CanonicalStateInvalid,
    /// The canonical log has grown large.
    CanonicalLogLarge,
    /// The canonical log should have been compacted by now.
    CanonicalLogCompactionOverdue,
    /// Compaction was attempted and did not succeed.
    CanonicalLogCompactionFailed,
    /// The session is a candidate for removal.
    CleanupCandidate,
    /// The session's path escapes the sessions directory.
    UnsafePath,
    /// A whole copy a recovery made, which no latest pointer names.
    ///
    /// A recovery stopped before it wrote the pointer. The next recovery of the same session takes
    /// the copy up; until then it is listed and nothing points at it. It is only reported, never
    /// removed.
    RecoveredCopyUnreferenced,
}

/// One `doctor` finding.
///
/// The three size fields are absent for the kinds that are not about size,
/// rather than zero, because zero bytes is a thing a file can be.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorDiagnostic {
    /// Which session the finding is about.
    pub session_id: SessionId,
    /// What is wrong with it.
    pub kind: DoctorIssueKind,
    /// How large the thing in question is, for the size-based kinds.
    pub bytes: Option<u64>,
    /// How much it has grown since compaction, for the growth-based kinds.
    pub growth_bytes: Option<u64>,
    /// How many frames it has grown by, for the growth-based kinds.
    pub growth_frames: Option<u64>,
}

impl DoctorDiagnostic {
    /// A finding that is not about a size.
    #[must_use]
    pub const fn new(session_id: SessionId, kind: DoctorIssueKind) -> Self {
        Self {
            session_id,
            kind,
            bytes: None,
            growth_bytes: None,
            growth_frames: None,
        }
    }

    /// Names how large the thing in question is.
    #[must_use]
    pub const fn with_bytes(mut self, bytes: u64) -> Self {
        self.bytes = Some(bytes);
        self
    }

    /// Names how much it has grown since it was last compacted.
    #[must_use]
    pub const fn with_growth(mut self, growth_bytes: u64, growth_frames: u64) -> Self {
        self.growth_bytes = Some(growth_bytes);
        self.growth_frames = Some(growth_frames);
        self
    }
}

/// What one `doctor` run found.
///
/// [`truncated`](Self::truncated) is what keeps a store with thousands of
/// damaged sessions from producing a report nobody can read: the inspection
/// stops and says it stopped, rather than either running to the end or quietly
/// reporting the first few as though they were all of them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DoctorInspectionResult {
    /// What was found.
    pub diagnostics: Vec<DoctorDiagnostic>,
    /// Staging directories of session starts that died before publishing, which no live run
    /// holds. They are not sessions and have no id, so they are named by directory.
    pub staged_leftovers: Vec<trogonai_harness_host::LeafName>,
    /// How many sessions were looked at.
    pub inspected_count: usize,
    /// Whether the inspection stopped before running out of sessions.
    pub truncated: bool,
}

/// When committed-log growth is reported as overdue or failed compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DoctorInspectionOptions {
    /// Frames of growth past which compaction is overdue.
    pub compaction_frame_threshold: u64,
    /// Bytes of growth past which compaction is overdue.
    pub compaction_byte_threshold: u64,
}

impl Default for DoctorInspectionOptions {
    fn default() -> Self {
        Self {
            compaction_frame_threshold: 4096,
            compaction_byte_threshold: 128 * 1024 * 1024,
        }
    }
}

#[cfg(test)]
#[path = "store_types_tests.rs"]
mod tests;

mod summary_workspace;
