#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! What a session is called, where that puts it on disk, and what each stored
//! turn says about itself.
//!
//! The rest of `core/session` is still to come. This is the part everything
//! else in it stands on: a session identifier is not a string, it is a
//! directory name, and a workspace root is not a string either, it is the key
//! two runs of the runtime use to agree they are looking at the same project.

#![forbid(unsafe_code)]
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    expect(
        acyclic_modules,
        reason = "the session store, its event log, the conversation storage and the durable state each name the others' error and value types and call back into one another, so the coupling runs both ways by design"
    )
)]

pub mod adopted_transcript;
pub mod authority;
mod canonical_checkpoint;
pub mod catalog;
pub mod catalog_cache;
pub mod child_store;
pub mod committed_delete;
pub mod compaction;
pub mod context_history;
pub mod conversation_event;
pub mod conversation_frame;
pub mod conversation_history;
mod conversation_import;
pub mod conversation_recovery;
pub mod conversation_replay;
pub mod conversation_storage;
pub mod conversation_transition;
pub mod conversation_writer;
pub mod discovery;
pub mod display_metadata;
pub mod doctor;
mod doctor_recovered_copies;
pub mod durable;
pub mod durable_state;
pub mod durable_state_codec;
pub mod durable_turn;
pub mod event_log;
pub mod execution_externalization;
pub mod fork;
pub mod history_context;
pub mod history_messages;
pub mod history_page;
pub mod history_report;
pub mod interrupted_observation;
pub mod language;
pub mod latest_pointer;
pub mod latest_publish;
pub mod layout;
pub mod legacy_background_migration;
pub mod listing;
pub mod loaded_writable;
pub mod log;
mod log_frames;
pub mod log_markers;
mod logical_read;
pub mod migration;
pub mod native_embed;
pub mod native_writable;
pub mod pristine;
pub mod project_transcripts;
pub mod projection;
pub mod prompt_history;
pub mod prompt_history_runtime;
pub mod ranking_scan;
pub mod read_boundary;
pub mod recover_copy;
pub mod recovery_staging;
pub mod relationship_index;
pub mod remembered_session;
pub mod replay;
pub mod reply_usage;
pub mod resume;
pub mod resume_view;
pub mod root;
pub mod runtime;
pub mod session_envelope;
pub mod session_json;
pub mod session_metadata;
pub mod shell_handle_staleness;
pub mod snapshot;
pub mod start;
pub mod store;
pub mod store_types;
pub mod stored_session;
pub mod subagent_control;
pub mod summary_index;
pub mod summary_scan;
pub mod task_contract;
pub mod title_generation;
pub mod turn;
pub mod turn_authority;
pub mod usage_menu;
pub mod web_fetch_artifacts;
pub mod writable;
pub mod writable_last;

