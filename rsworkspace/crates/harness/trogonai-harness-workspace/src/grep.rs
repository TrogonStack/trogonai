//! Finding a literal string in the files a workspace holds.
//!
//! Match retention and content acquisition are bounded independently. A result
//! carries content omissions so a finite scan cannot masquerade as an exact
//! answer. Files that exceed the trusted content policy contribute no partial
//! matches or counts.
//!
//! Only regular files are read. A pipe or a device found by a walk is skipped,
//! because reading one waits for a writer that may never come.
//!
//! Running out of open files is not an unreadable file: the files after it
//! were never tried, so a search that meets it fails with
//! [`FsError::OutOfDescriptors`] instead of answering from what it had read.
//!
//! Nothing that is not text reaches a match. A file whose bytes are not
//! model-safe is skipped whole, even when the matching line itself reads
//! cleanly, because the bytes around it are what would arrive in the reply.

use std::borrow::Cow;
use std::future::{Future, poll_fn};
use std::num::NonZeroUsize;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::task::Poll;

use trogonai_harness_host::FileReadLimit;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::fs::FsError;
use trogonai_harness_text::ascii::contains_ignore_case;
use trogonai_harness_text::boundary::{backward_boundary, forward_boundary};

use crate::discovery::{
    DEFAULT_CANDIDATE_CAP, Discovered, DiscoveryError, DiscoveryOptions, FileDiscovery, TrackedFiles,
};
use crate::glob::PathGlob;
use crate::root::{WorkspaceRoot, WorkspaceRootError};
use crate::{SearchContentBudget, SearchContentCoverage, SearchContentError, SearchContentGap, SearchContentLimits};

mod constants;
pub use constants::{COLLECTION_CAP, OUTPUT_CAP, REGEX_SIZE_LIMIT_BYTES, SCAN_WINDOW_BYTES};

/// Which line of a file a match is on.
///
/// A line number counts from one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct LineNumber(NonZeroUsize);

impl LineNumber {
    /// The first line of a file.
    #[must_use]
    pub const fn first() -> Self {
        Self(NonZeroUsize::MIN)
    }

    /// The line after this one.
    #[must_use]
    pub fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// The line a number names, when it names one.
    #[must_use]
    pub fn new(number: usize) -> Option<Self> {
        NonZeroUsize::new(number).map(Self)
    }

    /// The number, counted from one.
    #[must_use]
    pub fn get(self) -> usize {
        self.0.get()
    }
}

/// A matching line.
#[derive(Clone)]
pub struct Match {
    /// The file the line is in.
    pub path: Arc<Path>,
    /// Which line it is.
    pub line: LineNumber,
    /// The line itself, without its terminator, cut back to a character
    /// boundary at [`SCAN_WINDOW_BYTES`] when it is longer.
    pub text: String,
    source: Option<Arc<dyn trogonai_harness_host::OpenedRegularFile>>,
}

impl Match {
    /// The authorized scan resource, retained for bounded context rereads
    /// when the query asked for it with [`GrepQuery::keeping_sources`].
    pub fn source(&self) -> Option<&dyn trogonai_harness_host::OpenedRegularFile> {
        self.source.as_deref()
    }
}

impl std::fmt::Debug for Match {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Match")
            .field("path", &self.path)
            .field("line", &self.line)
            .field("text", &self.text)
            .finish_non_exhaustive()
    }
}
impl PartialEq for Match {
    fn eq(&self, other: &Self) -> bool {
        self.path == other.path && self.line == other.line && self.text == other.text
    }
}
impl Eq for Match {}

/// Why a search stopped before it ran out of files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TruncatedReason {
    /// The collection cap was reached.
    CollectionCap,
}

/// What the search had to choose from.
///
/// They are one fact about the listing that fed the search, and a caller reporting "the project
/// is larger than this answer" needs all four together or none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CandidateSummary {
    /// How many files were searched.
    pub count: usize,
    /// The cap the listing was under.
    pub cap: usize,
    /// Why any part of the candidate set remains unknown.
    pub coverage: crate::DiscoveryCoverage,
    /// How many paths were too long for the listing to keep.
    pub skipped_overlong: usize,
}

impl Default for CandidateSummary {
    fn default() -> Self {
        Self {
            count: 0,
            cap: DEFAULT_CANDIDATE_CAP,
            coverage: crate::DiscoveryCoverage::default(),
            skipped_overlong: 0,
        }
    }
}

impl CandidateSummary {
    /// Whether any participating discovery omitted unknown candidates.
    #[must_use]
    pub fn incomplete(self) -> bool {
        self.coverage.incomplete()
    }

