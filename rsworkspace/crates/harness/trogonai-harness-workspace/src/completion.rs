//! Completing a path somebody is part-way through typing.
//!
//! Nothing here walks. A query names a parent, that parent is listed once, and
//! the entries whose names match what was typed come back. Somebody typing
//! `src/` expects to see what is in `src/` and not everything beneath it, and
//! the listing has to finish between two keystrokes.

use std::sync::Arc;

use trogonai_harness_host::{CancelToken, DirectoryCoverage, FileSystem, Metadata};
use trogonai_harness_text::is_terminal_safe;

use crate::file_index::{Candidate, CandidateKind, MatchSpan, NameQuery, NameQueryScore};
use crate::resolve::{PathResolver, PathScope, ResolveMode};
use crate::root::WorkspaceRoot;

mod constants;
use constants::COMPLETION_ENTRY_LIMIT;

/// Which of the two ways a query is answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryMode {
    /// A search of every path the workspace index holds.
    WorkspaceIndex,
    /// A listing of the one directory the query names.
    ExplicitPath,
}

/// The parent the query named could not be listed.
///
/// One error for a resolution that failed and a directory that would not open, because the
/// caller is a picker drawing a list under a prompt: both mean there is nothing to draw, and
/// neither is something it can do anything about while somebody is still typing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the directory being completed cannot be listed")]
pub struct PathUnavailableError;

/// Why a cancellable completion stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CompletionError {
    /// The parent could not be resolved or listed.
    #[error("the directory being completed cannot be listed")]
    PathUnavailable,
    /// A complete parent inventory exceeds the acquisition budget.
    #[error("the directory exceeds the path completion acquisition limit")]
    AcquisitionLimit,
    /// The caller asked for the work to stop.
    #[error("path completion was cancelled")]
    Cancelled,
}

/// Whether a query is answered from the index or from one directory listing.
///
/// A separator anywhere is enough: `~` is a search for files with a tilde in the name, and `~/`
/// is the home directory.
#[must_use]
pub fn query_mode(query: &str) -> QueryMode {
    if query.contains(std::path::is_separator) {
        QueryMode::ExplicitPath
    } else {
        QueryMode::WorkspaceIndex
    }
}

/// One entry offered back to whoever is typing.
///
/// Here the strings are built rather than borrowed from an index, so the type owns them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathCompletion {
    /// The path as it would be written back into the line.
    pub path: String,
    /// Whether it names a file or a directory.
    pub kind: CandidateKind,
    /// The stretches of the path matched by what was typed.
    pub matched_spans: Vec<MatchSpan>,
}

/// A query split at its last separator.
///
/// The last separator rather than the first, because everything before it is a directory that
/// exists and everything after it is a name that does not exist yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ExplicitQuery<'q> {
    /// The directory to list.
    parent: &'q str,
    /// What every answer is prefixed with, separator included.
    display_prefix: &'q str,
    /// What to match against each entry name.
    basename_query: &'q str,
}

impl<'q> ExplicitQuery<'q> {
    fn of(query: &'q str) -> Option<Self> {
        let separator = query.rfind(std::path::is_separator)?;
        Some(Self {
            // A query that is nothing but a separator names the root, and an
            // empty parent would resolve to the workspace instead.
            parent: if separator == 0 {
                &query[..1]
            } else {
                &query[..separator]
            },
            display_prefix: &query[..=separator],
            basename_query: &query[separator + 1..],
        })
    }
}

/// Answers a path-shaped query out of one directory listing.
#[derive(Debug)]
pub struct PathCompleter {
    resolver: PathResolver,
}

