//! Which files a workspace holds.
//!
//! Nothing here decides whether a path may be read. The list is candidates for
//! a search or a picker, and every one of them still goes through the resolver
//! and the permission layer before anything opens it.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::fs::{FileSystem, FsError};
use trogonai_harness_host::{DirectoryCoverage, DirectoryEntryLimit};

use crate::{DiscoveryBudget, DiscoveryCoverage, DiscoveryGap, DiscoveryLimits};

pub use crate::discovery_error::DiscoveryError;
use crate::ignored::IGNORED_DIRECTORY_NAMES;
use crate::repository::{self, Decision, GitUserConfig, PatternList, Rules, decide, has_own_repository};
use crate::root::WorkspaceRoot;

mod constants;
use constants::COLLECT_FACTOR;
pub use constants::{DEFAULT_CANDIDATE_CAP, MAX_RELATIVE_PATH_BYTES, TRUSTED_GIT_PROGRAMS};

/// Which rules produced a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The workspace sits in a repository, and its rules and index applied.
    Repository,
    /// The directory tree was walked with plain rules.
    Recursive,
}

/// Why a discovery stopped early.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CapReason {
    /// The candidate cap was reached.
    CandidateCap,
}

/// Which files of a repository count.
///
/// The three answers are one question: whether a file the project has not committed counts.
/// Outside a repository every file counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrackedFiles {
    /// Only what the project tracks.
    #[default]
    Tracked,
    /// What the project tracks, plus anything not ignored.
    TrackedAndUntracked,
    /// Only what the project does not track yet.
    UntrackedOnly,
}

impl TrackedFiles {
    fn keeps(self, tracked: bool) -> bool {
        match self {
            Self::Tracked => tracked,
            Self::TrackedAndUntracked => true,
            Self::UntrackedOnly => !tracked,
        }
    }
}

/// A path that is too long to keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a workspace-relative path may not exceed {MAX_RELATIVE_PATH_BYTES} bytes")]
pub struct PathTooLongError;

/// A path relative to the workspace root.
///
/// A constructor that can refuse is where that count comes from.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RelativePath(String);

impl RelativePath {
    /// Keeps a path if it is short enough to keep.
    ///
    /// # Errors
    ///
    /// Returns [`PathTooLongError`] when the path exceeds
    /// [`MAX_RELATIVE_PATH_BYTES`].
    pub fn new(text: impl Into<String>) -> Result<Self, PathTooLongError> {
        let text = text.into();
        if text.len() > MAX_RELATIVE_PATH_BYTES {
            return Err(PathTooLongError);
        }
        Ok(Self(text))
    }

    /// The path as written.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<Path> for RelativePath {
    fn as_ref(&self) -> &Path {
        Path::new(&self.0)
    }
}

impl fmt::Display for RelativePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a discovery found.
///
/// Coverage is authoritative; compatibility accessors derive their answers
/// from its closed causes rather than retaining separate completion flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    /// What was found, relative to the workspace root.
    pub paths: Vec<RelativePath>,
    /// Which rules produced it.
    pub source: Source,
    /// The cap that was in force.
    pub candidate_cap: usize,
    /// Why any part of the candidate set remains unknown.
    pub coverage: DiscoveryCoverage,
    /// How many entries were dropped for being too long to keep.
    pub skipped_overlong: usize,
}

impl Discovered {
    /// Whether there was more than this.
    #[must_use]
    pub fn incomplete(&self) -> bool {
        self.coverage.incomplete()
    }

    /// Whether the legacy retained-candidate cap was reached.
    #[must_use]
    pub fn cap_reason(&self) -> Option<CapReason> {
        (self.coverage.count(DiscoveryGap::CandidateCap) != 0).then_some(CapReason::CandidateCap)
    }

    /// An answer with nothing in it.
    fn empty(source: Source, candidate_cap: usize) -> Self {
        Self {
            paths: Vec::new(),
            source,
            candidate_cap,
            coverage: DiscoveryCoverage::default(),
            skipped_overlong: 0,
        }
    }
}

/// What a discovery was asked for.
#[derive(Debug, Clone)]
pub struct DiscoveryOptions {
    limits: DiscoveryLimits,
    candidate_cap: usize,
    ignored: Vec<String>,
    tracked: TrackedFiles,
    ignore_rules: bool,
    include_hidden: bool,
    include_hidden_in_repository: bool,
    sort_paths: bool,
}

