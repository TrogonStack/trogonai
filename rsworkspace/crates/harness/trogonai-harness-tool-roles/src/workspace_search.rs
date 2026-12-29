//! Host backend for the `workspace-search` import.
//!
//! A search runs over the same admitted roots as `workspace-read`. The guest
//! names a root by opaque workspace id and a relative path; this module resolves
//! it through the held directory capability, lists candidates with the
//! workspace's own ignore rules, and reads file bytes only through handles
//! opened below that capability without following a link. A link that leaves
//! the root is therefore never read, however the walk found it.
//!
//! An approved search root outside the workspace is searched the same way,
//! below the directory handle held since approval, or, for one file, from the
//! file handle itself. Candidates are listed with the user's git config under
//! the call's home, so a file ignored globally is left out as natively.

#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use sha2::{Digest, Sha256};
use trogonai_harness_contracts::permission::ResolvedReadTarget;
use trogonai_harness_host::{
    CancelToken, Child, Directory, FileReadLimit, FinalSymlinkPolicy, FsError, OpenedRegularFile, SearchFileAccess,
    SearchFileRead, SearchReadError,
};
use trogonai_harness_text::boundary::backward_boundary;
use trogonai_harness_tooling::search_read_judge::SearchReadJudge;
use trogonai_harness_types::FileKind;
use trogonai_harness_workspace::{
    COLLECTION_CAP, DEFAULT_CANDIDATE_CAP, DiscoveryError, DiscoveryOptions, FileDiscovery, GitUserConfig, GrepError,
    GrepMatches, GrepQuery, GrepSearch, MAX_PATTERN_BYTES, Match, PathGlob, SearchContentBudget, SearchContentError,
    SearchContentLimits, TrackedFiles, WorkspaceRoot, glob_output, path_contains_hidden_directory_component,
};
use wasmtime::component::{Accessor, Linker};

use crate::workspace_files::{
    SearchReach, WorkspaceFileData, WorkspaceFileError, WorkspaceFiles, error_to_wit, map_fs, relative_components,
    with_files,
};

/// Generated guest contract for the `search-tool` world.
#[allow(missing_docs)]
pub mod bindings;

use bindings::trogonstack::trogonai_tool::{types as wit_types, workspace_search as wit_search};

mod constants;
use constants::{CURSOR_TAG, ELLIPSIS, HIT_OVERHEAD_BYTES};

mod search_gate;

/// Links `workspace-search` into a store that owns a [`WorkspaceFiles`] field.
pub fn add_to_linker<T: Send>(linker: &mut Linker<T>, get: fn(&mut T) -> &mut WorkspaceFiles) -> wasmtime::Result<()> {
    wit_search::add_to_linker::<T, WorkspaceFileData>(linker, get)
}

/// Host ceilings every search runs under, whatever the request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkspaceSearchLimits {
    /// Most matches one page returns.
    pub page_entries: usize,
    /// Most bytes of paths and excerpts one page returns.
    pub page_bytes: usize,
    /// Longest workspace-relative path a match may carry.
    pub path_bytes: usize,
    /// Longest excerpt a match may carry.
    pub excerpt_bytes: usize,
    /// Longest pattern or glob a request may carry.
    pub pattern_bytes: usize,
    /// Most matches one search collects before it stops.
    pub collected_matches: usize,
    /// Most candidate files one search lists.
    pub candidates: usize,
    /// File and operation byte ceilings for content reads.
    pub content: SearchContentLimits,
    /// Most context lines a match carries on each side.
    pub context_lines: usize,
    /// Largest file context lines are read out of.
    pub context_file_bytes: usize,
}

impl Default for WorkspaceSearchLimits {
    fn default() -> Self {
        Self {
            page_entries: 200,
            page_bytes: 256 * 1024,
            path_bytes: 4096,
            excerpt_bytes: 1024,
            pattern_bytes: MAX_PATTERN_BYTES,
            collected_matches: COLLECTION_CAP,
            candidates: DEFAULT_CANDIDATE_CAP,
            content: SearchContentLimits::default(),
            context_lines: 5,
            context_file_bytes: 200 * 1024,
        }
    }
}

/// Why a search was refused or stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum WorkspaceSearchError {
    /// The query kind, pattern, or required backend is not available.
    #[error("query is not supported")]
    Unsupported,
    /// The cursor was not minted for this workspace, query, and result set.
    #[error("cursor does not belong to this search")]
    InvalidCursor,
    /// The caller asked the search to stop.
    #[error("search was cancelled")]
    Cancelled,
    /// The shared workspace boundary refused the request.
    #[error(transparent)]
    File(#[from] WorkspaceFileError),
}

/// How a pattern is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrepPattern {
    /// The literal or the regular expression.
    pub text: String,
    /// Whether `text` is a regular expression.
    pub regular_expression: bool,
    /// Whether case is ignored.
    pub case_insensitive: bool,
}

/// What a search looks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchQuery {
    /// File paths matching a glob.
    Glob(String),
    /// Lines matching a pattern.
    Grep(GrepPattern),
    /// Ranked semantic matches. No semantic backend is granted to this host.
    Semantic(String),
    /// Candidate paths, listed without reading file contents.
    Candidates,
}

/// What a grep answers with. A glob reads `Count`, and answers anything
/// else with its matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OutputMode {
    /// The matching lines.
    #[default]
    Matches,
    /// One entry per file that holds a match.
    FilesWithMatches,
    /// How many lines and files matched.
    Count,
}

