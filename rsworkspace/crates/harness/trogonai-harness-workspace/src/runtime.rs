//! Workspace access and file-completion lifecycle for an interactive run.

use std::path::PathBuf;
use std::sync::Arc;

use trogonai_harness_host::{CancelToken, FileSystem};

use crate::{
    AccessError, AccessScope, CandidateKind, DirectoryIdentities, FileDiscovery, FileIndex, GitUserConfig, IndexState,
    LoadOutcome, MatchSpan, PathCompleter, PathCompletion, PathUnavailableError, QueryMode, WorkspaceAccess,
    WorkspaceRoot, current_candidate_kind, load_index, query_mode,
};

/// One file completion, independent of whether it came from an index or a directory listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileCompletion {
    /// The path inserted into the composer.
    pub path: String,
    /// Whether the path names a file or directory.
    pub kind: CandidateKind,
    /// The portions of the path matched by the query.
    pub matched_spans: Vec<MatchSpan>,
}

impl From<PathCompletion> for FileCompletion {
    fn from(completion: PathCompletion) -> Self {
        Self {
            path: completion.path,
            kind: completion.kind,
            matched_spans: completion.matched_spans,
        }
    }
}

/// The work of building one file index, detached from the runtime that asked.
pub struct IndexLoad {
    discovery: Arc<FileDiscovery>,
    scope: AccessScope,
    generation: u64,
}

impl IndexLoad {
    /// Builds the index.
    pub async fn run(self) -> FinishedIndexLoad {
        let outcome = load_index(&self.discovery, &self.scope, &CancelToken::new(), None)
            .await
            .outcome;
        FinishedIndexLoad {
            outcome,
            generation: self.generation,
        }
    }
}

/// An index build that has finished and is waiting to be installed.
pub struct FinishedIndexLoad {
    outcome: LoadOutcome,
    generation: u64,
}

/// Workspace state and the services whose answers depend on it.
pub struct WorkspaceRuntime {
    root: WorkspaceRoot,
    access: WorkspaceAccess,
    files: Arc<dyn FileSystem>,
    identities: DirectoryIdentities,
    discovery: Arc<FileDiscovery>,
    completer: Arc<PathCompleter>,
    load_generation: u64,
    index: Option<FileIndex>,
    index_state: IndexState,
    index_enabled: bool,
}

impl WorkspaceRuntime {
    /// Creates a runtime over one workspace.
    #[must_use]
    pub fn new(root: WorkspaceRoot, access: WorkspaceAccess, files: Arc<dyn FileSystem>, index_enabled: bool) -> Self {
        Self {
            root,
            access,
            identities: DirectoryIdentities::new(Arc::clone(&files)),
            discovery: Arc::new(FileDiscovery::new(Arc::clone(&files))),
            completer: Arc::new(PathCompleter::new(Arc::clone(&files))),
            load_generation: 0,
            files,
            index: None,
            index_state: IndexState::Idle,
            index_enabled,
        }
    }

    /// Reads the user's and the system's git config when listing files.
    #[must_use]
    pub fn with_git_user_config(mut self, config: GitUserConfig) -> Self {
        self.discovery = Arc::new(FileDiscovery::new(Arc::clone(&self.files)).with_git_user_config(config));
        self
    }

    /// The workspace root.
    #[must_use]
    pub fn root(&self) -> &WorkspaceRoot {
        &self.root
    }

    /// The additional-directory state.
    #[must_use]
    pub fn access(&self) -> &WorkspaceAccess {
        &self.access
    }

    /// The directories reachable right now.
    #[must_use]
    pub fn scope(&self) -> AccessScope {
        self.access.scope(self.root.clone())
    }

    /// The current file-index lifecycle state.
    #[must_use]
    pub const fn index_state(&self) -> IndexState {
        self.index_state
    }

    /// Replaces access state without rebuilding the index.
    pub fn adopt(&mut self, access: WorkspaceAccess) {
        self.access = access;
    }

    /// Applies a relaunch's command-line directories.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when a command-line directory cannot be resolved.
    pub async fn apply_launch(
        &mut self,
        command_line_directories: &[PathBuf],
        saved_suppressed: bool,
    ) -> Result<(), AccessError> {
        self.access = self
            .access
            .relaunched(&self.identities, &self.root, command_line_directories, saved_suppressed)
            .await?;
        Ok(())
    }

    /// Installs staged access and rebuilds the index when its scope changed.
    ///
    /// Returns whether the reachable workspace changed.
    pub async fn install(&mut self, replacement: WorkspaceAccess) -> bool {
        let changed = !self.access.same_directories(&replacement);
        self.access = replacement;
        if changed && self.index_enabled {
            self.refresh_file_index().await;
        }
        changed
    }

    /// Starts the initial file-index load when this runtime supports one.
    pub async fn start_file_index(&mut self) {
        if !self.index_enabled {
            return;
        }
        self.refresh_file_index().await;
    }

    /// Rebuilds the file index for the current scope.
    pub async fn refresh_file_index(&mut self) {
        if let Some(job) = self.begin_index_load() {
            let finished = job.run().await;
            self.finish_index_load(finished);
        }
    }

    /// Marks the index as loading and hands back the work that builds it.
    ///
    /// The work owns everything it needs, so it can run without this runtime
    /// borrowed, and a caller that shares the runtime behind a lock never has
    /// to hold that lock while the index builds. Searches made meanwhile find
    /// no indexed paths.
    pub fn begin_index_load(&mut self) -> Option<IndexLoad> {
        if !self.index_enabled {
            return None;
        }
        self.load_generation += 1;
        self.index_state = IndexState::Loading;
        Some(IndexLoad {
            discovery: Arc::clone(&self.discovery),
            scope: self.scope(),
            generation: self.load_generation,
        })
    }