impl Default for DiscoveryOptions {
    fn default() -> Self {
        Self {
            limits: DiscoveryLimits::default(),
            candidate_cap: DEFAULT_CANDIDATE_CAP,
            ignored: IGNORED_DIRECTORY_NAMES.iter().map(|name| (*name).to_owned()).collect(),
            tracked: TrackedFiles::default(),
            ignore_rules: true,
            include_hidden: false,
            include_hidden_in_repository: false,
            sort_paths: false,
        }
    }
}

impl DiscoveryOptions {
    /// Constructs the default value.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Selects trusted raw acquisition allowances, never model-controlled options.
    #[must_use]
    pub const fn with_limits(mut self, limits: DiscoveryLimits) -> Self {
        self.limits = limits;
        self
    }

    /// How many candidates to keep. A file listing counts files only, so the
    /// folders on the way to them never use it up.
    #[must_use]
    pub fn with_candidate_cap(mut self, cap: usize) -> Self {
        self.candidate_cap = cap;
        self
    }

    /// Which names to skip outside a repository, and everywhere when ignore
    /// rules are off.
    #[must_use]
    pub fn with_ignored<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.ignored = names.into_iter().map(Into::into).collect();
        self
    }

    /// Whether a file the project does not track counts.
    #[must_use]
    pub fn with_tracked(mut self, tracked: TrackedFiles) -> Self {
        self.tracked = tracked;
        self
    }

    /// Walks the tree skipping only the ignored names, without reading any
    /// repository or `.gitignore` rule.
    #[must_use]
    pub fn without_ignore_rules(mut self) -> Self {
        self.ignore_rules = false;
        self
    }

    /// Includes entries under a dot-directory.
    #[must_use]
    pub fn including_hidden(mut self) -> Self {
        self.include_hidden = true;
        self
    }

    /// Includes entries under a dot-directory when the workspace sits in a
    /// repository, whose ignore rules already say what to leave out.
    #[must_use]
    pub fn including_hidden_in_repository(mut self) -> Self {
        self.include_hidden_in_repository = true;
        self
    }

    /// Orders the result bytewise.
    #[must_use]
    pub fn sorted(mut self) -> Self {
        self.sort_paths = true;
        self
    }

    /// The cap in force.
    #[must_use]
    pub fn candidate_cap(&self) -> usize {
        self.candidate_cap
    }
}

/// A program name that is empty.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a git program needs a name")]
pub struct NotAGitProgramError;

/// Which Git to run.
///
/// A type rather than a string so that the trusted probe and an explicit choice
/// arrive the same way, and so nothing further down assembles a command out of
/// whatever the environment happened to hold.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitProgram(String);

impl GitProgram {
    /// Names a Git program.
    ///
    /// # Errors
    ///
    /// Returns [`NotAGitProgramError`] for an empty name.
    pub fn new(program: impl Into<String>) -> Result<Self, NotAGitProgramError> {
        let program = program.into();
        if program.is_empty() {
            return Err(NotAGitProgramError);
        }
        Ok(Self(program))
    }

    /// The first of [`TRUSTED_GIT_PROGRAMS`] that exists as a file.
    pub async fn trusted(files: &dyn FileSystem) -> Option<Self> {
        for candidate in TRUSTED_GIT_PROGRAMS {
            if let Ok(metadata) = files.metadata(Path::new(candidate)).await
                && !metadata.is_dir
            {
                return Some(Self((*candidate).to_owned()));
            }
        }
        None
    }