/// Shaping of a result. A glob reads only `mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GrepOptions {
    /// What the answer lists.
    pub mode: OutputMode,
    /// Lines of context on each side of a match, capped by the host.
    pub context_lines: u32,
    /// Results skipped from the start. Refused together with a cursor.
    pub offset: u32,
}

/// One search request, in host terms.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchInput {
    /// Opaque id of an admitted workspace.
    pub workspace_id: String,
    /// Search root, relative to the workspace.
    pub relative_path: String,
    /// What to look for.
    pub query: SearchQuery,
    /// Optional glob applied to candidate paths below the search root.
    pub glob_filter: Option<String>,
    /// Bytes of paths and excerpts the caller can take in one page.
    pub max_result_bytes: u32,
    /// Cursor minted by an earlier page of this same search.
    pub cursor: Option<String>,
    /// Matches the caller can take in one page.
    pub max_entries: u32,
    /// Output shaping: every field for a grep, `mode` alone for a glob.
    pub grep: GrepOptions,
}

/// A numbered line of context around a match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ContextLine {
    /// One-based line number.
    pub line: u32,
    /// The line, clipped to the host ceiling.
    pub text: String,
}

/// One match, relative to the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    /// Workspace-relative path.
    pub path: String,
    /// One-based line of a grep match.
    pub line: Option<u32>,
    /// Text of the matching line, clipped to the host ceiling.
    pub excerpt: Option<String>,
    /// Lines before the match, in file order.
    pub context_before: Vec<ContextLine>,
    /// Lines after the match, in file order.
    pub context_after: Vec<ContextLine>,
}

impl SearchHit {
    fn new(path: String, line: Option<u32>, excerpt: Option<String>) -> Self {
        Self {
            path,
            line,
            excerpt,
            context_before: Vec::new(),
            context_after: Vec::new(),
        }
    }

    fn payload_bytes(&self) -> usize {
        let context = |lines: &[ContextLine]| {
            lines
                .iter()
                .map(|line| line.text.len() + HIT_OVERHEAD_BYTES)
                .sum::<usize>()
        };
        self.path.len()
            + self.excerpt.as_ref().map_or(0, String::len)
            + HIT_OVERHEAD_BYTES
            + context(&self.context_before)
            + context(&self.context_after)
    }
}

/// Where a page sits in the collected result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResultWindow {
    /// Zero-based index of the first result on the page.
    pub start: u32,
    /// Results of the requested mode the search collected.
    pub total: u32,
}

/// How much a search found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MatchCounts {
    /// Matching lines collected.
    pub matching_lines: u32,
    /// Files holding at least one of them.
    pub matching_files: u32,
}

/// One page of matches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchPageResult {
    /// The matches on this page.
    pub hits: Vec<SearchHit>,
    /// Cursor for the following page, when the host knows there is one.
    pub next: Option<String>,
    /// Whether any match may be missing from the answer, for any reason.
    pub truncated: bool,
    /// Whether the search stopped at a host limit or skipped content.
    pub incomplete: bool,
    /// Where this page sits in the collected result.
    pub window: ResultWindow,
    /// Totals, for the count mode only.
    pub counts: Option<MatchCounts>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Target {
    Directory,
    File,
}

enum Prepared {
    Glob(PathGlob),
    /// A glob whose fixed directory prefix names nothing to walk, so nothing
    /// can match, as natively.
    NoGlobBase,
    Grep(GrepQuery),
    Candidates,
}

/// What a search reads file contents through.
enum Access {
    /// Everything below a held directory, opened without following a link.
    Root(Box<dyn Directory>),
    /// One held file, reached only by its canonical path.
    File {
        path: PathBuf,
        file: Arc<dyn OpenedRegularFile>,
    },
}

/// A validated search that owns everything it needs and borrows nothing.
pub struct PreparedSearch {
    access: Access,
    files: Arc<dyn trogonai_harness_host::FileSystem>,
    root_path: PathBuf,
    git_config: GitUserConfig,
    judge: Option<SearchReadJudge>,
    components: Vec<String>,
    target: Target,
    prepared: Prepared,
    filter: Option<PathGlob>,
    hidden: bool,
    fingerprint: String,
    offset_cursor: Option<String>,
    mode: OutputMode,
    context_lines: usize,
    offset: usize,
    max_entries: usize,
    max_bytes: usize,
    limits: WorkspaceSearchLimits,
    cancel: CancelToken,
}