    /// Folds in what a listing reported.
    fn add(&mut self, discovered: &Discovered) {
        self.count += discovered.paths.len();
        self.cap = discovered.candidate_cap;
        self.coverage.merge(discovered.coverage);
        self.skipped_overlong += discovered.skipped_overlong;
    }
}

/// Host failures among the candidate files a search attempted to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GrepCoverage {
    /// No attempted file failed a filesystem operation.
    #[default]
    Complete,
    /// Files could not be read, so their possible matches are unknown.
    Incomplete {
        /// How many candidate files failed a filesystem operation.
        unreadable_files: NonZeroUsize,
    },
}

impl GrepCoverage {
    /// How many attempted files could not be read.
    #[must_use]
    pub const fn unreadable_files(self) -> usize {
        match self {
            Self::Complete => 0,
            Self::Incomplete { unreadable_files } => unreadable_files.get(),
        }
    }

    fn record_unreadable(&mut self) {
        *self = Self::Incomplete {
            unreadable_files: match *self {
                Self::Complete => NonZeroUsize::MIN,
                Self::Incomplete { unreadable_files } => unreadable_files.saturating_add(1),
            },
        };
    }
}

/// What a search found.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GrepMatches {
    /// The matching lines, in the order they were found.
    pub matches: Vec<Match>,
    /// Why collection stopped, when it stopped early.
    pub truncated: Option<TruncatedReason>,
    /// What was searched to find them.
    pub candidates: CandidateSummary,
    /// Host failures among the files actually attempted, separate from listing limits.
    pub read_coverage: GrepCoverage,
    /// Content omitted under the trusted acquisition policy.
    pub content_coverage: SearchContentCoverage,
}

/// How much a search found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GrepCounts {
    /// How many lines matched.
    pub matching_lines: usize,
    /// How many files held at least one of them.
    pub matching_files: usize,
    /// What was searched.
    pub candidates: CandidateSummary,
    /// Host failures among the files actually attempted, separate from listing limits.
    pub read_coverage: GrepCoverage,
    /// Content omitted under the trusted acquisition policy.
    pub content_coverage: SearchContentCoverage,
}

/// What to look for.
///
/// They are one question.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrepQuery {
    needle: String,
    case_insensitive: bool,
    regex: Option<LineRegex>,
    include: Option<PathGlob>,
    /// Whether each match keeps its file open for a context reread.
    keep_sources: bool,
}

/// A compiled regular expression matched against one line at a time.
#[derive(Debug, Clone)]
struct LineRegex {
    compiled: regex::Regex,
}

impl PartialEq for LineRegex {
    fn eq(&self, other: &Self) -> bool {
        self.compiled.as_str() == other.compiled.as_str()
    }
}
impl Eq for LineRegex {}

impl GrepQuery {
    /// A literal search. The needle is matched as bytes, never as a pattern.
    #[must_use]
    pub fn new(needle: impl Into<String>) -> Self {
        Self {
            needle: needle.into(),
            case_insensitive: false,
            regex: None,
            include: None,
            keep_sources: false,
        }
    }

    /// A regular-expression search. Each line is matched on its own, so a
    /// pattern never spans a newline, and a line longer than
    /// [`SCAN_WINDOW_BYTES`] is matched a window at a time.
    ///
    /// # Errors
    ///
    /// Returns the compile error when the pattern is not valid or builds a
    /// program larger than [`REGEX_SIZE_LIMIT_BYTES`].
    pub fn regex(pattern: &str, case_insensitive: bool) -> Result<Self, regex::Error> {
        let compiled = regex::RegexBuilder::new(pattern)
            .case_insensitive(case_insensitive)
            .size_limit(REGEX_SIZE_LIMIT_BYTES)
            .dfa_size_limit(REGEX_SIZE_LIMIT_BYTES)
            .build()?;
        Ok(Self {
            needle: pattern.to_owned(),
            case_insensitive,
            regex: Some(LineRegex { compiled }),
            include: None,
            keep_sources: false,
        })
    }

    /// Matches without regard to case.
    #[must_use]
    pub fn ignoring_case(mut self) -> Self {
        self.case_insensitive = true;
        self
    }

    /// Keeps each matched file open on its matches, so context around them
    /// can be reread from the same authorized file.
    ///
    /// Off by default: a kept file is an open descriptor per matching file for
    /// as long as the matches live, and a search over a large tree would hold
    /// hundreds of them for nothing when no context is wanted (#2561).
    #[must_use]
    pub fn keeping_sources(mut self) -> Self {
        self.keep_sources = true;
        self
    }