    /// The program as it will be run.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Listing what a workspace holds.
pub struct FileDiscovery {
    files: Arc<dyn FileSystem>,
    git_config: GitUserConfig,
}

impl FileDiscovery {
    /// A discovery that reads only the repository's own config.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self {
            files,
            git_config: GitUserConfig::none(),
        }
    }

    /// Reads the user's and the system's git config as well, which is where
    /// `core.excludesFile` usually comes from.
    #[must_use]
    pub fn with_git_user_config(mut self, config: GitUserConfig) -> Self {
        self.git_config = config;
        self
    }

    /// The host every listing is read from.
    #[must_use]
    pub fn file_system(&self) -> &dyn FileSystem {
        self.files.as_ref()
    }

    /// Every file the workspace holds.
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError::Cancelled`] when the token is set, and
    /// [`DiscoveryError::Fs`] when the host refuses a question about the root.
    pub async fn files(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
    ) -> Result<Discovered, DiscoveryError> {
        let mut budget = DiscoveryBudget::new(options.limits);
        self.files_with_budget(root, options, cancel, &mut budget).await
    }

    /// Continues the same trusted acquisition ledger across roots or projections.
    ///
    /// # Errors
    ///
    /// The same as [`FileDiscovery::files`].
    pub async fn files_with_budget(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
        budget: &mut DiscoveryBudget,
    ) -> Result<Discovered, DiscoveryError> {
        check_cancelled(cancel)?;
        if !options.ignore_rules {
            return self.walk(root, options, WalkTarget::Files, cancel, budget).await;
        }
        let scan = self.scan(root, options, cancel, budget).await?;
        Ok(scan.finish(options, |entry| match entry {
            ScanEntry::File { tracked, .. } => scan.repository_keeps(options.tracked, *tracked),
            ScanEntry::Directory(_) => false,
        }))
    }

    /// Every directory the workspace holds.
    ///
    /// # Errors
    ///
    /// The same as [`FileDiscovery::files`].
    pub async fn directories(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
    ) -> Result<Discovered, DiscoveryError> {
        let mut budget = DiscoveryBudget::new(options.limits);
        self.directories_with_budget(root, options, cancel, &mut budget).await
    }

    /// Continues the same trusted acquisition ledger across roots or projections.
    ///
    /// # Errors
    ///
    /// The same as [`FileDiscovery::directories`].
    pub async fn directories_with_budget(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
        budget: &mut DiscoveryBudget,
    ) -> Result<Discovered, DiscoveryError> {
        check_cancelled(cancel)?;
        if !options.ignore_rules {
            return self.walk(root, options, WalkTarget::Directories, cancel, budget).await;
        }
        let scan = self.scan(root, options, cancel, budget).await?;
        Ok(scan.finish(options, |entry| matches!(entry, ScanEntry::Directory(_))))
    }

    /// Walks the tree the way git would list it, one folder at a time.
    async fn scan(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        cancel: &CancelToken,
        budget: &mut DiscoveryBudget,
    ) -> Result<Scan, DiscoveryError> {
        let files = self.files.as_ref();
        let mut coverage = DiscoveryCoverage::default();
        let rules =
            repository::rules_for(files, &self.git_config, root.as_path(), budget, &mut coverage, cancel).await?;
        let repository = rules.repository();
        let keep_hidden = options.include_hidden || (options.include_hidden_in_repository && repository);
        let collect_limit = options.candidate_cap.saturating_mul(COLLECT_FACTOR);

        let mut scan = Scan {
            source: if repository {
                Source::Repository
            } else {
                Source::Recursive
            },
            entries: Vec::new(),
            skipped_overlong: 0,
            limit_reached: false,
            coverage,
        };
        let mut queue = VecDeque::from([Job {
            rel: String::new(),
            rule_path: rules.prefix.clone(),
            lists: rules.lists.clone(),
            excluded: false,
            tracked: true,
        }]);
        let mut listings: Vec<Listing> = Vec::new();
        let mut collected = 0_usize;

        while let Some(job) = queue.pop_front() {
            check_cancelled(cancel)?;
            let mut listing = Listing::new(&job);
            if scan.limit_reached {
                listings.push(listing);
                continue;
            }
            let absolute = if job.rel.is_empty() {
                root.as_path().to_path_buf()
            } else {
                root.as_path().join(&job.rel)
            };
            let before = scan.coverage;
            let Some(entries) =
                acquire_directory(files, &absolute, budget, &mut scan.coverage, cancel, job.rel.is_empty()).await?
            else {
                listing.unlisted = true;
                listings.push(listing);
                continue;
            };
            listing.unlisted = scan.coverage != before;

            let mut lists = job.lists.clone();
            // Below an excluded folder everything is excluded, as in git, which
            // stops reading `.gitignore` files there.
            if !job.excluded
                && let Some(list) =
                    repository::directory_list(files, &absolute, &job.rule_path, budget, &mut scan.coverage, cancel)
                        .await?
            {
                lists.push(list);
            }
            let shares_rule_path = !repository || job.rule_path == job.rel;
            let mut children = Vec::new();
            let mut saw_dot_git = false;

            for entry in entries {
                check_cancelled(cancel)?;
                let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                    // A name the host cannot spell in UTF-8 is a name no caller
                    // can send back, so it is not offered.
                    listing.has_entries = true;
                    continue;
                };
                if name == ".git" {
                    saw_dot_git = true;
                    continue;
                }
                listing.has_entries = true;
                if !repository && is_ignored_name(&options.ignored, name) {
                    continue;
                }
                if !relative_fits(&job.rel, name) || !relative_fits(&job.rule_path, name) {
                    scan.skipped_overlong += 1;
                    listing.unlisted = true;
                    continue;
                }
                let rel = join_relative(&job.rel, name);
                let rule_path = if shares_rule_path {
                    rel.clone()
                } else {
                    join_relative(&job.rule_path, name)
                };
                let classified = entry_kind(files, &entry).await;
                check_cancelled(cancel)?;
                let kind = match classified {
                    Ok(Some(kind)) => kind,
                    Ok(None) => continue,
                    Err(_) => {
                        scan.coverage.record(DiscoveryGap::UnclassifiableEntry);
                        listing.unlisted = true;
                        continue;
                    }
                };
                match kind {
                    WalkEntry::File => {
                        let tracked = rules
                            .tracked
                            .as_ref()
                            .is_some_and(|tracked| tracked.files.contains(&rule_path));
                        if !tracked && (job.excluded || excluded(&lists, &rules, &rule_path, false)) {
                            continue;
                        }
                        match RelativePath::new(rel) {
                            Ok(path) => listing.files.push(ScanEntry::File { path, tracked }),
                            Err(PathTooLongError) => {
                                scan.skipped_overlong += 1;
                                listing.unlisted = true;
                            }
                        }
                    }
                    WalkEntry::Directory => {
                        let (gitlink, tracked) = rules.tracked.as_ref().map_or((false, false), |tracked| {
                            (
                                tracked.gitlinks.contains(&rule_path),
                                tracked.directories.contains(&rule_path),
                            )
                        });
                        let is_excluded = !gitlink && (job.excluded || excluded(&lists, &rules, &rule_path, true));
                        if is_excluded && !tracked {
                            continue;
                        }
                        let Ok(path) = RelativePath::new(rel.clone()) else {
                            scan.skipped_overlong += 1;
                            listing.unlisted = true;
                            continue;
                        };
                        if !keep_hidden && is_hidden_name(name) {
                            listing.unlisted = true;
                            continue;
                        }
                        if gitlink {
                            listing.children.push(Child { path, boundary: true });
                            continue;
                        }
                        children.push(Job {
                            rel,
                            rule_path,
                            lists: lists.clone(),
                            excluded: is_excluded,
                            tracked,
                        });
                        listing.children.push(Child { path, boundary: false });
                    }
                }
            }

            // An untracked folder with its own repository is a boundary, as in
            // git: it is listed and never entered.
            if repository
                && saw_dot_git
                && !job.tracked
                && !job.rel.is_empty()
                && has_own_repository(files, &absolute, budget, &mut scan.coverage, cancel).await?
            {
                listing.boundary = true;
                listing.files.clear();
                listing.children.clear();
                children.clear();
            } else {
                collected += listing.files.len() + listing.children.len();
                if collected > collect_limit {
                    scan.limit_reached = true;
                    children.clear();
                }
            }
            queue.extend(children);
            listings.push(listing);
        }

        scan.entries = assemble(listings, repository);
        Ok(scan)
    }

    /// Walks the tree one directory at a time, skipping only ignored names.
    async fn walk(
        &self,
        root: &WorkspaceRoot,
        options: &DiscoveryOptions,
        target: WalkTarget,
        cancel: &CancelToken,
        budget: &mut DiscoveryBudget,
    ) -> Result<Discovered, DiscoveryError> {
        check_cancelled(cancel)?;

        let mut coverage = DiscoveryCoverage::default();
        let Some(entries) =
            acquire_directory(self.files.as_ref(), root.as_path(), budget, &mut coverage, cancel, true).await?
        else {
            let mut empty = Discovered::empty(Source::Recursive, options.candidate_cap);
            empty.coverage = coverage;
            return Ok(empty);
        };

        let mut collected: Vec<RelativePath> = Vec::new();
        let mut skipped_overlong = 0usize;

        let mut stack = vec![Frame {
            prefix: String::new(),
            entries: entries.into_iter(),
        }];

        'walk: while let Some(frame) = stack.last_mut() {
            check_cancelled(cancel)?;
            let Some(entry) = frame.entries.next() else {
                stack.pop();
                continue;
            };
            let prefix = frame.prefix.clone();
            let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                // A name the host cannot spell in UTF-8 is a name no caller can
                // send back, so offering it as a candidate would produce a path
                // nothing can act on.
                continue;
            };
            if !relative_fits(&prefix, name) {
                skipped_overlong += 1;
                continue;
            }
            let name = name.to_owned();
            let classified = legacy_entry_kind(self.files.as_ref(), &entry).await;
            check_cancelled(cancel)?;
            let Some(kind) = classified else {
                coverage.record(DiscoveryGap::UnclassifiableEntry);
                continue;
            };

            match kind {
                WalkEntry::File => {
                    if target != WalkTarget::Files || is_ignored_name(&options.ignored, &name) {
                        continue;
                    }
                    if collected.len() >= options.candidate_cap {
                        coverage.record(DiscoveryGap::CandidateCap);
                        break 'walk;
                    }
                    match RelativePath::new(join_relative(&prefix, &name)) {
                        Ok(path) => collected.push(path),
                        Err(PathTooLongError) => skipped_overlong += 1,
                    }
                }
                WalkEntry::Directory => {
                    if !options.include_hidden && is_hidden_name(&name) {
                        continue;
                    }
                    if is_ignored_name(&options.ignored, &name) {
                        continue;
                    }
                    let joined = join_relative(&prefix, &name);
                    if target == WalkTarget::Directories {
                        if collected.len() >= options.candidate_cap {
                            coverage.record(DiscoveryGap::CandidateCap);
                            break 'walk;
                        }
                        match RelativePath::new(joined.clone()) {
                            Ok(path) => collected.push(path),
                            Err(PathTooLongError) => {
                                // A directory nobody can name is not descended
                                // into either: every path under it would be
                                // longer still.
                                skipped_overlong += 1;
                                continue;
                            }
                        }
                    }
                    let Some(children) =
                        acquire_directory(self.files.as_ref(), &entry, budget, &mut coverage, cancel, false).await?
                    else {
                        continue;
                    };
                    stack.push(Frame {
                        prefix: joined,
                        entries: children.into_iter(),
                    });
                }
            }
        }

        if options.sort_paths {
            collected.sort();
        }

        Ok(Discovered {
            paths: collected,
            source: Source::Recursive,
            candidate_cap: options.candidate_cap,
            coverage,
            skipped_overlong,
        })
    }
}

async fn acquire_directory(
    files: &dyn FileSystem,
    path: &Path,
    budget: &mut DiscoveryBudget,
    coverage: &mut DiscoveryCoverage,
    cancel: &CancelToken,
    root: bool,
) -> Result<Option<Vec<PathBuf>>, DiscoveryError> {
    check_cancelled(cancel)?;
    let remaining = budget.limits.operation() - budget.used;
    let Some(retention) = remaining.checked_sub(2).and_then(NonZeroUsize::new) else {
        coverage.record(DiscoveryGap::AcquisitionBudget);
        return Ok(None);
    };
    let limit = if retention.get() < budget.limits.directory().get() {
        DirectoryEntryLimit::new(retention)
    } else {
        budget.limits.directory()
    };
    let requested = limit.get();
    let reservation = requested + 2;
    budget.used += reservation;
    let result = files.read_dir_bounded(path, limit).await;
    check_cancelled(cancel)?;
    let batch = match result {
        Ok(batch) => batch,
        // Out of descriptors, the rest of the tree is unknown rather than
        // unreadable, so the walk fails instead of passing for complete (#2561).
        Err(error) if root || matches!(error, FsError::OutOfDescriptors(_)) => return Err(DiscoveryError::Fs(error)),
        Err(_) => {
            coverage.record(DiscoveryGap::UnreadableDirectory);
            return Ok(None);
        }
    };
    if batch.entries().len() > requested {
        return Err(DiscoveryError::Fs(FsError::Other {
            path: path.to_path_buf(),
            message: "the host exceeded the directory acquisition limit".to_owned(),
        }));
    }
    let limited = batch.coverage() == DirectoryCoverage::Limited;
    let charged = 1 + batch.entries().len() + usize::from(limited);
    budget.used -= reservation - charged;
    if limited {
        coverage.record(if requested < budget.limits.directory().get() {
            DiscoveryGap::AcquisitionBudget
        } else {
            DiscoveryGap::DirectoryEntryLimit
        });
    }
    Ok(Some(batch.into_entries()))
}

fn relative_fits(prefix: &str, name: &str) -> bool {
    prefix
        .len()
        .saturating_add(usize::from(!prefix.is_empty()))
        .saturating_add(name.len())
        <= MAX_RELATIVE_PATH_BYTES
}

/// Whether the rules in force exclude `path`, deciding it alone; the walk
/// never enters an excluded folder, which covers its ancestors.
fn excluded(lists: &[Arc<PatternList>], rules: &Rules, path: &str, is_dir: bool) -> bool {
    decide(lists.iter().map(AsRef::as_ref), path, is_dir, rules.case_folding) == Decision::Excluded
}

/// What an entry is, as far as the ignore-aware walk cares.
///
/// A link is a file whatever it points at, so the walk never follows one out
/// of the workspace or around a cycle. Anything that is neither a file nor a
/// directory, such as a FIFO, is never listed or opened.
async fn entry_kind(files: &dyn FileSystem, path: &Path) -> Result<Option<WalkEntry>, trogonai_harness_host::FsError> {
    match files.read_link(path).await {
        Ok(Some(_)) => return Ok(Some(WalkEntry::File)),
        Ok(None) => {}
        Err(error) => return Err(error),
    }
    let metadata = files.metadata(path).await?;
    Ok(if metadata.is_dir {
        Some(WalkEntry::Directory)
    } else if metadata.is_file {
        Some(WalkEntry::File)
    } else {
        None
    })
}

/// What an entry is, as far as the walk without ignore rules cares.
///
/// A link is a file whatever it points at, which is what stops the walk
/// following one: a link to a directory is offered as a candidate and never
/// descended into, so a cycle through the workspace cannot be walked and a
/// link out of it cannot smuggle its target's contents in.
async fn legacy_entry_kind(files: &dyn FileSystem, path: &Path) -> Option<WalkEntry> {
    match files.read_link(path).await {
        Ok(Some(_)) => return Some(WalkEntry::File),
        Ok(None) => {}
        Err(_) => return None,
    }
    let metadata = files.metadata(path).await.ok()?;
    Some(if metadata.is_dir {
        WalkEntry::Directory
    } else {
        WalkEntry::File
    })
}

/// One folder the ignore-aware walk still has to read.
struct Job {
    /// Relative to the walk root.
    rel: String,
    /// The path the ignore rules see: worktree-relative in a repository,
    /// root-relative otherwise.
    rule_path: String,
    lists: Vec<Arc<PatternList>>,
    excluded: bool,
    tracked: bool,
}

/// A folder below the one being read.
struct Child {
    path: RelativePath,
    /// A submodule or nested repository: listed, never entered.
    boundary: bool,
}

/// What reading one folder found.
struct Listing {
    rel: String,
    tracked: bool,
    excluded: bool,
    /// An untracked folder that turned out to be a nested repository.
    boundary: bool,
    has_entries: bool,
    /// Holds content that is not ignored but was not listed, which keeps the
    /// folder visible.
    unlisted: bool,
    files: Vec<ScanEntry>,
    children: Vec<Child>,
}

impl Listing {
    fn new(job: &Job) -> Self {
        Self {
            rel: job.rel.clone(),
            tracked: job.tracked,
            excluded: job.excluded,
            boundary: false,
            has_entries: false,
            unlisted: false,
            files: Vec::new(),
            children: Vec::new(),
        }
    }
}

/// One row of an ignore-aware walk.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ScanEntry {
    File { path: RelativePath, tracked: bool },
    Directory(RelativePath),
}

impl ScanEntry {
    fn path(&self) -> &RelativePath {
        match self {
            Self::File { path, .. } | Self::Directory(path) => path,
        }
    }
}

/// What an ignore-aware walk found, before the cap is applied.
struct Scan {
    source: Source,
    entries: Vec<ScanEntry>,
    skipped_overlong: usize,
    limit_reached: bool,
    coverage: DiscoveryCoverage,
}

impl Scan {
    fn repository_keeps(&self, wanted: TrackedFiles, tracked: bool) -> bool {
        self.source != Source::Repository || wanted.keeps(tracked)
    }

    /// Sorts the rows `wanted` accepts and keeps the first `candidate_cap`.
    fn finish(&self, options: &DiscoveryOptions, wanted: impl Fn(&ScanEntry) -> bool) -> Discovered {
        let mut rows: Vec<&ScanEntry> = self.entries.iter().filter(|entry| wanted(entry)).collect();
        rows.sort_by(|left, right| left.path().cmp(right.path()));
        let cut = rows.len() > options.candidate_cap;
        rows.truncate(options.candidate_cap);
        let mut coverage = self.coverage;
        if cut || self.limit_reached {
            coverage.record(DiscoveryGap::CandidateCap);
        }
        Discovered {
            paths: rows.into_iter().map(|entry| entry.path().clone()).collect(),
            source: self.source,
            candidate_cap: options.candidate_cap,
            coverage,
            skipped_overlong: self.skipped_overlong,
        }
    }
}

/// Applies git's folder rules bottom-up and gathers the visible rows.
///
/// A folder in a repository is shown when it is tracked, a boundary, empty, or holds something
/// not ignored; one whose whole content is ignored is not. The walk reads folders breadth
/// first, so walking the listings backwards sees every child before its parent.
fn assemble(listings: Vec<Listing>, repository: bool) -> Vec<ScanEntry> {
    let by_path: HashMap<&str, usize> = listings
        .iter()
        .enumerate()
        .map(|(index, listing)| (listing.rel.as_str(), index))
        .collect();
    let mut visible = vec![false; listings.len()];
    for index in (0..listings.len()).rev() {
        let listing = &listings[index];
        visible[index] = if !repository || listing.tracked || listing.boundary || !listing.has_entries {
            true
        } else if listing.excluded {
            false
        } else if !listing.files.is_empty() || listing.unlisted {
            true
        } else {
            listing
                .children
                .iter()
                .any(|child| child_shown(child, &by_path, &visible))
        };
    }

    let shown: Vec<Vec<bool>> = listings
        .iter()
        .map(|listing| {
            listing
                .children
                .iter()
                .map(|child| child_shown(child, &by_path, &visible))
                .collect()
        })
        .collect();
    let mut rows = Vec::new();
    for ((listing, shown), visible) in listings.into_iter().zip(shown).zip(visible) {
        if !visible {
            continue;
        }
        rows.extend(listing.files);
        rows.extend(
            listing
                .children
                .into_iter()
                .zip(shown)
                .filter(|(_, shown)| *shown)
                .map(|(child, _)| ScanEntry::Directory(child.path)),
        );
    }
    rows
}

/// Whether a child folder gets a row. One that could not be read counts as
/// shown, as in git.
fn child_shown(child: &Child, by_path: &HashMap<&str, usize>, visible: &[bool]) -> bool {
    child.boundary || by_path.get(child.path.as_str()).is_none_or(|index| visible[*index])
}

/// One open level of the walk without ignore rules.
struct Frame {
    prefix: String,
    entries: std::vec::IntoIter<PathBuf>,
}

/// What a walk is collecting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkTarget {
    Files,
    Directories,
}

/// What a walk found at a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WalkEntry {
    File,
    Directory,
}

/// Whether a path leads through a dot-directory.
///
/// The last component is not tested, because it is the file's own name and a
/// dotfile the project tracks is a file the project has.
#[must_use]
pub fn path_contains_hidden_directory_component(path: &str) -> bool {
    match path.rsplit_once('/') {
        Some((directories, _)) => directories.split('/').any(is_hidden_name),
        None => false,
    }
}

/// Whether a name is a dot-directory.
///
/// `.` is not one. It names the directory the walk is already in, and skipping
/// it would skip everything.
#[must_use]
pub fn is_hidden_name(name: &str) -> bool {
    name.len() > 1 && name.starts_with('.')
}

/// Whether any component of a path is one of the skipped names.
#[must_use]
pub fn path_contains_ignored_name(ignored: &[String], path: &str) -> bool {
    path.split('/').any(|component| is_ignored_name(ignored, component))
}

/// Whether a name is one of the skipped names.
fn is_ignored_name(ignored: &[String], name: &str) -> bool {
    ignored.iter().any(|entry| entry == name)
}

/// Joins a walk prefix to an entry name.
fn join_relative(prefix: &str, name: &str) -> String {
    if prefix.is_empty() {
        name.to_owned()
    } else {
        format!("{prefix}/{name}")
    }
}

/// Stops as soon as the caller has asked for it.
fn check_cancelled(cancel: &CancelToken) -> Result<(), DiscoveryError> {
    if cancel.is_cancelled() {
        return Err(DiscoveryError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