impl WorkspaceFiles {
    /// Validates a request against the admitted roots without touching file
    /// contents.
    pub fn prepare_search(&self, input: SearchInput) -> Result<PreparedSearch, WorkspaceSearchError> {
        let limits = *self.search_limits();
        let pattern_text = match &input.query {
            SearchQuery::Semantic(_) => {
                return Err(WorkspaceSearchError::Unsupported);
            }
            SearchQuery::Glob(pattern) => pattern.as_str(),
            SearchQuery::Grep(pattern) => pattern.text.as_str(),
            SearchQuery::Candidates => "",
        };
        if pattern_text.len() > limits.pattern_bytes
            || input
                .glob_filter
                .as_ref()
                .is_some_and(|filter| filter.len() > limits.pattern_bytes)
            || input.max_entries == 0
            || input.max_result_bytes == 0
        {
            return Err(WorkspaceFileError::LimitExceeded.into());
        }
        let mut components = self.rooted_components(&input.workspace_id, &input.relative_path)?;
        let (target, access, root_path) = match self.search_reach(&input.workspace_id)? {
            SearchReach::Root => {
                let target = target_of(self.search_target_kind(&input.workspace_id, &components)?)?;
                (
                    target,
                    Access::Root(self.duplicate_root(&input.workspace_id)?),
                    self.root_path(&input.workspace_id)?.to_path_buf(),
                )
            }
            // One approved file answers to its own name and nothing else.
            SearchReach::File { name, file, parent } => {
                if components != [name.clone()] {
                    return Err(WorkspaceFileError::EscapedRoot.into());
                }
                (
                    Target::File,
                    Access::File {
                        path: parent.join(&name),
                        file,
                    },
                    parent,
                )
            }
        };
        let filter = input
            .glob_filter
            .as_deref()
            .map(PathGlob::compile)
            .transpose()
            .map_err(|_| WorkspaceFileError::LimitExceeded)?;
        let prepared = match &input.query {
            // A file is matched by its name against the whole pattern. A
            // directory is walked from the pattern's fixed prefix, and only
            // what still globs is matched below it, as the native tool does.
            SearchQuery::Glob(pattern) if target == Target::File => {
                Prepared::Glob(PathGlob::compile(pattern.as_str()).map_err(|_| WorkspaceFileError::LimitExceeded)?)
            }
            SearchQuery::Glob(pattern) => {
                let split = glob_output::split_static_base(pattern);
                let walked = if split.base.is_empty() || split.base == "." {
                    Some(Vec::new())
                } else {
                    self.glob_base(&input.workspace_id, &components, split.base)?
                };
                match walked {
                    Some(base) => {
                        components.extend(base);
                        Prepared::Glob(PathGlob::compile(split.pattern).map_err(|_| WorkspaceFileError::LimitExceeded)?)
                    }
                    None => Prepared::NoGlobBase,
                }
            }
            SearchQuery::Grep(pattern) => {
                let query = if pattern.regular_expression {
                    GrepQuery::regex(&pattern.text, pattern.case_insensitive)
                        .map_err(|_| WorkspaceSearchError::Unsupported)?
                } else if pattern.case_insensitive {
                    GrepQuery::new(pattern.text.as_str()).ignoring_case()
                } else {
                    GrepQuery::new(pattern.text.as_str())
                };
                Prepared::Grep(match &filter {
                    Some(filter) => query.within(filter.clone()),
                    None => query,
                })
            }
            SearchQuery::Candidates => Prepared::Candidates,
            SearchQuery::Semantic(_) => return Err(WorkspaceSearchError::Unsupported),
        };
        let grepping = matches!(input.query, SearchQuery::Grep(_));
        let mode = match (&input.query, input.grep.mode) {
            (SearchQuery::Grep(_), mode) => mode,
            (SearchQuery::Glob(_), OutputMode::Count) => OutputMode::Count,
            _ => OutputMode::Matches,
        };
        let context_lines = if mode == OutputMode::Matches && grepping {
            usize::try_from(input.grep.context_lines)
                .unwrap_or(usize::MAX)
                .min(limits.context_lines)
        } else {
            0
        };
        // Only a context reread needs each match's file kept open.
        let prepared = match prepared {
            Prepared::Grep(query) if context_lines > 0 => Prepared::Grep(query.keeping_sources()),
            other => other,
        };
        let offset = if grepping {
            usize::try_from(input.grep.offset).unwrap_or(usize::MAX)
        } else {
            0
        };
        if input.cursor.is_some() {
            if offset > 0 {
                return Err(WorkspaceSearchError::Unsupported);
            }
            if mode == OutputMode::Count {
                return Err(WorkspaceSearchError::InvalidCursor);
            }
        }
        let joined = components.join("/");
        let hidden = path_contains_hidden_directory_component(&joined)
            || path_contains_hidden_directory_component(pattern_text)
            || input
                .glob_filter
                .as_deref()
                .is_some_and(path_contains_hidden_directory_component);
        let fingerprint = fingerprint(&input, &joined, mode, context_lines);
        Ok(PreparedSearch {
            access,
            files: self.search_files(),
            root_path,
            git_config: self.search_git_config(),
            judge: self.search_judge(),
            components,
            target,
            prepared,
            filter,
            hidden,
            fingerprint,
            offset_cursor: input.cursor,
            mode,
            context_lines,
            offset,
            max_entries: usize::try_from(input.max_entries)
                .unwrap_or(usize::MAX)
                .min(limits.page_entries),
            max_bytes: usize::try_from(input.max_result_bytes)
                .unwrap_or(usize::MAX)
                .min(limits.page_bytes),
            limits,
            cancel: self.search_cancellation(),
        })
    }
}