    /// Whether matched files stay open on their matches
    /// ([`Self::keeping_sources`]).
    #[must_use]
    pub fn keeps_sources(&self) -> bool {
        self.keep_sources
    }

    /// Searches only the files whose path the pattern matches.
    #[must_use]
    pub fn within(mut self, include: PathGlob) -> Self {
        self.include = Some(include);
        self
    }

    /// The literal being searched for.
    #[must_use]
    pub fn needle(&self) -> &str {
        &self.needle
    }

    /// The pattern narrowing the search, when there is one.
    #[must_use]
    pub fn include(&self) -> Option<&PathGlob> {
        self.include.as_ref()
    }

    /// Whether a line matches.
    #[must_use]
    pub fn matches_line(&self, line: &str) -> bool {
        if let Some(regex) = &self.regex {
            return regex.compiled.is_match(line);
        }
        if self.case_insensitive {
            contains_ignore_case(line, &self.needle)
        } else {
            line.contains(&self.needle)
        }
    }

    /// Whether a relative path is one the search covers.
    fn covers_path(&self, path: &str) -> bool {
        self.include.as_ref().is_none_or(|include| include.matches_path(path))
    }

    /// Whether a file named outright is one the search covers.
    ///
    /// The pattern reads the file's place in the workspace, as it would have
    /// had a walk found the file, so `src/*.rs` covers `src/main.rs` named on
    /// its own as well as found below `src`.
    fn covers_file_root(&self, workspace: &WorkspaceRoot, path: &Path) -> bool {
        let Some(include) = &self.include else {
            return true;
        };
        workspace
            .relativize(path)
            .to_str()
            .is_some_and(|relative| include.matches_path(relative))
    }

    /// How much of a line split across reads has to be kept to find a needle
    /// that straddles the split.
    fn carry_bytes(&self) -> usize {
        if self.regex.is_some() {
            return 0;
        }
        self.needle.len().saturating_sub(1)
    }
}

/// A search that could not finish.
#[derive(Debug, thiserror::Error)]
pub enum GrepError {
    /// The caller asked the search to stop.
    #[error("the search was cancelled")]
    Cancelled,
    /// The directory to search is not one a listing can be rooted at.
    #[error(transparent)]
    SearchRoot(#[from] WorkspaceRootError),
    /// The host refused a question the search had to ask.
    #[error(transparent)]
    Fs(#[from] FsError),
    /// Repository acquisition or decoding exhausted its trusted allowance.
    #[error(transparent)]
    ResourceLimit(crate::RepositoryLimitError),
    /// The caller requires complete discovery coverage.
    #[error("workspace discovery coverage is incomplete")]
    Incomplete(crate::DiscoveryCoverage),
    /// The host cannot authorize descriptor-derived search targets.
    #[error("held search read authorization is unavailable")]
    ReadPolicy,
    /// The held target was denied without exposing its bytes.
    #[error("the search target is not authorized")]
    ReadDenied,
}

impl From<DiscoveryError> for GrepError {
    fn from(error: DiscoveryError) -> Self {
        match error {
            DiscoveryError::Cancelled => Self::Cancelled,
            DiscoveryError::Fs(inner) => Self::Fs(inner),
            DiscoveryError::ResourceLimit(limit) => Self::ResourceLimit(limit),
            DiscoveryError::Incomplete(coverage) => Self::Incomplete(coverage),
        }
    }
}

/// Searching the files a workspace holds.
pub struct GrepSearch<'read> {
    access: Option<&'read dyn trogonai_harness_host::SearchFileAccess>,
    discovery: FileDiscovery,
    content_limits: SearchContentLimits,
}

impl<'read> GrepSearch<'read> {
    /// A search over the files a discovery can list.
    #[must_use]
    pub fn new(discovery: FileDiscovery) -> Self {
        Self {
            discovery,
            access: None,
            content_limits: SearchContentLimits::default(),
        }
    }

    /// Requires every production content read to use the admitted held-file policy.
    #[must_use]
    pub fn with_file_access(mut self, access: &'read dyn trogonai_harness_host::SearchFileAccess) -> Self {
        self.access = Some(access);
        self
    }

    /// Selects a trusted content policy for newly started searches.
    #[must_use]
    pub const fn with_content_limits(mut self, limits: SearchContentLimits) -> Self {
        self.content_limits = limits;
        self
    }