pub use catalog::{
    ActivityAge, LoadState, ResumeFailure, UNKNOWN_WORKSPACE, filtered_count, summary_at, workspace_path,
};
pub use context_history::{
    ContextHistoryError, context_history_range, keep_recent_history_cut, prepare_compacted_history,
    raw_history_turn_count,
};
pub use conversation_history::{
    ConversationHistoryError, ConversationHistoryReader, load_conversation_archive, load_conversation_history_range,
};
pub use conversation_recovery::{
    ConversationRecovery, ConversationRecoveryBoundary, ConversationRecoveryError, classify_conversation_recovery,
    copy_conversation_recovery_prefix, find_conversation_recovery_boundary,
};
pub use conversation_replay::ConversationReplayWindow;
pub use conversation_storage::{
    ConversationStorageError, create_conversation_storage, has_conversation_metadata, import_legacy_snapshot_state,
    legacy_import_recovery_needed, load_conversation_recovery_state, load_conversation_state_at_boundary,
    load_conversation_state_if_present, migrate_schema_v3_locked, read_conversation_metadata,
    recover_interrupted_legacy_import, write_conversation_control_state, write_conversation_metadata,
    write_conversation_recovery_state,
};
pub use conversation_writer::{
    ConversationWriter, ConversationWriterError, ConversationWriterFailure, ConversationWriterSync,
};
pub use display_metadata::{
    DisplayMetadata, IMAGE_TITLE, InvalidSidecar, InvalidSidecarError, MAX_SIDECAR_BYTES, MAX_TITLE_BYTES,
    SidecarTooLarge, SidecarTooLargeError, WriteSidecarError,
};
pub use durable::{
    DurableBytes, exact_object, parse_conversation_language, require_object, validate_model, validate_workspace_root,
};
pub use durable_state::{
    DecodeLimits, DurableHistory, DurableSessionPreferences, DurableSessionState, EncodeSummary, ProviderAttempts,
    RecoveryCheckpoint, RecoveryCheckpointDisposition, RecoveryToolState,
};
pub use durable_state_codec::{
    decode_legacy_state, decode_permission_state, decode_state, encode_permission_state, encode_recovery_checkpoint,
    encode_state, parse_permission_state, parse_preferences, parse_recovery_checkpoint, parse_stored_permission_state,
    permission_state_json, recovery_checkpoint_json,
};
pub use durable_turn::{
    durable_execution_json, durable_turn_json, durable_user_turn_json, has_durable_execution_memory,
    parse_durable_execution, parse_durable_tool_call, parse_durable_turn, parse_durable_user_turn,
};
pub use event_log::{
    EVENT_FRAME_MAX_BYTES, Envelope, Event, EventIdentifier, EventLogError, HistoryTurnCommitted, IdentifierSequence,
    IdentifierSource, Kind, PreferencesChanged, RAW_STATE_CHUNK_BYTES, RecoveryCheckpointSet, Reduction,
    ReductionBoundary, ReductionStart, ReplacementReason, ReplacementWriteOptions, ReplacementWriteSummary,
    SequenceValidator, SessionStarted, StateReplacementChunk, StateReplacementCommitted, StateReplacementStarted,
    UsageCheckpointed, WorkspaceRebound, apply_event_frame, decode_frame, encode_frame, reduce_jsonl,
    reduce_jsonl_from, write_state_replacement,
};
pub use execution_externalization::{
    ExternalizationError, discard_empty_legacy_file_evidence, externalize_conversation_results,
    externalize_conversation_turn_results, project_conversation_snapshot_locators,
};
pub use history_messages::{
    HistoryBudget, SteeringMessage, append_compaction_history_messages, append_history_messages,
    append_history_messages_budgeted, append_history_messages_budgeted_with_steering, is_current_compaction_checkpoint,
};
pub use history_report::{history_turn_report_json, write_history_turn_text};
pub use latest_publish::{
    HeldCommitWait, InstallLifecycleError, LatestPointerLifecycle, latest_cache_lifecycle, publish_latest_pointer,
    publish_recovered_latest_pointer, repair_latest_pointer,
};
pub use layout::{
    SESSION_JSON_FILE, SESSION_SUMMARY_FILE, WorkspaceRoot, generate_session_id, generate_terminal_session_id,
};
pub use listing::{
    IndexWriteError, InvalidSessionListLimit, InvalidSessionListLimitError, NoLatestSession, NoLatestSessionError,
    SESSION_LIST_MAX_LIMIT, invalidate_index, latest_summary, latest_workspace_summary, list, list_for_workspace,
    list_page, list_resumable_page, list_resumable_search_page, list_resumable_sessions_page, list_workspace_page,
    load_history_page, refresh_missing_display_metadata, relationship_migration_candidates, scan, set_indexed_title,
    subagent_control_candidates,
};
pub use loaded_writable::{
    LoadedWritableError, LoadedWritableSession, SessionUpdate, create_conversation_session,
    open_conversation_writable_session,
};
pub use migration::{
    CanonicalError, MigrationCanonical, MigrationPreferenceSource, SchemaV3Import, SourceLength,
    build_migration_canonical, encode_migration_manifest, legacy_to_durable_state, load_schema_v3_read_only,
    migrated_source_bytes, migrated_source_schema_version, replay_migration_events, validate_migration_target,
};
pub use native_embed::{
    NativeEmbedSessionMetadata, NativeEmbedSessionStore, NativeEmbedSessionStoreError, NativeEmbedStoredSession,
};
pub use native_writable::NativeWritableSession;
pub use projection::{
    CHECKPOINT_MAX_BYTES, Checkpoint, EventBoundary, EventFileKind, EventFileStat, MANIFEST_MAX_BYTES, Manifest,
    ManifestCheckpoint, ProjectionError, decode_checkpoint, decode_manifest, encode_checkpoint, encode_manifest,
    event_file_stat_fingerprint, is_manifest_stale, state_matches_manifest, validate_checkpoint_reference,
};
pub use prompt_history::{
    AppendOutcome, COMPACTION_BYTE_LIMIT, COMPACTION_RECORD_LIMIT, COMPACTION_THRESHOLD_BYTES, HISTORY_LOCK_FILE,
    MAX_RECORD_BYTES, PromptHistoryError, PromptHistoryProvider, PromptHistoryStore, compacted, is_duplicate_of_latest,
    recent_for_workspace, without_workspace,
};
pub use prompt_history_runtime::{
    InitializeOutcome as PromptHistoryInitializeOutcome, PromptHistoryContext, PromptHistoryRuntime, RecordOutcome,
};
pub use relationship_index::{
    HEADER_MAGIC, Header, InvalidIndex, InvalidIndexError, MAX_HEADER_BYTES, MAX_PAGE_BYTES, Migration, NO_SLOT,
    PAGE_MAGIC, PAGE_SLOTS, Page, Pending, PendingKind, Slot, page_file_name,
};
pub use remembered_session::{
    CONTINUE_DIR, InvalidRememberedSession, InvalidRememberedSessionError, MAX_REMEMBERED_BYTES,
    RememberedSessionError, format_remembered_session_id, parse_remembered_session_id, read_remembered_session_file,
    remembered_session_filename,
};
pub use replay::{
    CommitPosition, ExactReplay, Line, RecoveryValidation, ReplayError, read_first_generation, read_line_at,
    read_line_at_cancellable, read_subagent_child_identity, replay_boundary, replay_committed_prefix,
    replay_exact_position, replay_from_checkpoint, scan_commit_position, validate_commit_position_for_recovery,
};
pub use resume_view::{
    Boundary, Capture, LoadOutcome, LogGeneration, MAX_TEXT_BYTES, ResumeViewError, View, WriteViewError, load_matching,
};
pub use root::SubagentChildIdentityError;
pub use session_json::{SessionTokenUsage, execution_memory_json, render_session_json};
pub use session_metadata::{
    MAX_PERMISSION_STATE_BYTES, MAX_RECOVERY_CHECKPOINT_BYTES, MAX_SESSION_METADATA_BYTES, MAX_SESSION_TITLE_BYTES,
    SESSION_METADATA_SCHEMA_VERSION, SessionMetadata, SessionMetadataError, decode_session_metadata,
    encode_session_metadata, validate_session_metadata,
};
pub use shell_handle_staleness::{
    collect_referenced_shell_ids, detect_stale_shell_handles, update_stale_shell_handles,
};
pub use snapshot::{
    Continuation, SessionDetailSnapshot, SessionListSnapshot, SessionMigrationSnapshot, SessionRecoverySnapshot,
    SessionSummarySnapshot, migration_status_label, recovery_status_label,
};
pub use store::{ReadError, SessionStore, SnapshotLeaf, resolve_snapshot_locators};
pub use store_types::{
    AUTOMATIC_LEGACY_MAX_BYTES, DiscoveryCause, DoctorDiagnostic, DoctorInspectionOptions, DoctorInspectionResult,
    DoctorIssueKind, FALLBACK_TITLE, HistoryPage, MAX_SESSION_BYTES, MigrationOptions, ProjectionState, ReadOnlyDetail,
    ResumableSessionContinuation, ResumableSessionPage, ResumeOptions, ResumeTarget, SessionListPage, SessionListScope,
    SessionMigrationResult, SessionMigrationStatus, SessionRecoveryResult, SessionRecoveryStatus, SessionSummary,
    StateSummary, StorageFormat,
};
pub use stored_session::{
    SchemaVersion, SessionFormatError, StoredSession, StoredSummary, parse_schema_version, parse_session_summary,
    parse_stored_session, parse_workspace_root,
};
pub use summary_index::{
    CacheError, INDEX_FILE, IndexError, InvalidSessionIndex, InvalidSessionIndexError, MARKER_CONTENTS, MARKER_FILE,
    MAX_CACHE_BYTES, MAX_INDEX_BYTES, MigrationCandidatePage, MigrationCursor, PageOptions,
    RELATIONSHIP_MIGRATION_CANDIDATE_LIMIT, SessionIndex, WorkspaceLatest, parse_latest_workspace_session_id,
    parse_state_summary, read_index, read_index_page, read_index_workspace_candidates,
    read_latest_workspace_session_id, read_migration_candidate_page, read_state_summary, record_workspace_latest,
    refresh_migration_snapshot, remove_index_marker, resumable_page, session_list_page, sort_newest_first, write_index,
    write_index_marker,
};
pub use title_generation::{
    DEFAULT_TIMEOUT_MS, Failure as TitleGenerationFailure, FailureReason, Gate, INSTRUCTIONS_TEXT,
    MAX_GENERATED_TITLE_BYTES, MAX_PROMPT_EXCERPT_BYTES, Outcome as TitleGenerationOutcome,
    Request as TitleGenerationRequest, install_generated_title, prompt_excerpt, run as generate_title,
    sanitize_generated_title, should_generate,
};
pub use turn::{
    AWAITING_APPROVAL_TOOL_OUTPUT, ConflictingWorkId, ConflictingWorkIdError, INTERRUPTED_BEFORE_COMPLETION_OUTPUT,
    INTERRUPTED_TOOL_OUTPUT, INTERRUPTED_TURN_CONTEXT, WorkIdAssociation, answer_interrupted_calls,
    copy_work_id_to_turn, decide_work_id_association, history_turn_work_id, interrupted_turn_notice,
    project_snapshot_locator, reanswer_call,
};
pub use turn_authority::{TurnAuthority, parse_turn_authority, turn_authority_json};

mod constants;
mod format_requirement;
mod own_names;
mod plain_json;