impl WorkspaceFiles {
    /// The components of a glob's fixed prefix below the search root, or
    /// `None` when it names nothing to walk: no entry, or one that is not a
    /// directory. A prefix that leaves the root is refused.
    fn glob_base(
        &self,
        workspace_id: &str,
        root: &[String],
        base: &str,
    ) -> Result<Option<Vec<String>>, WorkspaceSearchError> {
        if base.starts_with('/') || base.starts_with('\\') {
            return Err(WorkspaceFileError::EscapedRoot.into());
        }
        let base = relative_components(base)?;
        let walked = root.iter().cloned().chain(base.iter().cloned()).collect::<Vec<_>>();
        match self.search_target_kind(workspace_id, &walked) {
            Ok(FileKind::Directory) => Ok(Some(base)),
            Ok(FileKind::SymLink) => Err(WorkspaceFileError::EscapedRoot.into()),
            Ok(_) | Err(WorkspaceFileError::NotFound | WorkspaceFileError::WrongKind) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

/// How a search treats a root of `kind`.
fn target_of(kind: FileKind) -> Result<Target, WorkspaceSearchError> {
    match kind {
        FileKind::Directory => Ok(Target::Directory),
        FileKind::File => Ok(Target::File),
        FileKind::SymLink => Err(WorkspaceFileError::EscapedRoot.into()),
        _ => Err(WorkspaceFileError::WrongKind.into()),
    }
}

impl PreparedSearch {
    /// Runs the search off the calling thread and pages its result.
    ///
    /// Dropping the future cancels the search, so an abandoned call does not
    /// leave a scan running. A search waits its turn when the process's
    /// descriptor limit has no room for another walk (see [`search_gate`]).
    pub async fn run(self) -> Result<SearchPageResult, WorkspaceSearchError> {
        // Armed before the wait for admission, so a future dropped while it
        // waits still cancels its search.
        let guard = CancelOnDrop::new(self.cancel.clone());
        let keeps_matched_files = matches!(&self.prepared, Prepared::Grep(query) if query.keeps_sources());
        let admitted = tokio::select! {
            biased;
            () = self.cancel.cancelled() => return Err(WorkspaceSearchError::Cancelled),
            admitted = search_gate::admit(keeps_matched_files) => admitted,
        };
        let job = Job {
            access: self.access,
            files: self.files,
            root_path: self.root_path,
            git_config: self.git_config,
            judge: self.judge,
            count_only: self.mode == OutputMode::Count,
            components: self.components,
            target: self.target,
            prepared: self.prepared,
            filter: self.filter,
            hidden: self.hidden,
            limits: self.limits,
            cancel: self.cancel,
        };
        let shape = Shape {
            fingerprint: self.fingerprint,
            cursor: self.offset_cursor,
            mode: self.mode,
            context_lines: self.context_lines,
            offset: self.offset,
            max_entries: self.max_entries,
            max_bytes: self.max_bytes,
        };
        // The permit moves into the walk: a dropped future cancels the walk, but
        // its descriptors stay open until it notices, so they stay counted.
        let result = tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            block_on(execute(job, shape))
        })
        .await;
        guard.disarm();
        result.map_err(|_| WorkspaceFileError::Failed)?
    }
}

struct CancelOnDrop {
    token: CancelToken,
    armed: bool,
}

impl CancelOnDrop {
    const fn new(token: CancelToken) -> Self {
        Self { token, armed: true }
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.token.cancel();
        }
    }
}

struct Job {
    access: Access,
    files: Arc<dyn trogonai_harness_host::FileSystem>,
    root_path: PathBuf,
    git_config: GitUserConfig,
    /// The core's gate, asked about each file before it is read.
    judge: Option<SearchReadJudge>,
    /// Only how many match is wanted, so a glob counts past the cap on the
    /// paths it would otherwise keep.
    count_only: bool,
    components: Vec<String>,
    target: Target,
    prepared: Prepared,
    filter: Option<PathGlob>,
    hidden: bool,
    limits: WorkspaceSearchLimits,
    cancel: CancelToken,
}

struct Shape {
    fingerprint: String,
    cursor: Option<String>,
    mode: OutputMode,
    context_lines: usize,
    offset: usize,
    max_entries: usize,
    max_bytes: usize,
}

struct Collected {
    hits: Vec<SearchHit>,
    sources: Vec<Match>,
    incomplete: bool,
    /// How many paths a glob counted without keeping them.
    path_count: Option<usize>,
}

async fn execute(job: Job, shape: Shape) -> Result<SearchPageResult, WorkspaceSearchError> {
    let cancel = job.cancel.clone();
    let limits = job.limits;
    let mut budget = SearchContentBudget::new(limits.content);
    let mut collected = collect(job, &mut budget).await?;
    match shape.mode {
        OutputMode::Count => return Ok(counted(&collected)),
        OutputMode::FilesWithMatches => collected = distinct_files(collected),
        OutputMode::Matches => {}
    }
    let total = collected.hits.len();
    let start = match shape.cursor.as_deref() {
        Some(_) => read_cursor(shape.cursor.as_deref(), &shape.fingerprint, &collected.hits)?,
        None => shape.offset.min(total),
    };
    if shape.context_lines > 0 {
        let end = start.saturating_add(shape.max_entries).min(total);
        for index in start..end {
            let context = read_context(
                &collected.sources[index],
                collected.hits[index].line,
                shape.context_lines,
                &limits,
                &mut budget,
                &cancel,
                &mut collected.incomplete,
            )
            .await?;
            if let Some((before, after)) = context {
                collected.hits[index].context_before = before;
                collected.hits[index].context_after = after;
            }
        }
    }
    page(
        &collected,
        &shape.fingerprint,
        start,
        shape.max_entries,
        shape.max_bytes,
    )
}

fn count_to_u32(count: usize) -> u32 {
    u32::try_from(count).unwrap_or(u32::MAX)
}

fn counted(collected: &Collected) -> SearchPageResult {
    if let Some(paths) = collected.path_count {
        return SearchPageResult {
            hits: Vec::new(),
            next: None,
            truncated: collected.incomplete,
            incomplete: collected.incomplete,
            window: ResultWindow {
                start: 0,
                total: count_to_u32(paths),
            },
            counts: Some(MatchCounts {
                matching_lines: count_to_u32(paths),
                matching_files: count_to_u32(paths),
            }),
        };
    }
    let files = collected
        .hits
        .iter()
        .map(|hit| hit.path.as_str())
        .collect::<std::collections::HashSet<_>>()
        .len();
    SearchPageResult {
        hits: Vec::new(),
        next: None,
        truncated: collected.incomplete,
        incomplete: collected.incomplete,
        window: ResultWindow {
            start: 0,
            total: count_to_u32(collected.hits.len()),
        },
        counts: Some(MatchCounts {
            matching_lines: count_to_u32(collected.hits.len()),
            matching_files: count_to_u32(files),
        }),
    }
}