    /// Every matching line below a directory.
    ///
    /// # Errors
    ///
    /// Returns [`GrepError::Cancelled`] when the token is set,
    /// [`GrepError::SearchRoot`] when the directory is not one a listing can be
    /// rooted at, and the two a listing itself can fail with.
    pub async fn directory_matches(
        &self,
        workspace: &WorkspaceRoot,
        search_root: &Path,
        query: &GrepQuery,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
    ) -> Result<GrepMatches, GrepError> {
        let mut budget = SearchContentBudget::new(self.content_limits);
        self.directory_matches_with_budget(workspace, search_root, query, options, cancel, &mut budget)
            .await
    }

    /// Searches with the ledger shared by this operation and its annotations.
    ///
    /// # Errors
    ///
    /// The same as [`GrepSearch::directory_matches`].
    pub async fn directory_matches_with_budget(
        &self,
        workspace: &WorkspaceRoot,
        search_root: &Path,
        query: &GrepQuery,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
        budget: &mut SearchContentBudget,
    ) -> Result<GrepMatches, GrepError> {
        let root = WorkspaceRoot::new(search_root)?;
        let mut found = GrepMatches {
            candidates: CandidateSummary {
                cap: options.candidate_cap(),
                ..CandidateSummary::default()
            },
            ..GrepMatches::default()
        };

        let discovered = self.discovery.files(&root, &everything(options), cancel).await?;
        found.candidates.add(&discovered);
        found.truncated = self
            .scan_candidates(
                workspace,
                &root,
                &discovered,
                &mut ContentScan { query, cancel, budget },
                &mut found,
            )
            .await?;
        Ok(found)
    }

    /// How much a search below a directory finds.
    ///
    /// # Errors
    ///
    /// The same as [`GrepSearch::directory_matches`].
    pub async fn directory_counts(
        &self,
        workspace: &WorkspaceRoot,
        search_root: &Path,
        query: &GrepQuery,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
    ) -> Result<GrepCounts, GrepError> {
        let mut budget = SearchContentBudget::new(self.content_limits);
        self.directory_counts_with_budget(workspace, search_root, query, options, cancel, &mut budget)
            .await
    }

    /// Searches with the ledger shared by this operation and its annotations.
    ///
    /// # Errors
    ///
    /// The same as [`GrepSearch::directory_counts`].
    pub async fn directory_counts_with_budget(
        &self,
        workspace: &WorkspaceRoot,
        search_root: &Path,
        query: &GrepQuery,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
        budget: &mut SearchContentBudget,
    ) -> Result<GrepCounts, GrepError> {
        let root = WorkspaceRoot::new(search_root)?;
        let mut counts = GrepCounts {
            candidates: CandidateSummary {
                cap: options.candidate_cap(),
                ..CandidateSummary::default()
            },
            ..GrepCounts::default()
        };

        let discovered = self.discovery.files(&root, &everything(options), cancel).await?;
        counts.candidates.add(&discovered);
        self.count_candidates(
            workspace,
            &root,
            &discovered,
            &mut ContentScan { query, cancel, budget },
            &mut counts,
        )
        .await?;
        Ok(counts)
    }

    /// Every matching line of one file.
    ///
    /// The workspace decides only whether the include pattern covers the file.
    /// The caller named this file, and whoever resolved that name is the one
    /// that decided the file may be read.
    ///
    /// # Errors
    ///
    /// Returns [`GrepError::Cancelled`] when the token is set, or
    /// [`GrepError::Fs`] when the named file could not be read.
    pub async fn file_matches(
        &self,
        workspace: &WorkspaceRoot,
        path: &Path,
        query: &GrepQuery,
        cancel: &CancelToken,
    ) -> Result<GrepMatches, GrepError> {
        let mut budget = SearchContentBudget::new(self.content_limits);
        self.file_matches_with_budget(workspace, path, query, cancel, &mut budget)
            .await
    }

    /// Searches with the ledger shared by this operation and its annotations.
    ///
    /// # Errors
    ///
    /// The same as [`GrepSearch::file_matches`].
    pub async fn file_matches_with_budget(
        &self,
        workspace: &WorkspaceRoot,
        path: &Path,
        query: &GrepQuery,
        cancel: &CancelToken,
        budget: &mut SearchContentBudget,
    ) -> Result<GrepMatches, GrepError> {
        self.check_cancelled(cancel)?;
        let mut found = GrepMatches::default();
        if !query.covers_file_root(workspace, path) {
            return Ok(found);
        }
        found.candidates.count = 1;

        let read = self.followed(path).await?;
        found.truncated = self
            .collect_file(
                &Arc::from(path),
                &read,
                &mut ContentScan { query, cancel, budget },
                &mut found.matches,
                &mut found.content_coverage,
            )
            .await?;
        Ok(found)
    }

