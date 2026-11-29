//! Filling the file index from what the workspace holds.
//!
//! What is kept is what the loader decides rather than how it is driven: which
//! roots are asked and in what order, that a root nobody can read is passed
//! over rather than fatal but that no readable root at all is a failure, that
//! files and directories are merged back into one sorted list, and that every
//! candidate is asked about again before it is offered, because a listing is a
//! moment old by the time anything reads it.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::path::{Component, PathBuf};

use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{CancelToken, DirectoryEntryLimit, FileSystem};
use trogonai_harness_types::FileKind;

use crate::access::AccessScope;
use crate::discovery::{
    DiscoveryError, DiscoveryOptions, FileDiscovery, RelativePath, TrackedFiles, path_contains_ignored_name,
};
use crate::discovery_budget::{DiscoveryBudget, DiscoveryLimits};
use crate::file_index::{Candidate, CandidateKind, FileIndex, MAX_INDEXED_FILES, SHA256_DIGEST_LEN};
use crate::file_index_cache::{self, scope_roots_digest};
pub use crate::indexed_path::IndexedPath;
use crate::root::WorkspaceRoot;

/// How far along the index the picker is looking at is.
///
/// Here it is what a caller holding an optional index and an in-flight load reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IndexState {
    /// Nothing has been asked for yet.
    #[default]
    Idle,
    /// A load is running and nothing is searchable.
    Loading,
    /// There is an index to search.
    Ready,
    /// The first load did not produce one.
    Failed,
}

/// Which half of a load did not finish.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadStage {
    /// Asking the workspace what it holds.
    Discovery,
    /// Turning the answer into an index.
    Storage,
}

impl LoadStage {
    /// The stage as the trace names it.
    #[must_use]
    pub const fn tag_name(self) -> &'static str {
        match self {
            Self::Discovery => "discovery",
            Self::Storage => "storage",
        }
    }
}

/// A load that did not produce an index.
#[derive(Debug, thiserror::Error)]
#[error("the file index could not be built during {}: {error}", stage.tag_name())]
pub struct LoadFailureError {
    /// Which half it stopped in.
    pub stage: LoadStage,
    /// What stopped it.
    #[source]
    pub error: DiscoveryError,
}

/// Digest of the roots whose persisted cache this process already consumed.
///
/// The persisted cache is consumed at most once per scope: the first load paints from disk,
/// then a real scan replaces it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IndexCacheAttempt {
    /// The roots digest already used for a cache read this session.
    pub attempted_digest: Option<[u8; SHA256_DIGEST_LEN]>,
}

impl IndexCacheAttempt {
    /// Whether this load may read the on-disk cache for `scope`.
    #[must_use]
    pub fn allow_cache_for(&mut self, scope: &AccessScope) -> bool {
        let digest = scope_roots_digest(scope);
        let allow = self.attempted_digest.as_ref() != Some(&digest);
        if allow {
            self.attempted_digest = Some(digest);
        }
        allow
    }
}

/// Host services an indexed load may use to warm or persist the cache.
pub struct IndexLoadCache<'a> {
    /// Where cache files are read and written.
    pub files: &'a dyn FileSystem,
    /// Names `$HOME` for cache placement.
    pub environment: &'a dyn Environment,
    /// Timestamps cache payloads.
    pub clock: &'a dyn Clock,
    /// Whether this scope has already consumed its cache file.
    pub attempt: &'a mut IndexCacheAttempt,
}

/// What a load produced, and whether it came from disk.
#[derive(Debug)]
pub struct IndexLoadResult {
    /// The load answer itself.
    pub outcome: LoadOutcome,
    /// Whether the index came from the persisted cache rather than a scan.
    pub from_cache: bool,
}

/// What a load produced.
///
/// Cancellation is its own answer rather than an error, because a load that
/// stops when the session ends has done exactly what it was asked to do, and a
/// caller that treated it as a failure would tell the person their workspace
/// could not be read.
#[derive(Debug)]
pub enum LoadOutcome {
    /// An index to search.
    Ready(FileIndex),
    /// The load stopped part way.
    Failed(LoadFailureError),
    /// The caller asked it to stop.
    Cancelled,
}