fn distinct_files(collected: Collected) -> Collected {
    let mut seen = std::collections::HashSet::new();
    let hits = collected
        .hits
        .into_iter()
        .filter(|hit| seen.insert(hit.path.clone()))
        .map(|hit| SearchHit::new(hit.path, None, None))
        .collect();
    Collected {
        hits,
        sources: Vec::new(),
        incomplete: collected.incomplete,
        path_count: None,
    }
}

async fn read_context(
    source: &Match,
    line: Option<u32>,
    context_lines: usize,
    limits: &WorkspaceSearchLimits,
    budget: &mut SearchContentBudget,
    cancel: &CancelToken,
    incomplete: &mut bool,
) -> Result<Option<(Vec<ContextLine>, Vec<ContextLine>)>, WorkspaceSearchError> {
    let (Some(file), Some(line)) = (source.source(), line) else {
        return Err(WorkspaceFileError::Failed.into());
    };
    let bytes = match budget
        .read_file_prefix(file, FileReadLimit::new(limits.context_file_bytes + 1), cancel)
        .await
    {
        Ok(bytes) => bytes,
        Err(SearchContentError::Cancelled) => return Err(WorkspaceSearchError::Cancelled),
        Err(SearchContentError::Limit(_)) => {
            *incomplete = true;
            return Ok(None);
        }
        Err(SearchContentError::Host(_)) => return Ok(None),
    };
    if bytes.len() > limits.context_file_bytes || !trogonai_harness_text::is_model_safe(&bytes) {
        return Ok(None);
    }
    let Ok(text) = String::from_utf8(bytes) else {
        return Ok(None);
    };
    let first = line.saturating_sub(count_to_u32(context_lines)).max(1);
    let last = line.saturating_add(count_to_u32(context_lines));
    let mut before = Vec::new();
    let mut after = Vec::new();
    for (index, raw) in text.split_inclusive('\n').enumerate() {
        let number = count_to_u32(index + 1);
        if number < first {
            continue;
        }
        if number > last {
            break;
        }
        if number == line {
            continue;
        }
        let entry = ContextLine {
            line: number,
            text: clip(raw.strip_suffix('\n').unwrap_or(raw), limits.excerpt_bytes),
        };
        if number < line {
            before.push(entry);
        } else {
            after.push(entry);
        }
    }
    Ok(Some((before, after)))
}

async fn collect(job: Job, budget: &mut SearchContentBudget) -> Result<Collected, WorkspaceSearchError> {
    if job.cancel.is_cancelled() {
        return Err(WorkspaceSearchError::Cancelled);
    }
    let workspace = WorkspaceRoot::new(job.root_path.clone()).map_err(|_| WorkspaceFileError::Failed)?;
    let absolute = components_path(&job.root_path, &job.components);
    let relative_prefix = job.components.join("/");
    let discovery = FileDiscovery::new(Arc::clone(&job.files)).with_git_user_config(job.git_config.clone());
    let mut options = DiscoveryOptions::new()
        .with_tracked(TrackedFiles::TrackedAndUntracked)
        .with_candidate_cap(job.limits.candidates)
        .sorted();
    if job.hidden {
        options = options.including_hidden();
    }
    match &job.prepared {
        Prepared::NoGlobBase => Ok(Collected {
            hits: Vec::new(),
            sources: Vec::new(),
            incomplete: false,
            path_count: job.count_only.then_some(0),
        }),
        Prepared::Candidates if job.target == Target::File => {
            let matched = job
                .filter
                .as_ref()
                .is_none_or(|filter| filter.matches_path(&relative_prefix));
            Ok(Collected {
                hits: if matched {
                    vec![SearchHit::new(relative_prefix.clone(), None, None)]
                } else {
                    Vec::new()
                },
                sources: Vec::new(),
                incomplete: false,
                path_count: job.count_only.then_some(usize::from(matched)),
            })
        }
        Prepared::Candidates => {
            let root = WorkspaceRoot::new(absolute).map_err(|_| WorkspaceFileError::Failed)?;
            let discovered = discovery
                .files(&root, &options, &job.cancel)
                .await
                .map_err(map_discovery)?;
            let mut incomplete = discovered.incomplete() || discovered.skipped_overlong > 0;
            let mut hits = Vec::new();
            for candidate in &discovered.paths {
                let path = candidate.as_str();
                if job.filter.as_ref().is_some_and(|filter| !filter.matches_path(path)) {
                    continue;
                }
                if hits.len() >= job.limits.collected_matches {
                    incomplete = true;
                    break;
                }
                let full = join_relative(&relative_prefix, path);
                if full.len() > job.limits.path_bytes {
                    incomplete = true;
                    continue;
                }
                hits.push(SearchHit::new(full, None, None));
            }
            Ok(Collected {
                hits,
                sources: Vec::new(),
                incomplete,
                path_count: None,
            })
        }
        Prepared::Glob(pattern) if job.target == Target::File => {
            let matched = pattern.matches_path(glob_output::basename_posix(&relative_prefix))
                && job
                    .filter
                    .as_ref()
                    .is_none_or(|filter| filter.matches_path(&relative_prefix));
            let hits = if matched && !job.count_only {
                vec![SearchHit::new(relative_prefix.clone(), None, None)]
            } else {
                Vec::new()
            };
            Ok(Collected {
                hits,
                sources: Vec::new(),
                incomplete: false,
                path_count: job.count_only.then_some(usize::from(matched)),
            })
        }
        Prepared::Glob(pattern) => {
            let root = WorkspaceRoot::new(absolute).map_err(|_| WorkspaceFileError::Failed)?;
            let discovered = discovery
                .files(&root, &options, &job.cancel)
                .await
                .map_err(map_discovery)?;
            let mut incomplete = discovered.incomplete() || discovered.skipped_overlong > 0;
            let mut hits = Vec::new();
            let mut counted = 0usize;
            for candidate in &discovered.paths {
                let path = candidate.as_str();
                if !pattern.matches_path(path) || job.filter.as_ref().is_some_and(|filter| !filter.matches_path(path)) {
                    continue;
                }
                if job.count_only {
                    counted += 1;
                    continue;
                }
                if hits.len() >= job.limits.collected_matches {
                    incomplete = true;
                    break;
                }
                let full = join_relative(&relative_prefix, path);
                if full.len() > job.limits.path_bytes {
                    incomplete = true;
                    continue;
                }
                hits.push(SearchHit::new(full, None, None));
            }
            Ok(Collected {
                hits,
                sources: Vec::new(),
                incomplete,
                path_count: job.count_only.then_some(counted),
            })
        }
        Prepared::Grep(query) => {
            let access = HeldAccess {
                access: job.access,
                root_path: job.root_path.clone(),
                judge: job.judge,
            };
            let search = GrepSearch::new(discovery).with_file_access(&access);
            let found = match job.target {
                Target::Directory => {
                    search
                        .directory_matches_with_budget(&workspace, &absolute, query, &options, &job.cancel, budget)
                        .await
                }
                Target::File => {
                    search
                        .file_matches_with_budget(&workspace, &absolute, query, &job.cancel, budget)
                        .await
                }
            }
            .map_err(map_grep)?;
            Ok(grep_hits(&workspace, &found, &job.limits))
        }
    }
}