    /// How many lines of one file match.
    ///
    /// # Errors
    ///
    /// Returns [`GrepError::Cancelled`] when the token is set, or
    /// [`GrepError::Fs`] when the named file could not be read.
    pub async fn file_counts(
        &self,
        workspace: &WorkspaceRoot,
        path: &Path,
        query: &GrepQuery,
        cancel: &CancelToken,
    ) -> Result<GrepCounts, GrepError> {
        let mut budget = SearchContentBudget::new(self.content_limits);
        self.file_counts_with_budget(workspace, path, query, cancel, &mut budget)
            .await
    }

    /// Searches with the ledger shared by this operation and its annotations.
    ///
    /// # Errors
    ///
    /// The same as [`GrepSearch::file_counts`].
    pub async fn file_counts_with_budget(
        &self,
        workspace: &WorkspaceRoot,
        path: &Path,
        query: &GrepQuery,
        cancel: &CancelToken,
        budget: &mut SearchContentBudget,
    ) -> Result<GrepCounts, GrepError> {
        self.check_cancelled(cancel)?;
        let mut counts = GrepCounts::default();
        if !query.covers_file_root(workspace, path) {
            return Ok(counts);
        }
        counts.candidates.count = 1;

        let read = self.followed(path).await?;
        if let Some(matching_lines) = self
            .count_file(
                &read,
                &mut ContentScan { query, cancel, budget },
                &mut counts.content_coverage,
            )
            .await?
        {
            counts.matching_lines = matching_lines;
            counts.matching_files = usize::from(matching_lines > 0);
        }
        Ok(counts)
    }

    /// Searches every candidate a listing turned up.
    async fn scan_candidates(
        &self,
        workspace: &WorkspaceRoot,
        root: &WorkspaceRoot,
        discovered: &Discovered,
        scan: &mut ContentScan<'_>,
        found: &mut GrepMatches,
    ) -> Result<Option<TruncatedReason>, GrepError> {
        for relative in &discovered.paths {
            self.check_cancelled(scan.cancel)?;
            if !scan.query.covers_path(relative.as_str()) {
                continue;
            }
            let absolute = root.join(relative);
            let candidate = match self.candidate_file(workspace, &absolute).await {
                Ok(Some(candidate)) => candidate,
                Ok(None) => continue,
                Err(error @ FsError::OutOfDescriptors(_)) => return Err(GrepError::Fs(error)),
                Err(_) => {
                    found.read_coverage.record_unreadable();
                    continue;
                }
            };
            match self
                .collect_file(
                    &candidate.display,
                    &candidate.read,
                    scan,
                    &mut found.matches,
                    &mut found.content_coverage,
                )
                .await
            {
                Ok(Some(reason)) => return Ok(Some(reason)),
                Ok(None) => {}
                Err(GrepError::Cancelled) => return Err(GrepError::Cancelled),
                Err(GrepError::ReadPolicy) => return Err(GrepError::ReadPolicy),
                Err(error @ GrepError::Fs(FsError::OutOfDescriptors(_))) => return Err(error),
                Err(GrepError::ReadDenied) => found.content_coverage.record(SearchContentGap::Unauthorized),
                Err(_) => found.read_coverage.record_unreadable(),
            }
        }
        Ok(None)
    }

    /// Counts matches in every candidate a listing turned up.
    async fn count_candidates(
        &self,
        workspace: &WorkspaceRoot,
        root: &WorkspaceRoot,
        discovered: &Discovered,
        scan: &mut ContentScan<'_>,
        counts: &mut GrepCounts,
    ) -> Result<(), GrepError> {
        for relative in &discovered.paths {
            self.check_cancelled(scan.cancel)?;
            if !scan.query.covers_path(relative.as_str()) {
                continue;
            }
            let absolute = root.join(relative);
            let candidate = match self.candidate_file(workspace, &absolute).await {
                Ok(Some(candidate)) => candidate,
                Ok(None) => continue,
                Err(error @ FsError::OutOfDescriptors(_)) => return Err(GrepError::Fs(error)),
                Err(_) => {
                    counts.read_coverage.record_unreadable();
                    continue;
                }
            };
            let matching_lines = match self
                .count_file(&candidate.read, scan, &mut counts.content_coverage)
                .await
            {
                Ok(Some(matching_lines)) => matching_lines,
                Ok(None) => continue,
                Err(GrepError::Cancelled) => return Err(GrepError::Cancelled),
                Err(GrepError::ReadPolicy) => return Err(GrepError::ReadPolicy),
                Err(error @ GrepError::Fs(FsError::OutOfDescriptors(_))) => return Err(error),
                Err(GrepError::ReadDenied) => {
                    counts.content_coverage.record(SearchContentGap::Unauthorized);
                    continue;
                }
                Err(_) => {
                    counts.read_coverage.record_unreadable();
                    continue;
                }
            };
            if matching_lines == 0 {
                continue;
            }
            counts.matching_files += 1;
            counts.matching_lines += matching_lines;
        }
        Ok(())
    }