impl LoadOutcome {
    /// What a picker holding this outcome and nothing else would report.
    #[must_use]
    pub const fn state(&self) -> IndexState {
        match self {
            Self::Ready(_) => IndexState::Ready,
            Self::Failed(_) | Self::Cancelled => IndexState::Failed,
        }
    }

    /// The index, when there is one.
    #[must_use]
    pub const fn index(&self) -> Option<&FileIndex> {
        match self {
            Self::Ready(index) => Some(index),
            Self::Failed(_) | Self::Cancelled => None,
        }
    }
}

/// Builds an index of everything the scope can reach.
///
/// When `cache` is present and this scope has not yet consumed its cache file, a valid
/// persisted index is returned immediately and `from_cache` is true.
///
/// # Errors
///
/// Never returns an error. A load that could not finish says so as a
/// [`LoadOutcome`], because the caller has to render all three answers and only
/// one of them is worth an error type.
pub async fn load_index(
    discovery: &FileDiscovery,
    scope: &AccessScope,
    cancel: &CancelToken,
    mut cache: Option<IndexLoadCache<'_>>,
) -> IndexLoadResult {
    if cancel.is_cancelled() {
        return IndexLoadResult {
            outcome: LoadOutcome::Cancelled,
            from_cache: false,
        };
    }

    if let Some(context) = cache.as_mut()
        && context.attempt.allow_cache_for(scope)
        && let Some(loaded) = file_index_cache::load(context.files, context.environment, scope).await
    {
        let candidates: Vec<Candidate<'_>> = loaded.entries.iter().filter_map(IndexedPath::as_candidate).collect();
        let index = FileIndex::from_candidates(&candidates);
        if cancel.is_cancelled() {
            return IndexLoadResult {
                outcome: LoadOutcome::Cancelled,
                from_cache: false,
            };
        }
        return IndexLoadResult {
            outcome: LoadOutcome::Ready(index),
            from_cache: true,
        };
    }

    let discovered = match discover_scope_candidates(discovery, scope, cancel).await {
        Ok(discovered) => discovered,
        Err(DiscoveryError::Cancelled) => {
            return IndexLoadResult {
                outcome: LoadOutcome::Cancelled,
                from_cache: false,
            };
        }
        Err(error) => {
            return IndexLoadResult {
                outcome: LoadOutcome::Failed(LoadFailureError {
                    stage: LoadStage::Discovery,
                    error,
                }),
                from_cache: false,
            };
        }
    };

    if let Some(cache) = cache {
        let _ = file_index_cache::save(cache.files, cache.environment, cache.clock, scope, &discovered).await;
    }

    let candidates: Vec<Candidate<'_>> = discovered.iter().filter_map(IndexedPath::as_candidate).collect();
    let index = FileIndex::from_candidates(&candidates);

    if cancel.is_cancelled() {
        return IndexLoadResult {
            outcome: LoadOutcome::Cancelled,
            from_cache: false,
        };
    }
    IndexLoadResult {
        outcome: LoadOutcome::Ready(index),
        from_cache: false,
    }
}

/// Every path the scope's roots hold, in the order the index wants them.
///
/// Roots are asked in scope order, so the primary root's files come first and
/// are the ones shown relative. A root the host will not answer about is passed
/// over: one unreachable additional directory is not a reason to leave the
/// person with no picker at all. No readable root is a different matter, and
/// that is the one discovery failure this reports.
///
/// # Errors
///
/// Returns [`DiscoveryError::Cancelled`] when the caller asked it to stop, and
/// the last host refusal when every root refused.
pub async fn discover_scope_candidates(
    discovery: &FileDiscovery,
    scope: &AccessScope,
    cancel: &CancelToken,
) -> Result<Vec<IndexedPath>, DiscoveryError> {
    let limits = DiscoveryLimits::new(
        DirectoryEntryLimit::new(NonZeroUsize::new(4096).expect("positive picker directory budget")),
        NonZeroUsize::new(1_000_000).expect("positive picker operation budget"),
    );
    discover_scope_candidates_with_budget(discovery, scope, cancel, &mut DiscoveryBudget::new(limits)).await
}