fn grep_hits(workspace: &WorkspaceRoot, found: &GrepMatches, limits: &WorkspaceSearchLimits) -> Collected {
    let mut incomplete = found.truncated.is_some()
        || found.candidates.incomplete()
        || found.candidates.skipped_overlong > 0
        || found.read_coverage.unreadable_files() > 0
        || found.content_coverage.incomplete();
    let mut hits = Vec::new();
    let mut sources = Vec::new();
    for hit in &found.matches {
        if hits.len() >= limits.collected_matches {
            incomplete = true;
            break;
        }
        let Some(path) = workspace.relativize(&hit.path).to_str() else {
            incomplete = true;
            continue;
        };
        if path.len() > limits.path_bytes {
            incomplete = true;
            continue;
        }
        let Ok(line) = u32::try_from(hit.line.get()) else {
            incomplete = true;
            continue;
        };
        hits.push(SearchHit::new(
            path.to_owned(),
            Some(line),
            Some(clip(&hit.text, limits.excerpt_bytes)),
        ));
        sources.push(hit.clone());
    }
    Collected {
        hits,
        sources,
        incomplete,
        path_count: None,
    }
}

fn clip(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_owned();
    }
    let kept = backward_boundary(text, limit.saturating_sub(ELLIPSIS.len()));
    format!("{}{ELLIPSIS}", &text[..kept])
}

fn components_path(root: &Path, components: &[String]) -> PathBuf {
    components.iter().fold(root.to_path_buf(), |path, name| path.join(name))
}

fn join_relative(prefix: &str, path: &str) -> String {
    if prefix.is_empty() {
        path.to_owned()
    } else {
        format!("{prefix}/{path}")
    }
}

fn map_discovery(error: DiscoveryError) -> WorkspaceSearchError {
    match error {
        DiscoveryError::Cancelled => WorkspaceSearchError::Cancelled,
        DiscoveryError::Fs(error) => map_fs(error).into(),
        DiscoveryError::ResourceLimit(_) => WorkspaceFileError::LimitExceeded.into(),
        DiscoveryError::Incomplete(_) => WorkspaceFileError::Failed.into(),
    }
}

fn map_grep(error: GrepError) -> WorkspaceSearchError {
    match error {
        GrepError::Cancelled => WorkspaceSearchError::Cancelled,
        GrepError::SearchRoot(_) => WorkspaceFileError::NotFound.into(),
        GrepError::Fs(error) => map_fs(error).into(),
        GrepError::ResourceLimit(_) => WorkspaceFileError::LimitExceeded.into(),
        GrepError::ReadDenied => WorkspaceFileError::PermissionDenied.into(),
        GrepError::Incomplete(_) | GrepError::ReadPolicy => WorkspaceFileError::Failed.into(),
    }
}

fn fingerprint(input: &SearchInput, root: &str, mode: OutputMode, context_lines: usize) -> String {
    let mut hasher = Sha256::new();
    let mut field = |value: &str| {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    };
    field(&input.workspace_id);
    field(root);
    match &input.query {
        SearchQuery::Glob(pattern) => {
            field("glob");
            field(pattern);
        }
        SearchQuery::Grep(pattern) => {
            field("grep");
            field(&pattern.text);
            field(if pattern.regular_expression {
                "regular-expression"
            } else {
                "literal"
            });
            field(if pattern.case_insensitive {
                "insensitive"
            } else {
                "sensitive"
            });
        }
        SearchQuery::Semantic(text) => {
            field("semantic");
            field(text);
        }
        SearchQuery::Candidates => field("candidates"),
    }
    field(input.glob_filter.as_deref().unwrap_or(""));
    field(match mode {
        OutputMode::Matches => "matches",
        OutputMode::FilesWithMatches => "files-with-matches",
        OutputMode::Count => "count",
    });
    field(&context_lines.to_string());
    trogonai_harness_types::hex::encode(&hasher.finalize()[..16])
}

