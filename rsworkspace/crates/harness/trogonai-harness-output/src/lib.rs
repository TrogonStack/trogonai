#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! What a surface may redraw, and what a person is looking at while it does.
//!
//! [`release`] answers which bytes are finished, so a surface can hand them to
//! the terminal's own scrollback and stop paying to redraw them. [`transcript`]
//! answers where the person was reading, so that opening a taller view or
//! resizing the window does not lose their place.
//!
//! No I/O, no allocator plumbing, and nothing drawn, so this compiles for
//! `wasm32-unknown-unknown` alongside the rest of the core.

#![forbid(unsafe_code)]

pub mod activity;
pub mod command_failure;
pub mod compaction_activity;
pub mod connected_providers;
pub mod doctor;
pub mod entry;
pub mod full_transcript_metadata;
mod json;
pub mod mcp_local;
pub mod release;
pub mod session_event;
pub mod status;
pub mod status_line;
pub mod tool_activity;
pub mod transcript;
pub mod upgrade;
pub mod worker;

pub use activity::{compaction_clock, compaction_projection};
pub use command_failure::CommandFailureSnapshot;
pub use compaction_activity::{
    CompactionError, ErrorProvenance, Feedback as CompactionFeedback, Operation as CompactionOperation,
    OperationId as CompactionOperationId, Origin as CompactionOrigin, Outcome as CompactionOutcome,
    Phase as CompactionPhase, Publication as CompactionPublication, Snapshot as CompactionSnapshot,
    Stage as CompactionStage, State as CompactionActivityState, failure as compaction_failure,
};
pub use connected_providers::{
    chatgpt_provider_connected, gateway_provider_connected, grok_provider_connected, write_connected_providers_json,
    write_connected_providers_text,
};
pub use doctor::{Check, CheckStatus, DEFAULT_SESSION_DIAGNOSTICS_LIMIT, DoctorSnapshot};
pub use entry::EntryId;
pub use full_transcript_metadata::{Kind as FullTranscriptKind, format_header};
pub use mcp_local::McpLocalSnapshot;
pub use release::{Candidates, Policy, ToolTurnFloor};
pub use status::{ModelOrigin, StatusSnapshot};
pub use tool_activity::{
    ActivityProjection, CancellationPresentation, FallbackRecord, LifecycleSnapshot, LifecycleTransition,
    StartAdmission, Tone, ToolActivityState, ToolLifecyclePhase, ToolPresentationRecord,
};
pub use transcript::{Depth, Event, ItemRow, OffsetSelection, ScrollDirection, State as TranscriptState};
pub use upgrade::{SHORT_REVISION_CHARS, UpgradeReport, UpgradeSnapshot, UpgradeStatus, short_revision};
pub use worker::State as WorkerStatus;