/// Discovers picker candidates using one trusted ledger across roots and projections.
///
/// # Errors
///
/// Returns cancellation, incomplete acquisition, repository resource failures,
/// or host refusals other than an unavailable root.
pub async fn discover_scope_candidates_with_budget(
    discovery: &FileDiscovery,
    scope: &AccessScope,
    cancel: &CancelToken,
    budget: &mut DiscoveryBudget,
) -> Result<Vec<IndexedPath>, DiscoveryError> {
    if cancel.is_cancelled() {
        return Err(DiscoveryError::Cancelled);
    }

    let mut discovered = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut readable_roots = 0_usize;
    let mut last_refusal = None;

    for (root_index, root) in scope.roots().iter().enumerate() {
        if cancel.is_cancelled() {
            return Err(DiscoveryError::Cancelled);
        }
        if discovered.len() >= MAX_INDEXED_FILES {
            break;
        }
        let remaining = MAX_INDEXED_FILES - discovered.len();

        let files = match discovery
            .files_with_budget(root, &file_options(remaining), cancel, budget)
            .await
        {
            Ok(found) => found,
            Err(error @ DiscoveryError::Fs(trogonai_harness_host::FsError::NotFound(_))) => {
                last_refusal = Some(error);
                continue;
            }
            Err(error) => return Err(error),
        };
        if cancel.is_cancelled() {
            return Err(DiscoveryError::Cancelled);
        }
        if files.incomplete() {
            return Err(DiscoveryError::Incomplete(files.coverage));
        }
        let directories = match discovery
            .directories_with_budget(root, &directory_options(remaining), cancel, budget)
            .await
        {
            Ok(found) => {
                if cancel.is_cancelled() {
                    return Err(DiscoveryError::Cancelled);
                }
                if found.incomplete() {
                    return Err(DiscoveryError::Incomplete(found.coverage));
                }
                found.paths
            }
            Err(DiscoveryError::Fs(trogonai_harness_host::FsError::NotFound(_))) => Vec::new(),
            Err(error) => return Err(error),
        };

        readable_roots += 1;

        for (path, kind) in merge_sorted(&files.paths, &directories) {
            if cancel.is_cancelled() {
                return Err(DiscoveryError::Cancelled);
            }
            if discovered.len() >= MAX_INDEXED_FILES {
                break;
            }
            if path_contains_ignored_name(&[".git".to_owned()], path) {
                continue;
            }
            let Some(absolute) = absolute_inside(root, path) else {
                continue;
            };
            if kind == CandidateKind::File && !observed_kind_matches(discovery.file_system(), &absolute, kind).await {
                continue;
            }
            if !seen.insert(absolute.clone()) {
                continue;
            }
            let display = if root_index == 0 {
                path.to_owned()
            } else {
                absolute.to_string_lossy().into_owned()
            };
            let entry = IndexedPath::new(display, kind);
            if entry.as_candidate().is_none() {
                continue;
            }
            discovered.push(entry);
        }
    }

    if readable_roots == 0 && !scope.roots().is_empty() {
        return Err(
            last_refusal.unwrap_or(DiscoveryError::Fs(trogonai_harness_host::fs::FsError::NotFound(
                scope.primary().as_path().to_path_buf(),
            ))),
        );
    }
    Ok(discovered)
}