fn hit_digest(hit: &SearchHit) -> String {
    let mut hasher = Sha256::new();
    hasher.update((hit.path.len() as u64).to_le_bytes());
    hasher.update(hit.path.as_bytes());
    hasher.update(hit.line.unwrap_or(0).to_le_bytes());
    trogonai_harness_types::hex::encode(&hasher.finalize()[..8])
}

fn mint_cursor(fingerprint: &str, consumed: usize, last: &SearchHit) -> String {
    format!("{CURSOR_TAG}.{consumed}.{fingerprint}.{}", hit_digest(last))
}

fn read_cursor(cursor: Option<&str>, fingerprint: &str, hits: &[SearchHit]) -> Result<usize, WorkspaceSearchError> {
    let Some(cursor) = cursor else {
        return Ok(0);
    };
    let mut parts = cursor.split('.');
    let (Some(CURSOR_TAG), Some(offset), Some(bound), Some(digest), None) =
        (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(WorkspaceSearchError::InvalidCursor);
    };
    let offset: usize = offset.parse().map_err(|_| WorkspaceSearchError::InvalidCursor)?;
    if bound != fingerprint || offset == 0 || offset > hits.len() {
        return Err(WorkspaceSearchError::InvalidCursor);
    }
    if hit_digest(&hits[offset - 1]) != digest {
        return Err(WorkspaceSearchError::InvalidCursor);
    }
    Ok(offset)
}

fn page(
    collected: &Collected,
    fingerprint: &str,
    start: usize,
    max_entries: usize,
    max_bytes: usize,
) -> Result<SearchPageResult, WorkspaceSearchError> {
    let mut hits: Vec<SearchHit> = Vec::new();
    let mut used = 0usize;
    let mut incomplete = collected.incomplete;
    for hit in &collected.hits[start..] {
        if hits.len() >= max_entries {
            break;
        }
        let cost = hit.payload_bytes();
        if used + cost > max_bytes {
            if !hits.is_empty() {
                break;
            }
            let fixed = hit.path.len() + HIT_OVERHEAD_BYTES;
            let Some(room) = max_bytes.checked_sub(fixed) else {
                return Err(WorkspaceFileError::LimitExceeded.into());
            };
            let mut shrunk = SearchHit::new(
                hit.path.clone(),
                hit.line,
                hit.excerpt.as_deref().map(|text| clip(text, room)),
            );
            shrunk.context_before.clear();
            hits.push(shrunk);
            incomplete = true;
            break;
        }
        used += cost;
        hits.push(hit.clone());
    }
    let consumed = start + hits.len();
    let next = (consumed > start && consumed < collected.hits.len())
        .then(|| mint_cursor(fingerprint, consumed, &collected.hits[consumed - 1]));
    Ok(SearchPageResult {
        truncated: next.is_some() || incomplete,
        incomplete,
        window: ResultWindow {
            start: count_to_u32(start),
            total: count_to_u32(collected.hits.len()),
        },
        counts: None,
        hits,
        next,
    })
}

/// Opens search candidates through the admitted root, never through a path.
///
/// Each file opened is then judged by the core's gate, when the call lent one,
/// on the held handle's own path and identity: the gate allowed the root, and a
/// rule may still deny a file below it. A denied file is left out and the
/// search reported incomplete, as natively.
struct HeldAccess {
    access: Access,
    root_path: PathBuf,
    judge: Option<SearchReadJudge>,
}

#[async_trait]
impl SearchFileAccess for HeldAccess {
    async fn open_file(&self, path: &Path, cancel: &CancelToken) -> Result<SearchFileRead, SearchReadError> {
        let opened = self.open_held(path, cancel).await?;
        let (Some(judge), SearchFileRead::Opened(file)) = (&self.judge, &opened) else {
            return Ok(opened);
        };
        let target = ResolvedReadTarget {
            canonical_path: file.path_evidence().await.map_err(|_| SearchReadError::Denied)?,
            identity: file.state().await?.identity,
        };
        if !judge.permits(target).await {
            return Err(SearchReadError::Denied);
        }
        if cancel.is_cancelled() {
            return Err(SearchReadError::Cancelled);
        }
        Ok(opened)
    }
}