    /// Installs a finished load, unless a newer load has begun since.
    ///
    /// Returns whether the result was installed.
    pub fn finish_index_load(&mut self, finished: FinishedIndexLoad) -> bool {
        if finished.generation != self.load_generation {
            return false;
        }
        match finished.outcome {
            LoadOutcome::Ready(index) => {
                self.index = Some(index);
                self.index_state = IndexState::Ready;
            }
            outcome @ (LoadOutcome::Failed(_) | LoadOutcome::Cancelled) => {
                self.index = None;
                self.index_state = outcome.state();
            }
        }
        true
    }

    /// The indexed answers to a query, without touching the file system.
    ///
    /// Empty while the index is not ready.
    #[must_use]
    pub fn index_completions(&self, query: &str, limit: usize) -> Vec<FileCompletion> {
        self.index
            .as_ref()
            .map_or_else(Vec::new, |index| index.search(query, limit))
            .into_iter()
            .map(|result| FileCompletion {
                path: result.path.to_owned(),
                kind: result.kind,
                matched_spans: result.matched_spans,
            })
            .collect()
    }

    /// The directory-listing completer and the root it answers from, for a
    /// caller that must await a listing without holding this runtime.
    #[must_use]
    pub fn path_completer(&self) -> (Arc<PathCompleter>, WorkspaceRoot) {
        (Arc::clone(&self.completer), self.root.clone())
    }

    /// Rechecks directory availability and installs any changed state.
    ///
    /// # Errors
    ///
    /// Returns [`AccessError`] when the host refuses the availability check.
    pub async fn refresh_availability(&mut self) -> Result<bool, AccessError> {
        if !self.index_enabled {
            return Ok(false);
        }
        let Some(replacement) = self.access.refreshed(&self.identities, &self.root).await? else {
            return Ok(false);
        };
        Ok(self.install(replacement).await)
    }

    /// Answers a file-completion query from the index or one explicit directory.
    ///
    /// # Errors
    ///
    /// Returns [`PathUnavailableError`] when an explicit query's directory cannot be listed.
    pub async fn file_completions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<FileCompletion>, PathUnavailableError> {
        match query_mode(query) {
            QueryMode::WorkspaceIndex => Ok(self.index_completions(query, limit)),
            QueryMode::ExplicitPath => Ok(self
                .completer
                .complete(&self.root, query, limit)
                .await?
                .into_iter()
                .map(FileCompletion::from)
                .collect()),
        }
    }

    /// Whether this query's answers depend on the workspace index.
    #[must_use]
    pub fn file_completions_depend_on_index(query: &str) -> bool {
        query_mode(query) == QueryMode::WorkspaceIndex
    }

    /// Whether a completion still names the kind it was offered as.
    pub async fn is_current_file_completion(&self, query: &str, path: &str, kind: CandidateKind) -> bool {
        match query_mode(query) {
            QueryMode::WorkspaceIndex => current_candidate_kind(self.files.as_ref(), &self.scope(), path, kind).await,
            QueryMode::ExplicitPath => self.completer.is_current_kind(&self.root, path, kind).await,
        }
    }
}

/// A runtime shared between the thread that builds its index and the threads
/// that search it.
///
/// No method holds the lock while the index builds or while a directory is
/// listed, so a search made during a build returns at once with whatever the
/// index holds so far.
#[derive(Clone)]
pub struct SharedWorkspace {
    runtime: Arc<std::sync::Mutex<WorkspaceRuntime>>,
}

type IndexBuilder = Box<dyn FnOnce(IndexLoad) -> FinishedIndexLoad + Send>;

impl SharedWorkspace {
    /// Shares a runtime.
    #[must_use]
    pub fn new(runtime: WorkspaceRuntime) -> Self {
        Self {
            runtime: Arc::new(std::sync::Mutex::new(runtime)),
        }
    }

    /// Locks the runtime for a short, synchronous read or update.
    ///
    /// Never keep the guard across an await.
    pub fn lock(&self) -> std::sync::MutexGuard<'_, WorkspaceRuntime> {
        self.runtime.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Starts building the index on a thread of its own and returns at once.
    ///
    /// `on_done` runs after the result is installed, so a caller can ask for a
    /// fresh frame.
    pub fn start_index_in_background(&self, on_done: impl FnOnce() + Send + 'static) {
        self.start_index_with(Box::new(|job| futures_executor::block_on(job.run())), on_done);
    }

    fn start_index_with(&self, build: IndexBuilder, on_done: impl FnOnce() + Send + 'static) {
        let Some(job) = self.lock().begin_index_load() else {
            return;
        };
        let shared = self.clone();
        let spawned = std::thread::Builder::new()
            .name("trogonai-file-index".to_owned())
            .spawn(move || {
                let finished = build(job);
                shared.lock().finish_index_load(finished);
                on_done();
            });
        if spawned.is_err() {
            let mut runtime = self.lock();
            runtime.index_state = IndexState::Failed;
        }
    }

    /// Completions for a query, without the lock held across any await.
    ///
    /// # Errors
    ///
    /// Returns [`PathUnavailableError`] when a directory listing is refused.
    pub async fn file_completions(
        &self,
        query: &str,
        limit: usize,
    ) -> Result<Vec<FileCompletion>, PathUnavailableError> {
        match query_mode(query) {
            QueryMode::WorkspaceIndex => Ok(self.lock().index_completions(query, limit)),
            QueryMode::ExplicitPath => {
                let (completer, root) = self.lock().path_completer();
                Ok(completer
                    .complete(&root, query, limit)
                    .await?
                    .into_iter()
                    .map(FileCompletion::from)
                    .collect())
            }
        }
    }
}

#[cfg(test)]
mod tests;