    /// What a candidate is called and where its bytes come from.
    ///
    /// A link is followed to decide what to read, and refused when what it
    /// points at is outside the workspace. Nobody asked for that file: it turned
    /// up because a walk found a name pointing at it, and a search reporting it
    /// would be reading outside the workspace on its own initiative.
    async fn candidate_file(
        &self,
        workspace: &WorkspaceRoot,
        absolute: &Path,
    ) -> Result<Option<CandidateFile>, FsError> {
        let files = self.discovery.file_system();
        if self.access.is_some() {
            return Ok(Some(CandidateFile {
                display: Arc::from(absolute),
                read: absolute.to_path_buf(),
            }));
        }
        let read = if files.read_link(absolute).await?.is_some() {
            let target = files.canonicalize(absolute).await?;
            if !workspace.contains(&target) {
                return Ok(None);
            }
            target
        } else {
            absolute.to_path_buf()
        };
        Ok(Some(CandidateFile {
            display: Arc::from(absolute),
            read,
        }))
    }

    /// Where a name's bytes are, once a link along it has been followed.
    async fn followed(&self, path: &Path) -> Result<PathBuf, FsError> {
        let files = self.discovery.file_system();
        if files.read_link(path).await?.is_none() {
            return Ok(path.to_path_buf());
        }
        files.canonicalize(path).await
    }

    /// Collects the matching lines of one file.
    ///
    /// A file found not to be text partway through takes back the matches it
    /// had already given, so none of its bytes reach the reply.
    async fn collect_file(
        &self,
        display: &Arc<Path>,
        read: &Path,
        scan: &mut ContentScan<'_>,
        collected: &mut Vec<Match>,
        coverage: &mut SearchContentCoverage,
    ) -> Result<Option<TruncatedReason>, GrepError> {
        let source = match self.open_source(read, scan.cancel).await? {
            Some(trogonai_harness_host::SearchFileRead::Opened(file)) => Some(file),
            Some(trogonai_harness_host::SearchFileRead::OutsideSearchRoots) => return Ok(None),
            None => None,
        };
        let first = collected.len();
        let mut capped = false;
        let kept = if scan.query.keep_sources { source.clone() } else { None };
        let result = self
            .scan_file(read, source.as_deref(), scan, |line, text| {
                if collected.len() < COLLECTION_CAP {
                    collected.push(Match {
                        path: Arc::clone(display),
                        line,
                        text: text.to_owned(),
                        source: kept.clone(),
                    });
                }
                capped |= collected.len() >= COLLECTION_CAP;
                ControlFlow::Continue(())
            })
            .await;
        match result {
            Ok(FileScan::Finished) => Ok(capped.then_some(TruncatedReason::CollectionCap)),
            Ok(FileScan::Stopped) => Ok(Some(TruncatedReason::CollectionCap)),
            Ok(FileScan::Skipped) => {
                collected.truncate(first);
                Ok(None)
            }
            Ok(FileScan::Limited(gap)) => {
                collected.truncate(first);
                coverage.record(gap);
                Ok(None)
            }
            Err(error) => {
                collected.truncate(first);
                Err(error)
            }
        }
    }

    async fn count_file(
        &self,
        read: &Path,
        scan: &mut ContentScan<'_>,
        coverage: &mut SearchContentCoverage,
    ) -> Result<Option<usize>, GrepError> {
        let source = match self.open_source(read, scan.cancel).await? {
            Some(trogonai_harness_host::SearchFileRead::Opened(file)) => Some(file),
            Some(trogonai_harness_host::SearchFileRead::OutsideSearchRoots) => return Ok(None),
            None => None,
        };
        let mut matching_lines = 0;
        let result = self
            .scan_file(read, source.as_deref(), scan, |_, _| {
                matching_lines += 1;
                ControlFlow::Continue(())
            })
            .await?;
        if let FileScan::Limited(gap) = result {
            coverage.record(gap);
        }
        Ok(matches!(result, FileScan::Finished).then_some(matching_lines))
    }