impl HeldAccess {
    async fn open_held(&self, path: &Path, cancel: &CancelToken) -> Result<SearchFileRead, SearchReadError> {
        if cancel.is_cancelled() {
            return Err(SearchReadError::Cancelled);
        }
        let root = match &self.access {
            Access::Root(root) => root,
            // The held file is the only thing this search can read.
            Access::File { path: held, file } => {
                return Ok(if path == held {
                    SearchFileRead::Opened(Arc::clone(file))
                } else {
                    SearchFileRead::OutsideSearchRoots
                });
            }
        };
        let Ok(relative) = path.strip_prefix(&self.root_path) else {
            return Ok(SearchFileRead::OutsideSearchRoots);
        };
        let mut names = Vec::new();
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Ok(SearchFileRead::OutsideSearchRoots);
            };
            let Some(name) = name.to_str() else {
                return Ok(SearchFileRead::OutsideSearchRoots);
            };
            names.push(name);
        }
        let Some((file, parents)) = names.split_last() else {
            return Ok(SearchFileRead::OutsideSearchRoots);
        };
        let acquisition = async {
            let mut directory = root.duplicate().await?;
            for name in parents {
                directory = match directory.open_child(name).await {
                    Ok(Child::Directory(next)) => next,
                    Ok(Child::SymLink) | Err(FsError::WrongKind(_)) => {
                        return Ok(SearchFileRead::OutsideSearchRoots);
                    }
                    Err(error) => return Err(SearchReadError::Host(error)),
                };
            }
            match directory
                .open_read_only_regular(Path::new(file), FinalSymlinkPolicy::NoFollow)
                .await
            {
                Ok(opened) => Ok(SearchFileRead::Opened(Arc::from(opened))),
                Err(FsError::WrongKind(_)) => Ok(SearchFileRead::OutsideSearchRoots),
                Err(error) => Err(SearchReadError::Host(error)),
            }
        };
        let mut acquisition = std::pin::pin!(acquisition);
        let mut cancelled = std::pin::pin!(cancel.cancelled());
        std::future::poll_fn(|cx| {
            if cancelled.as_mut().poll(cx).is_ready() {
                return std::task::Poll::Ready(Err(SearchReadError::Cancelled));
            }
            let result = acquisition.as_mut().poll(cx);
            if cancel.is_cancelled() {
                return std::task::Poll::Ready(Err(SearchReadError::Cancelled));
            }
            result
        })
        .await
    }
}

fn error_into_wit(error: WorkspaceSearchError) -> wit_types::WorkspaceError {
    match error {
        WorkspaceSearchError::Unsupported => wit_types::WorkspaceError::Unsupported,
        WorkspaceSearchError::InvalidCursor => wit_types::WorkspaceError::InvalidCursor,
        WorkspaceSearchError::Cancelled => wit_types::WorkspaceError::Cancelled,
        WorkspaceSearchError::File(error) => error_to_wit(error),
    }
}

fn input_from_wit(request: wit_search::SearchRequest) -> SearchInput {
    let query = match request.query {
        wit_search::Query::Glob(pattern) => SearchQuery::Glob(pattern),
        wit_search::Query::Grep(pattern) => SearchQuery::Grep(GrepPattern {
            text: pattern.text,
            regular_expression: matches!(pattern.syntax, wit_search::PatternSyntax::RegularExpression),
            case_insensitive: matches!(pattern.case, wit_search::CaseSensitivity::Insensitive),
        }),
        wit_search::Query::Semantic(text) => SearchQuery::Semantic(text),
        wit_search::Query::Candidates => SearchQuery::Candidates,
    };
    SearchInput {
        workspace_id: request.root.workspace_id,
        relative_path: request.root.relative_path,
        query,
        glob_filter: request.glob_filter,
        max_result_bytes: request.max_result_bytes,
        cursor: request.page.cursor,
        max_entries: request.page.max_entries,
        grep: request
            .grep_options
            .map_or_else(GrepOptions::default, |options| GrepOptions {
                mode: match options.mode {
                    wit_search::OutputMode::Matches => OutputMode::Matches,
                    wit_search::OutputMode::FilesWithMatches => OutputMode::FilesWithMatches,
                    wit_search::OutputMode::Count => OutputMode::Count,
                },
                context_lines: options.context_lines,
                offset: options.offset,
            }),
    }
}

fn context_to_wit(lines: Vec<ContextLine>) -> Vec<wit_search::ContextLine> {
    lines
        .into_iter()
        .map(|line| wit_search::ContextLine {
            line: line.line,
            text: line.text,
        })
        .collect()
}

fn page_to_wit(workspace_id: String, page: SearchPageResult) -> wit_search::SearchPage {
    wit_search::SearchPage {
        matches: page
            .hits
            .into_iter()
            .map(|hit| wit_search::Match {
                path: wit_types::WorkspacePath {
                    workspace_id: workspace_id.clone(),
                    relative_path: hit.path,
                },
                line: hit.line,
                excerpt: hit.excerpt,
                score: None,
                context_before: context_to_wit(hit.context_before),
                context_after: context_to_wit(hit.context_after),
            })
            .collect(),
        next: page.next,
        truncated: page.truncated,
        incomplete: page.incomplete,
        window: wit_search::ResultWindow {
            start: page.window.start,
            total: page.window.total,
        },
        counts: page.counts.map(|counts| wit_search::MatchCounts {
            matching_lines: counts.matching_lines,
            matching_files: counts.matching_files,
        }),
    }
}

impl wit_search::Host for WorkspaceFiles {
    fn target(&mut self) -> Option<wit_search::SearchTarget> {
        self.search_target().cloned().map(|target| wit_search::SearchTarget {
            root: wit_types::WorkspacePath {
                workspace_id: target.workspace_id,
                relative_path: target.relative_path,
            },
            shown: target.shown,
        })
    }
}

impl<T: Send> wit_search::HostWithStore<T> for WorkspaceFileData {
    fn search(
        accessor: &Accessor<T, Self>,
        request: wit_search::SearchRequest,
    ) -> impl Future<Output = Result<wit_search::SearchPage, wit_types::WorkspaceError>> + Send {
        let workspace_id = request.root.workspace_id.clone();
        let prepared = with_files(accessor, |files| files.prepare_search(input_from_wit(request)));
        async move {
            let prepared = prepared.map_err(error_into_wit)?;
            prepared
                .run()
                .await
                .map(|page| page_to_wit(workspace_id, page))
                .map_err(error_into_wit)
        }
    }
}

#[cfg(test)]
mod tests;
