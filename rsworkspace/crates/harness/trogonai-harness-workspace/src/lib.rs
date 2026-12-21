#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]
//! Which directories a session may reach, and where a path really lands.
//!
//! [`FileIndex`] is naming from the other end: somebody types two or three
//! letters and the picker has to offer the file they meant, so the index holds
//! every path a session can reach in the form a query reads fastest.
//!
//! [`PathGlob`] is the other half of naming: the pattern language a model writes
//! to ask for files, kept deliberately separate from the one permission rules
//! are written in, because a pattern that means one thing to a search and
//! another to the gate is the gap a call slips through.

#![forbid(unsafe_code)]

pub mod access;
pub mod bounded;
pub mod changes;
pub mod commands;
pub mod completion;
pub mod context;
pub mod current_branch;
pub mod directory_completion_job;
pub mod discovery;
mod discovery_budget;
mod discovery_error;
pub mod entry;
pub mod file_index;
pub mod file_index_cache;
pub mod file_index_load;
pub mod git;
pub mod git_programs;
pub mod glob;
pub mod glob_output;
pub mod grep;
pub mod ignored;
mod indexed_path;
pub mod listing;
pub mod menu;
pub mod record_tape;
pub mod repository;
pub mod resolve;
pub mod root;
pub mod runtime;
pub mod safe_git;
pub mod search_content;
pub mod snapshot;
pub mod statusline_identity;
pub mod worktree;