/// Whether the entry a path names right now is the kind the index recorded.
///
/// The picker acts on a name from a listing that is at least one keystroke old, so what it
/// offers has to be asked about again before it is used.
pub async fn current_candidate_kind(
    files: &dyn FileSystem,
    scope: &AccessScope,
    path: &str,
    expected: CandidateKind,
) -> bool {
    let Some(candidate) = Candidate::new(path, expected) else {
        return false;
    };
    let roots = scope.roots();
    let Some(primary) = roots.first() else {
        return false;
    };

    let absolute = if PathBuf::from(candidate.path()).is_absolute() {
        let named = PathBuf::from(candidate.path());
        if !roots.iter().any(|root| root.contains(&named)) {
            return false;
        }
        named
    } else {
        let Some(absolute) = absolute_inside(primary, candidate.path()) else {
            return false;
        };
        absolute
    };

    observed_kind_matches(files, &absolute, expected).await
}

/// Whether what the host reports at a path is the kind the index recorded.
async fn observed_kind_matches(files: &dyn FileSystem, absolute: &std::path::Path, expected: CandidateKind) -> bool {
    match files.entry_identity(absolute).await {
        Ok(identity) => candidate_kind_matches(expected, identity.kind),
        Err(_) => false,
    }
}

/// Whether a kind the host reports is the kind the index recorded.
///
/// A symlink counts as a file whatever it points at, because the index offers
/// the name and the name is what gets inserted.
#[must_use]
pub const fn candidate_kind_matches(expected: CandidateKind, observed: FileKind) -> bool {
    match expected {
        CandidateKind::File => matches!(observed, FileKind::File | FileKind::SymLink),
        CandidateKind::Directory => matches!(observed, FileKind::Directory),
    }
}

/// The absolute path a relative candidate names, when it stays under the root.
///
/// A listing is not supposed to contain a path that climbs out of the root it
/// came from, and one that does is dropped rather than resolved: the index is
/// what a picker inserts into a prompt, and a path leading somewhere the
/// session cannot reach is worse than a shorter list.
fn absolute_inside(root: &WorkspaceRoot, relative: &str) -> Option<PathBuf> {
    let relative = std::path::Path::new(relative);
    if relative
        .components()
        .any(|component| matches!(component, Component::ParentDir | Component::RootDir))
    {
        return None;
    }
    let absolute = root.join(relative);
    root.contains(&absolute).then_some(absolute)
}

/// The files and the directories of one root as one sorted list.
///
/// Both listings are sorted, so this is a merge rather than a sort, and a file
/// wins a tie. Merging is what keeps a directory next to the files inside it in
/// the list the picker shows before anybody has typed anything.
fn merge_sorted<'p>(files: &'p [RelativePath], directories: &'p [RelativePath]) -> Vec<(&'p str, CandidateKind)> {
    let mut merged = Vec::with_capacity(files.len() + directories.len());
    let mut file_cursor = 0;
    let mut directory_cursor = 0;
    while file_cursor < files.len() || directory_cursor < directories.len() {
        let take_file = directory_cursor >= directories.len()
            || (file_cursor < files.len() && files[file_cursor].as_str() <= directories[directory_cursor].as_str());
        if take_file {
            merged.push((files[file_cursor].as_str(), CandidateKind::File));
            file_cursor += 1;
        } else {
            merged.push((directories[directory_cursor].as_str(), CandidateKind::Directory));
            directory_cursor += 1;
        }
    }
    merged
}

/// How the index asks for files.
///
/// Everything the project does not ignore, including what it has not committed
/// yet, because a person typing a filename means the file on their disk and not
/// only the file the project has committed.
fn file_options(candidate_cap: usize) -> DiscoveryOptions {
    DiscoveryOptions::new()
        .with_candidate_cap(candidate_cap)
        .with_tracked(TrackedFiles::TrackedAndUntracked)
        .including_hidden()
        .sorted()
}

/// How the index asks for directories.
fn directory_options(candidate_cap: usize) -> DiscoveryOptions {
    DiscoveryOptions::new()
        .with_candidate_cap(candidate_cap)
        .including_hidden()
        .sorted()
}

#[cfg(test)]
mod tests;