    /// Reads a file one window at a time, handing each matching line to the
    /// sink.
    ///
    /// Only a regular file is read. A pipe looks like a file to a walk, and
    /// reading one waits for a writer that may never come.
    async fn scan_file(
        &self,
        read: &Path,
        source: Option<&dyn trogonai_harness_host::OpenedRegularFile>,
        scan: &mut ContentScan<'_>,
        mut sink: impl FnMut(LineNumber, &str) -> ControlFlow<()>,
    ) -> Result<FileScan, GrepError> {
        let files = self.discovery.file_system();
        let metadata = match source {
            Some(file) => while_active(scan.cancel, file.metadata()).await?,
            None => while_active(scan.cancel, files.metadata(read)).await?,
        };
        if !metadata.is_file {
            return Ok(FileScan::Skipped);
        }

        let mut lines = LineScanner::new(scan.query);
        let mut offset = 0usize;
        let file_limit = scan.budget.limits().file_bytes();
        loop {
            let requested = SCAN_WINDOW_BYTES
                .min(file_limit.saturating_sub(offset).saturating_add(1))
                .min(scan.budget.remaining());
            if requested == 0 {
                return Ok(FileScan::Limited(SearchContentGap::AcquisitionBudget));
            }
            let acquired = match source {
                Some(file) => {
                    scan.budget
                        .read_file_range(file, offset as u64, FileReadLimit::new(requested), scan.cancel)
                        .await
                }
                None => {
                    scan.budget
                        .read_range(files, read, offset as u64, FileReadLimit::new(requested), scan.cancel)
                        .await
                }
            };
            let window = match acquired {
                Ok(window) => window,
                Err(SearchContentError::Limit(gap)) => return Ok(FileScan::Limited(gap)),
                Err(SearchContentError::Cancelled) => return Err(GrepError::Cancelled),
                Err(SearchContentError::Host(error)) => return Err(GrepError::Fs(error)),
            };
            let last = window.len() < requested;
            offset += window.len();
            if offset > file_limit {
                return Ok(FileScan::Limited(SearchContentGap::FileByteLimit));
            }
            if let ControlFlow::Break(ended) = lines.feed(&window, last, &mut sink) {
                return Ok(ended);
            }
            if last {
                return Ok(FileScan::Finished);
            }
        }
    }

    async fn open_source(
        &self,
        path: &Path,
        cancel: &CancelToken,
    ) -> Result<Option<trogonai_harness_host::SearchFileRead>, GrepError> {
        let Some(access) = self.access else {
            return Ok(None);
        };
        match access.open_file(path, cancel).await {
            Ok(file) => Ok(Some(file)),
            Err(trogonai_harness_host::SearchReadError::Cancelled) => Err(GrepError::Cancelled),
            Err(
                trogonai_harness_host::SearchReadError::Unsupported
                | trogonai_harness_host::SearchReadError::InvalidRoot(_),
            ) => Err(GrepError::ReadPolicy),
            Err(trogonai_harness_host::SearchReadError::Denied) => Err(GrepError::ReadDenied),
            Err(trogonai_harness_host::SearchReadError::Host(error)) => Err(GrepError::Fs(error)),
        }
    }

    /// Stops as soon as the caller has asked for it.
    fn check_cancelled(&self, cancel: &CancelToken) -> Result<(), GrepError> {
        if cancel.is_cancelled() {
            return Err(GrepError::Cancelled);
        }
        Ok(())
    }
}

async fn while_active<T>(cancel: &CancelToken, work: impl Future<Output = Result<T, FsError>>) -> Result<T, GrepError> {
    let mut work = std::pin::pin!(work);
    let mut cancelled = std::pin::pin!(cancel.cancelled());
    poll_fn(|task| {
        if cancelled.as_mut().poll(task).is_ready() {
            return Poll::Ready(Err(GrepError::Cancelled));
        }
        let result = work.as_mut().poll(task);
        if cancel.is_cancelled() {
            return Poll::Ready(Err(GrepError::Cancelled));
        }
        result.map(|result| result.map_err(GrepError::Fs))
    })
    .await
}

struct ContentScan<'a> {
    query: &'a GrepQuery,
    cancel: &'a CancelToken,
    budget: &'a mut SearchContentBudget,
}

/// A candidate and the path its bytes come from.
struct CandidateFile {
    display: Arc<Path>,
    read: PathBuf,
}

