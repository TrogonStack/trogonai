//! Where the repository holding a workspace keeps its metadata.

use std::path::{Path, PathBuf};

use trogonai_harness_types::path;

use super::read::{Bounded, FinalLink, ReadContext};
use crate::discovery_error::DiscoveryError;

mod constants;
use constants::{MAX_HEAD_BYTES, MAX_METADATA_BYTES};

/// The repository a workspace sits in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Layout {
    /// The directory holding `.git`; repository paths are relative to it.
    pub(crate) worktree_root: PathBuf,
    /// The per-worktree git directory, holding `HEAD` and `index`.
    pub(crate) git_dir: PathBuf,
    /// The shared git directory, holding `config` and `info/exclude`.
    pub(crate) common_dir: PathBuf,
    /// The workspace relative to `worktree_root`, empty or `a/b`.
    pub(crate) prefix: String,
}

pub(crate) async fn discover(io: &mut ReadContext<'_>, start: &Path) -> Result<Option<Layout>, DiscoveryError> {
    io.path(start.as_os_str().len())?;
    let normalized = path::normalize(start);
    let mut candidate = Some(normalized.as_path());
    while let Some(directory) = candidate {
        io.check()?;
        match layout_at(io, directory).await? {
            LayoutAt::Valid(git_dir, common_dir) => {
                let prefix = normalized
                    .strip_prefix(directory)
                    .ok()
                    .and_then(Path::to_str)
                    .map(|prefix| prefix.trim_matches('/'))
                    .unwrap_or_default();
                io.budget.path(prefix.len())?;
                io.budget.names(prefix.len())?;
                return Ok(Some(Layout {
                    worktree_root: directory.to_path_buf(),
                    git_dir,
                    common_dir,
                    prefix: prefix.to_owned(),
                }));
            }
            LayoutAt::Invalid => {
                io.unavailable();
                return Ok(None);
            }
            LayoutAt::Absent => {}
        }
        candidate = directory.parent().filter(|parent| *parent != directory);
    }
    Ok(None)
}

enum LayoutAt {
    Valid(PathBuf, PathBuf),
    Invalid,
    Absent,
}

pub(crate) async fn has_own_repository(io: &mut ReadContext<'_>, directory: &Path) -> Result<bool, DiscoveryError> {
    let found = layout_at(io, directory).await?;
    if matches!(found, LayoutAt::Invalid) {
        io.unavailable();
    }
    Ok(matches!(found, LayoutAt::Valid(..)))
}

async fn layout_at(io: &mut ReadContext<'_>, directory: &Path) -> Result<LayoutAt, DiscoveryError> {
    io.path(directory.as_os_str().len().saturating_add(5))?;
    let dot_git = directory.join(".git");
    let Some(metadata) = io.metadata(&dot_git).await? else {
        return Ok(LayoutAt::Absent);
    };
    if metadata.is_dir {
        return Ok(match git_dirs(io, dot_git).await? {
            Some((git, common)) => LayoutAt::Valid(git, common),
            None => LayoutAt::Absent,
        });
    }
    if metadata.is_file {
        let Some(target) = read_git_file(io, directory, &dot_git).await? else {
            return Ok(LayoutAt::Invalid);
        };
        return Ok(match git_dirs(io, target).await? {
            Some((git, common)) => LayoutAt::Valid(git, common),
            None => LayoutAt::Invalid,
        });
    }
    io.unavailable();
    Ok(LayoutAt::Absent)
}

async fn read_git_file(
    io: &mut ReadContext<'_>,
    directory: &Path,
    dot_git: &Path,
) -> Result<Option<PathBuf>, DiscoveryError> {
    let Bounded::Content(content) = io.read(dot_git, MAX_METADATA_BYTES, FinalLink::Refuse).await? else {
        return Ok(None);
    };
    let Some(raw) = content.strip_prefix(b"gitdir: ") else {
        return Ok(None);
    };
    resolve(io, directory, trim_end(raw, b" \t\r\n"))
}

fn resolve(io: &ReadContext<'_>, base: &Path, raw: &[u8]) -> Result<Option<PathBuf>, DiscoveryError> {
    let Ok(raw) = std::str::from_utf8(raw) else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    io.path(raw.len())?;
    if !path::is_absolute(Path::new(raw)) {
        io.path(base.as_os_str().len().saturating_add(1).saturating_add(raw.len()))?;
    }
    Ok(Some(path::normalize(&path::resolve_against(base, Path::new(raw)))))
}

async fn git_dirs(io: &mut ReadContext<'_>, git_dir: PathBuf) -> Result<Option<(PathBuf, PathBuf)>, DiscoveryError> {
    io.path(git_dir.as_os_str().len().saturating_add(11))?;
    let head = match io
        .read(&git_dir.join("HEAD"), MAX_METADATA_BYTES, FinalLink::Refuse)
        .await?
    {
        Bounded::Content(head) => head,
        Bounded::Missing => {
            io.unavailable();
            return Ok(None);
        }
        Bounded::Unavailable => return Ok(None),
    };
    if !valid_head(&head[..head.len().min(MAX_HEAD_BYTES)]) {
        io.unavailable();
        return Ok(None);
    }
    let common_dir = match io
        .read(&git_dir.join("commondir"), MAX_METADATA_BYTES, FinalLink::Refuse)
        .await?
    {
        Bounded::Content(bytes) => match resolve(io, &git_dir, trim_end(&bytes, b" \t\r\n"))? {
            Some(path) => path,
            None => {
                io.unavailable();
                return Ok(None);
            }
        },
        Bounded::Missing => git_dir.clone(),
        Bounded::Unavailable => return Ok(None),
    };
    io.path(common_dir.as_os_str().len().saturating_add(8))?;
    for name in ["objects", "refs"] {
        let Some(metadata) = io.metadata(&common_dir.join(name)).await? else {
            io.unavailable();
            return Ok(None);
        };
        if !metadata.is_dir {
            io.unavailable();
            return Ok(None);
        }
    }
    Ok(Some((git_dir, common_dir)))
}

/// Git's `validate_headref` for a regular file: a symbolic ref into `refs/`,
/// or a detached object id in either hash format.
fn valid_head(content: &[u8]) -> bool {
    if content.len() < 4 {
        return false;
    }
    if let Some(target) = content.strip_prefix(b"ref:") {
        let start = target
            .iter()
            .position(|byte| !b" \t\r\n\x0b\x0c".contains(byte))
            .unwrap_or(target.len());
        if target[start..].starts_with(b"refs/") {
            return true;
        }
    }
    hex_prefix(content, 40) || hex_prefix(content, 64)
}

fn hex_prefix(content: &[u8], len: usize) -> bool {
    content.len() >= len && content[..len].iter().all(u8::is_ascii_hexdigit)
}

fn trim_end<'a>(bytes: &'a [u8], set: &[u8]) -> &'a [u8] {
    let end = bytes
        .iter()
        .rposition(|byte| !set.contains(byte))
        .map_or(0, |last| last + 1);
    &bytes[..end]
}

#[cfg(test)]
pub(crate) mod fixture;

#[cfg(test)]
mod tests;