pub use access::{
    AccessError, AccessScope, AdditionalDirectory, DirectoryIdentities, MAX_ADDITIONAL_DIRECTORIES, MAX_PATH_BYTES,
    SavedSource, WorkspaceAccess,
};
pub use bounded::{BoundedResolveError, BoundedResolver, BoundedTarget, MAX_SYMBOLIC_LINK_EXPANSIONS};
pub use changes::{
    ChangeTracker, FileChange, MAX_CAPTURED_BYTES, MAX_TRACKED_CHANGES, MovedEntry, Preimage, RecordedChange,
    UndoError, Undone,
};
pub use commands::{
    Action, CommandOutcome, CommittedDirectories, CommittedError, FailurePhase, Mutation, Reconciliation,
    SavedDirectories, classify_durable_state, committed_access, reconcile, removed_path,
};
pub use completion::{CompletionError, PathCompleter, PathCompletion, PathUnavailableError, QueryMode, query_mode};
pub use context::append_workspace_access_context;
pub use current_branch::read_current_branch;
pub use directory_completion_job::{
    DIRECTORY_COMPLETION_CAPACITY, DirectoryCompletionBinding, DirectoryCompletionFailureError,
    DirectoryCompletionIdentity, DirectoryCompletionJob, DirectoryCompletionRow, DirectoryCompletionRowRef,
    DirectoryCompletionRows, DirectoryCompletionRowsError, DirectoryCompletionSpawnError, DirectoryCompletionStatus,
};
pub use discovery::{
    CapReason, DEFAULT_CANDIDATE_CAP, Discovered, DiscoveryOptions, FileDiscovery, GitProgram, MAX_RELATIVE_PATH_BYTES,
    NotAGitProgramError, PathTooLongError, RelativePath, Source, TRUSTED_GIT_PROGRAMS, TrackedFiles, is_hidden_name,
    path_contains_hidden_directory_component,
};
pub use discovery_budget::{
    DiscoveryBudget, DiscoveryCoverage, DiscoveryGap, DiscoveryLimits, RepositoryLimitError, RepositoryLimits,
};
pub use discovery_error::DiscoveryError;
pub use entry::{EntryExpectation, EntryName, NotAnEntryNameError, PathEntry, ResolvedEntry};
pub use file_index::{
    Candidate, CandidateKind, FileIndex, MAX_INDEXED_FILES, MAX_PATH_LEN, MAX_SEARCH_RESULTS, MatchSpan, NameQuery,
    NameQueryScore, SHA256_DIGEST_LEN, SearchResult, roots_digest,
};
pub use file_index_cache::{
    CacheSaveError, CachedFileIndex, MAGIC as FILE_INDEX_CACHE_MAGIC, MAX_BYTES as FILE_INDEX_CACHE_MAX_BYTES,
    load as load_file_index_cache, load_from as load_file_index_cache_from, save as save_file_index_cache,
    save_to as save_file_index_cache_to, scope_roots_digest,
};
pub use file_index_load::{
    IndexCacheAttempt, IndexLoadCache, IndexLoadResult, IndexState, IndexedPath, LoadFailureError, LoadOutcome,
    LoadStage, candidate_kind_matches, current_candidate_kind, discover_scope_candidates, load_index,
};
pub use git::{
    CivilDate, DETACHED_HEAD_PREFIX_LEN, GIT_CONFIG_FILE_BYTES, GIT_INDEX_ENTRIES, GIT_INDEX_FILE_BYTES,
    GIT_METADATA_FILE_BYTES, GIT_READ_BUDGET, GITHUB_HOST, GitHubRepoIdentity, GitInfo, GitReader, HeadRef,
    WorktreeState,
};
pub use git_programs::{RepositoryGitPrograms, repository_git_programs};
pub use glob::{GlobError, MAX_PATTERN_BYTES, PathGlob};
pub use grep::{
    COLLECTION_CAP, CandidateSummary, GrepCounts, GrepError, GrepMatches, GrepQuery, GrepSearch, LineNumber, Match,
    OUTPUT_CAP, REGEX_SIZE_LIMIT_BYTES, SCAN_WINDOW_BYTES, TruncatedReason,
};
pub use ignored::{IGNORED_DIRECTORY_NAMES, is_ignored_directory_name, path_contains_ignored_directory};
pub use listing::{
    DEFAULT_MAX_LIST_ENTRIES, EntryKind, ListedEntry, ListingFailedError, ListingOptions, SCAN_LIMITED_NOTICE,
    render_listing, render_scanned_listing,
};
pub use menu::{DirectoryMenu, MenuAction};
pub use record_tape::{
    Frame, Frames, Kind, MAGIC, TAPE_EXTENSION, Tape, TapeCreation, TapeDestination, TapeError, TapeHeader,
    TapeRecorder, TapeRequest, TapeStartupDestination, TapeStartupInput, TapeStartupPolicy, automatic_tape_destination,
    automatic_tape_name, automatic_tape_root, debug_recording_requested, stdin_capture_requested, tape_request,
    tape_startup_policy,
};
pub use repository::GitUserConfig;
pub use resolve::{PathResolver, PathScope, ResolveError, ResolveMode, ResolvedPath};
pub use root::{WorkspaceRoot, WorkspaceRootError};
pub use runtime::{FileCompletion, FinishedIndexLoad, IndexLoad, SharedWorkspace, WorkspaceRuntime};
pub use safe_git::{
    CLONE_PROGRAMS_OFF, CloneUrl, FilterDriver, GitSubcommand, REPOSITORY_PROGRAMS_OFF, RepositoryFilters, SafeGit,
    SafeGitRefusalError, UntrustedCloneSourceError, clone_command,
};
pub use search_content::{
    SearchContentBudget, SearchContentCoverage, SearchContentError, SearchContentGap, SearchContentLimits,
};
pub use snapshot::{LAUNCH_FLAG_WARNING, WorkspaceSnapshot};
pub use statusline_identity::{StatuslineIdentityRuntime, StatuslineIdentitySnapshot};
pub use worktree::{
    AgentHome, Cleanup, CommitId, GitStderr, GitStep, IsolationUnavailableError, ProjectKey, ProvisionedWorktree,
    WorktreeBranch, WorktreeChanges, WorktreeChildId, WorktreeError, WorktreePlan,
};