/// How reading one file ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileScan {
    /// Every line was read.
    Finished,
    /// The sink had enough before the end.
    Stopped,
    /// The file is not a regular file or is not text.
    Skipped,
    /// The file cannot contribute a complete answer under the content policy.
    Limited(SearchContentGap),
}

/// Splits a file into lines as its windows arrive.
struct LineScanner<'query> {
    query: &'query GrepQuery,
    line: LineNumber,
    /// The start of a character the last window cut in two.
    pending: Vec<u8>,
    open: Option<OpenLine>,
}

impl<'query> LineScanner<'query> {
    fn new(query: &'query GrepQuery) -> Self {
        Self {
            query,
            line: LineNumber::first(),
            pending: Vec::new(),
            open: None,
        }
    }

    /// Reads one window, ending every line it closes.
    ///
    /// The last window also closes the line it leaves open, which is how a
    /// file with no final newline still has its final line read.
    fn feed(
        &mut self,
        window: &[u8],
        last: bool,
        sink: &mut impl FnMut(LineNumber, &str) -> ControlFlow<()>,
    ) -> ControlFlow<FileScan> {
        let joined = if self.pending.is_empty() {
            Cow::Borrowed(window)
        } else {
            self.pending.extend_from_slice(window);
            Cow::Owned(std::mem::take(&mut self.pending))
        };
        if joined.contains(&0) {
            return ControlFlow::Break(FileScan::Skipped);
        }

        let mut rest: &[u8] = &joined;
        while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
            let Ok(text) = std::str::from_utf8(&rest[..end]) else {
                return ControlFlow::Break(FileScan::Skipped);
            };
            self.end_line(text, sink)?;
            rest = &rest[end + 1..];
        }

        if last {
            let Ok(text) = std::str::from_utf8(rest) else {
                return ControlFlow::Break(FileScan::Skipped);
            };
            return self.end_line(text, sink);
        }
        if rest.is_empty() {
            return ControlFlow::Continue(());
        }

        let complete = match std::str::from_utf8(rest) {
            Ok(_) => rest.len(),
            Err(error) if error.error_len().is_none() => error.valid_up_to(),
            Err(_) => return ControlFlow::Break(FileScan::Skipped),
        };
        let Ok(text) = std::str::from_utf8(&rest[..complete]) else {
            return ControlFlow::Break(FileScan::Skipped);
        };
        self.open.get_or_insert_with(OpenLine::default).extend(text, self.query);
        self.pending.extend_from_slice(&rest[complete..]);
        ControlFlow::Continue(())
    }

    fn end_line(
        &mut self,
        text: &str,
        sink: &mut impl FnMut(LineNumber, &str) -> ControlFlow<()>,
    ) -> ControlFlow<FileScan> {
        let line = self.line;
        self.line = line.next();
        let flow = match self.open.take() {
            Some(mut open) => {
                open.extend(text, self.query);
                if open.matched {
                    sink(line, &open.head)
                } else {
                    ControlFlow::Continue(())
                }
            }
            None if self.query.matches_line(text) => sink(line, &text[..backward_boundary(text, SCAN_WINDOW_BYTES)]),
            None => ControlFlow::Continue(()),
        };
        match flow {
            ControlFlow::Continue(()) => ControlFlow::Continue(()),
            ControlFlow::Break(()) => ControlFlow::Break(FileScan::Stopped),
        }
    }
}

/// A line still being read when a window ended.
///
/// Its start is kept for the reply and its end for the search. Between them
/// nothing is held, so a line of any length costs one window of memory.
#[derive(Debug, Default)]
struct OpenLine {
    head: String,
    head_full: bool,
    tail: String,
    matched: bool,
}

impl OpenLine {
    fn extend(&mut self, piece: &str, query: &GrepQuery) {
        if !self.head_full {
            let room = SCAN_WINDOW_BYTES - self.head.len();
            let kept = backward_boundary(piece, room);
            self.head.push_str(&piece[..kept]);
            self.head_full = kept < piece.len();
        }
        if self.matched {
            return;
        }
        self.tail.push_str(piece);
        self.matched = query.matches_line(&self.tail);
        let carried = forward_boundary(&self.tail, self.tail.len().saturating_sub(query.carry_bytes()));
        self.tail.drain(..carried);
    }
}

/// The listing that covers every file the project does not ignore.
///
/// A dot-directory is searched in a repository, whose ignore rules already say
/// what to leave out, and skipped outside one.
fn everything(options: &DiscoveryOptions) -> DiscoveryOptions {
    options
        .clone()
        .with_tracked(TrackedFiles::TrackedAndUntracked)
        .including_hidden_in_repository()
}

#[cfg(test)]
mod tests;