impl PathCompleter {
    /// A completer with no home directory, so `~` cannot be expanded.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>) -> Self {
        Self {
            resolver: PathResolver::new(files),
        }
    }

    /// Supplies the directory `~` expands to.
    #[must_use]
    pub fn with_home(mut self, home: impl Into<std::path::PathBuf>) -> Self {
        self.resolver = self.resolver.with_home(home);
        self
    }

    /// The entries that could continue what was typed, ranked by name match.
    ///
    /// # Errors
    ///
    /// Returns [`PathUnavailableError`] when the parent cannot be resolved or listed.
    pub async fn complete(
        &self,
        root: &WorkspaceRoot,
        query: &str,
        limit: usize,
    ) -> Result<Vec<PathCompletion>, PathUnavailableError> {
        self.complete_cancellable(root, query, limit, &CancelToken::new())
            .await
            .map_err(|error| match error {
                CompletionError::PathUnavailable | CompletionError::AcquisitionLimit => PathUnavailableError,
                CompletionError::Cancelled => {
                    unreachable!("nothing cancels a non-cancellable call")
                }
            })
    }

    /// Like [`Self::complete`], but stops once `cancel` is set.
    ///
    /// Cancellation is cooperative: an in-flight host call is not interrupted, but the listing
    /// is not started again once the caller has asked to stop.
    ///
    /// # Errors
    ///
    /// Returns [`CompletionError::PathUnavailable`] when the parent cannot be
    /// resolved or listed, [`CompletionError::AcquisitionLimit`] when a complete
    /// inventory exceeds the budget, and [`CompletionError::Cancelled`] when `cancel` is
    /// set before the answer is ready.
    pub async fn complete_cancellable(
        &self,
        root: &WorkspaceRoot,
        query: &str,
        limit: usize,
        cancel: &CancelToken,
    ) -> Result<Vec<PathCompletion>, CompletionError> {
        check_cancelled(cancel)?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        let Some(parsed) = ExplicitQuery::of(query) else {
            return Ok(Vec::new());
        };
        let Some(matcher) = NameQuery::new(parsed.basename_query) else {
            return Ok(Vec::new());
        };

        check_cancelled(cancel)?;
        let parent = self
            .resolver
            .resolve_literal(
                root,
                parsed.parent,
                ResolveMode::Existing,
                PathScope::WorkspaceOrExternal,
            )
            .await
            .map_err(|_| CompletionError::PathUnavailable)?;
        check_cancelled(cancel)?;
        let batch = self
            .files()
            .read_dir_bounded(parent.as_path(), COMPLETION_ENTRY_LIMIT)
            .await
            .map_err(|_| CompletionError::PathUnavailable)?;
        check_cancelled(cancel)?;
        if batch.coverage() == DirectoryCoverage::Limited {
            return Err(CompletionError::AcquisitionLimit);
        }
        let entries = batch.into_entries();

        let mut found: Vec<(PathCompletion, NameQueryScore)> = Vec::new();
        for entry in &entries {
            check_cancelled(cancel)?;
            let Some(name) = entry.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if !is_terminal_safe(name.as_bytes()) {
                continue;
            }
            let Some(score) = matcher.score(name) else {
                continue;
            };
            let Some(kind) = self.kind_of(entry).await else {
                continue;
            };
            check_cancelled(cancel)?;
            let path = format!("{}{name}", parsed.display_prefix);
            if Candidate::new(&path, kind).is_none() {
                continue;
            }
            let insertion = found
                .iter()
                .position(|(other, other_score)| matcher.better(score, &path, *other_score, &other.path))
                .unwrap_or(found.len());
            if insertion >= limit {
                continue;
            }
            if found.len() == limit {
                found.pop();
            }
            found.insert(
                insertion,
                (
                    PathCompletion {
                        path,
                        kind,
                        matched_spans: Vec::new(),
                    },
                    score,
                ),
            );
        }

        check_cancelled(cancel)?;
        let mut completions = Vec::with_capacity(found.len());
        for (mut completion, _) in found {
            check_cancelled(cancel)?;
            completion.matched_spans = matcher
                .match_spans(&completion.path[parsed.display_prefix.len()..])
                .into_iter()
                .map(|span| MatchSpan {
                    byte_start: parsed.display_prefix.len() + span.byte_start,
                    byte_end: parsed.display_prefix.len() + span.byte_end,
                })
                .collect();
            completions.push(completion);
        }
        check_cancelled(cancel)?;
        Ok(completions)
    }

    /// Whether a path still names what it was offered as.
    ///
    /// A picker holds an answer for as long as somebody keeps typing, and the disk does not
    /// stand still for it: what was a file when it was listed can be a directory by the time it
    /// is chosen.
    pub async fn is_current_kind(&self, root: &WorkspaceRoot, path: &str, expected: CandidateKind) -> bool {
        if !is_terminal_safe(path.as_bytes()) {
            return false;
        }
        let Ok(resolved) = self
            .resolver
            .resolve_literal(root, path, ResolveMode::Existing, PathScope::WorkspaceOrExternal)
            .await
        else {
            return false;
        };
        self.kind_of(resolved.as_path()).await == Some(expected)
    }

    /// The host every listing asks.
    fn files(&self) -> &dyn FileSystem {
        self.resolver.files()
    }

    /// Here every entry is asked about, because the listing is paths and nothing else, and the
    /// answer follows links either way.
    async fn kind_of(&self, path: &std::path::Path) -> Option<CandidateKind> {
        match self.files().metadata(path).await {
            Ok(Metadata { is_dir: true, .. }) => Some(CandidateKind::Directory),
            Ok(Metadata { is_file: true, .. }) => Some(CandidateKind::File),
            _ => None,
        }
    }
}

fn check_cancelled(cancel: &CancelToken) -> Result<(), CompletionError> {
    if cancel.is_cancelled() {
        return Err(CompletionError::Cancelled);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
