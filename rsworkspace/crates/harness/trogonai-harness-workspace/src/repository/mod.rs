//! The rules git would apply to a workspace, read without running git.

mod config;
mod ignore;
mod index;
mod layout;
mod read;
mod wildmatch;

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use trogonai_harness_host::{CancelToken, FileSystem};

use crate::discovery_budget::{DiscoveryBudget, DiscoveryCoverage};
use crate::discovery_error::DiscoveryError;

pub use config::GitUserConfig;
pub(crate) use ignore::{CaseFolding, Decision, ListBase, PatternList, decide};

use ignore::{MAX_PATTERN_FILE_BYTES, is_path_excluded};
use index::{IndexUnavailable, MAX_INDEX_BYTES, parse_index};
use read::{Bounded, FinalLink, ReadContext};

/// What the index says about the worktree.
#[derive(Debug, Default)]
pub(crate) struct Tracked {
    /// Worktree-relative paths of tracked files.
    pub(crate) files: HashSet<String>,
    /// Every folder above a tracked path or a gitlink.
    pub(crate) directories: HashSet<String>,
    /// Submodule paths.
    pub(crate) gitlinks: HashSet<String>,
}

/// The rules a walk of one root applies.
#[derive(Debug)]
pub(crate) struct Rules {
    /// The index of the repository the root sits in; `None` outside one, or
    /// below a folder the repository ignores, where plain rules apply.
    pub(crate) tracked: Option<Tracked>,
    pub(crate) case_folding: CaseFolding,
    /// The root relative to the worktree root: empty, or `a/b`.
    pub(crate) prefix: String,
    /// Lowest precedence first: the excludes file, `info/exclude`, then the
    /// `.gitignore` files above the root.
    pub(crate) lists: Vec<Arc<PatternList>>,
}

impl Rules {
    fn plain() -> Self {
        Self {
            tracked: None,
            case_folding: CaseFolding::default(),
            prefix: String::new(),
            lists: Vec::new(),
        }
    }

    /// Whether the root sits in a repository whose rules apply.
    pub(crate) fn repository(&self) -> bool {
        self.tracked.is_some()
    }
}

/// The rules for a walk rooted at the absolute directory `root`.
pub(crate) async fn rules_for(
    files: &dyn FileSystem,
    user: &GitUserConfig,
    root: &Path,
    budget: &mut DiscoveryBudget,
    coverage: &mut DiscoveryCoverage,
    cancel: &CancelToken,
) -> Result<Rules, DiscoveryError> {
    let mut io = ReadContext::new(files, budget, coverage, cancel);
    let Some(layout) = layout::discover(&mut io, root).await? else {
        return Ok(Rules::plain());
    };
    let loaded = config::load(&mut io, user, Some(&layout)).await?;
    let settings = loaded.ignore_settings(user, Some(&layout));
    let mut lists = Vec::new();
    if let Some(excludes) = &settings.excludes_file {
        lists.extend(pattern_file(&mut io, &excludes.path, ListBase::root(), excludes.link).await?);
    }
    lists.extend(
        pattern_file(
            &mut io,
            &layout.common_dir.join("info").join("exclude"),
            ListBase::root(),
            FinalLink::Refuse,
        )
        .await?,
    );
    if !layout.prefix.is_empty() {
        let ancestors = std::iter::once("").chain(
            layout
                .prefix
                .match_indices('/')
                .map(|(slash, _)| &layout.prefix[..slash]),
        );
        for rule_dir in ancestors {
            io.check()?;
            let directory = if rule_dir.is_empty() {
                layout.worktree_root.clone()
            } else {
                layout.worktree_root.join(rule_dir)
            };
            lists.extend(directory_list_with_context(&mut io, &directory, rule_dir).await?);
        }
        if is_path_excluded(
            lists.iter().map(AsRef::as_ref),
            &layout.prefix,
            true,
            settings.case_folding,
        ) {
            return Ok(Rules::plain());
        }
    }
    let entries = match io
        .read(&layout.git_dir.join("index"), MAX_INDEX_BYTES, FinalLink::Refuse)
        .await?
    {
        Bounded::Content(data) => match parse_index(&data, settings.hash, io.budget, io.cancel) {
            Ok(entries) => entries,
            Err(IndexUnavailable::ResourceLimit(limit)) => return Err(limit.into()),
            Err(IndexUnavailable::Cancelled) => return Err(DiscoveryError::Cancelled),
            Err(_) => {
                io.unavailable();
                Vec::new()
            }
        },
        Bounded::Missing | Bounded::Unavailable => Vec::new(),
    };
    let mut tracked = Tracked::default();
    for entry in entries {
        io.check()?;
        let mut parent = entry.path.as_str();
        while let Some((above, _)) = parent.rsplit_once('/') {
            if tracked.directories.contains(above) {
                break;
            }
            io.budget.names(above.len())?;
            tracked.directories.insert(above.to_owned());
            parent = above;
        }
        if entry.gitlink {
            tracked.gitlinks.insert(entry.path);
        } else {
            tracked.files.insert(entry.path);
        }
    }
    Ok(Rules {
        tracked: Some(tracked),
        case_folding: settings.case_folding,
        prefix: layout.prefix,
        lists,
    })
}

pub(crate) async fn has_own_repository(
    files: &dyn FileSystem,
    directory: &Path,
    budget: &mut DiscoveryBudget,
    coverage: &mut DiscoveryCoverage,
    cancel: &CancelToken,
) -> Result<bool, DiscoveryError> {
    layout::has_own_repository(&mut ReadContext::new(files, budget, coverage, cancel), directory).await
}

pub(crate) async fn directory_list(
    files: &dyn FileSystem,
    directory: &Path,
    rule_dir: &str,
    budget: &mut DiscoveryBudget,
    coverage: &mut DiscoveryCoverage,
    cancel: &CancelToken,
) -> Result<Option<Arc<PatternList>>, DiscoveryError> {
    directory_list_with_context(
        &mut ReadContext::new(files, budget, coverage, cancel),
        directory,
        rule_dir,
    )
    .await
}

async fn directory_list_with_context(
    io: &mut ReadContext<'_>,
    directory: &Path,
    rule_dir: &str,
) -> Result<Option<Arc<PatternList>>, DiscoveryError> {
    io.path(directory.as_os_str().len().saturating_add(11))?;
    io.budget.path(rule_dir.len())?;
    io.budget
        .names(rule_dir.len().saturating_add(usize::from(!rule_dir.is_empty())))?;
    pattern_file(
        io,
        &directory.join(".gitignore"),
        ListBase::directory(rule_dir),
        FinalLink::Refuse,
    )
    .await
}

async fn pattern_file(
    io: &mut ReadContext<'_>,
    path: &Path,
    base: ListBase,
    link: FinalLink,
) -> Result<Option<Arc<PatternList>>, DiscoveryError> {
    match io.read(path, MAX_PATTERN_FILE_BYTES, link).await? {
        Bounded::Content(content) => Ok(Some(Arc::new(PatternList::parse_bounded(
            base, &content, io.budget, io.cancel,
        )?))),
        Bounded::Missing | Bounded::Unavailable => Ok(None),
    }
}

#[cfg(test)]
pub(crate) mod fixture;

#[cfg(test)]
mod tests;
