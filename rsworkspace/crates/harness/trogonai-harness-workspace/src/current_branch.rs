//! The branch a Git worktree is on, read without spawning git.

use std::path::{Path, PathBuf};

use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_text::is_terminal_safe;

use crate::git::{GIT_METADATA_FILE_BYTES, HeadRef};

mod constants;
use constants::{LINK_METADATA, MAX_BRANCH_BYTES};

pub(crate) enum GitDirResolution {
    Missing,
    Invalid,
    Found(PathBuf),
}

enum Entry {
    Present(Metadata),
    Missing,
    Unreadable,
}

/// Returns the branch name when `cwd` is inside a Git worktree.
///
/// Missing, detached, malformed, or unreadable metadata is absent.
pub async fn read_current_branch(files: &dyn FileSystem, cwd: &Path) -> Option<String> {
    if !cwd.is_absolute() {
        return None;
    }
    let git_dir = resolve_git_dir(files, cwd).await?;
    let head = read_small_text(files, &git_dir.join("HEAD"), GIT_METADATA_FILE_BYTES).await?;
    parse_head(&head)
}

fn parse_head(head: &str) -> Option<String> {
    let HeadRef::Branch(branch) = HeadRef::parse(head)? else {
        return None;
    };
    if branch.is_empty() || branch.len() > MAX_BRANCH_BYTES || !is_terminal_safe(branch.as_bytes()) {
        return None;
    }
    Some(branch)
}

pub(crate) async fn resolve_git_dir(files: &dyn FileSystem, cwd: &Path) -> Option<PathBuf> {
    let mut candidate = cwd.to_path_buf();
    loop {
        match resolve_git_dir_at(files, &candidate).await {
            GitDirResolution::Found(path) => return Some(path),
            GitDirResolution::Invalid => return None,
            GitDirResolution::Missing => {}
        }
        let parent = candidate.parent()?;
        if parent == candidate {
            return None;
        }
        candidate = parent.to_path_buf();
    }
}

pub(crate) async fn resolve_git_dir_at(files: &dyn FileSystem, candidate: &Path) -> GitDirResolution {
    let dot_git = candidate.join(".git");
    let metadata = match entry(files, &dot_git).await {
        Entry::Present(metadata) => metadata,
        Entry::Missing => return GitDirResolution::Missing,
        Entry::Unreadable => return GitDirResolution::Invalid,
    };

    if metadata.is_dir {
        return GitDirResolution::Found(dot_git);
    }
    if !metadata.is_file {
        return GitDirResolution::Invalid;
    }

    let Some(content) = read_small_text(files, &dot_git, GIT_METADATA_FILE_BYTES).await else {
        return GitDirResolution::Invalid;
    };
    let trimmed = content.trim_matches([' ', '\t', '\r', '\n']);
    let Some(raw) = trimmed.strip_prefix("gitdir:") else {
        return GitDirResolution::Invalid;
    };
    let raw = raw.trim_matches([' ', '\t', '\r', '\n']);
    if raw.is_empty() {
        return GitDirResolution::Invalid;
    }
    let git_dir = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        candidate.join(raw)
    };
    match entry(files, &git_dir).await {
        Entry::Present(found) if found.is_dir => GitDirResolution::Found(git_dir),
        _ => GitDirResolution::Invalid,
    }
}

pub(crate) async fn read_small_text(files: &dyn FileSystem, path: &Path, max_bytes: usize) -> Option<String> {
    let bytes = files.read_prefix(path, max_bytes.saturating_add(1)).await.ok()?;
    (bytes.len() <= max_bytes)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

async fn entry(files: &dyn FileSystem, path: &Path) -> Entry {
    match files.read_link(path).await {
        Ok(Some(_)) => return Entry::Present(LINK_METADATA),
        Ok(None) => {}
        Err(_) => return Entry::Unreadable,
    }
    match files.metadata(path).await {
        Ok(metadata) => Entry::Present(metadata),
        Err(FsError::NotFound(_)) => Entry::Missing,
        Err(_) => Entry::Unreadable,
    }
}

#[cfg(test)]
mod tests;
