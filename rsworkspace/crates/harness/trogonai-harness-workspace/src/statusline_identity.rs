//! Footer workspace and branch labels derived from the filesystem.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_text::{PathTail, PathTailError, TerminalSafe};

use crate::git::GIT_METADATA_FILE_BYTES;

mod constants;
use constants::{LINK_METADATA, MAX_ENCODED_BRANCH_BYTES, MAX_ENCODED_WORKSPACE_BYTES};

/// What the footer shows about where the session is working.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StatuslineIdentitySnapshot {
    /// A terminal-safe rendering of the workspace root.
    pub workspace_label: String,
    /// A terminal-safe branch or detached-head label, when one could be read.
    pub git_branch: Option<String>,
}

/// Cached filesystem state for statusline workspace and branch labels.
pub struct StatuslineIdentityRuntime {
    enabled: bool,
    workspace_root: String,
    workspace_label: String,
    head_path: PathBuf,
    branch_label: String,
    head_signature: Option<HeadSignature>,
    files: Arc<dyn FileSystem>,
}

/// Metadata that identifies a `HEAD` file without rereading it.
///
/// [`Metadata`] exposes only modification time and length, so those two fields stand in for the
/// triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeadSignature {
    modified: Option<SystemTime>,
    len: u64,
}

enum ParsedHead<'a> {
    Branch(&'a str),
    Detached(&'a str),
}

enum HeadPathResolution {
    Missing,
    Invalid,
    Found(PathBuf),
}

enum Entry {
    Present(Metadata),
    Missing,
    Unreadable,
}

impl StatuslineIdentityRuntime {
    /// Creates a runtime that reads identity through one host filesystem.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>, enabled: bool) -> Self {
        Self {
            enabled,
            workspace_root: String::new(),
            workspace_label: String::new(),
            head_path: PathBuf::new(),
            branch_label: String::new(),
            head_signature: None,
            files,
        }
    }

    /// Whether statusline identity is collected on refresh.
    #[must_use]
    pub const fn enabled(&self) -> bool {
        self.enabled
    }

    /// Turns collection on or off without clearing cached state.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    /// The last collected identity, without touching the filesystem.
    #[must_use]
    pub fn snapshot(&self) -> StatuslineIdentitySnapshot {
        StatuslineIdentitySnapshot {
            workspace_label: self.workspace_label.clone(),
            git_branch: (!self.branch_label.is_empty()).then(|| self.branch_label.clone()),
        }
    }

    /// Refreshes identity for `workspace_root` and returns what the footer may show.
    pub async fn refresh(&mut self, workspace_root: &str) -> StatuslineIdentitySnapshot {
        if !self.enabled {
            return StatuslineIdentitySnapshot::default();
        }
        if self.workspace_root != workspace_root {
            self.rebuild_workspace(workspace_root).await;
        }
        self.refresh_branch().await;
        self.snapshot()
    }

    async fn rebuild_workspace(&mut self, workspace_root: &str) {
        if workspace_root.is_empty() {
            self.clear();
            return;
        }

        self.workspace_root = workspace_root.to_owned();
        self.workspace_label = encode_workspace_path(workspace_root);
        self.head_path = resolve_head_path(self.files.as_ref(), Path::new(workspace_root))
            .await
            .unwrap_or_default();
        self.branch_label.clear();
        self.head_signature = None;
    }

    async fn refresh_branch(&mut self) {
        if self.head_path.as_os_str().is_empty() {
            return;
        }

        let Entry::Present(metadata) = entry(self.files.as_ref(), &self.head_path).await else {
            self.branch_label.clear();
            self.head_signature = None;
            return;
        };
        if !metadata.is_file {
            self.branch_label.clear();
            self.head_signature = None;
            return;
        }

        let signature = HeadSignature {
            modified: metadata.modified,
            len: metadata.len,
        };
        if self.head_signature == Some(signature) {
            return;
        }

        let head = match read_small_text(self.files.as_ref(), &self.head_path, GIT_METADATA_FILE_BYTES).await {
            Some(head) => head,
            None => {
                self.branch_label.clear();
                self.head_signature = Some(signature);
                return;
            }
        };

        if let Some(parsed) = parse_head(&head) {
            let raw = match parsed {
                ParsedHead::Branch(branch) => branch.to_owned(),
                ParsedHead::Detached(sha) => format!("detached:{sha}"),
            };
            self.branch_label = TerminalSafe::encode(raw.as_bytes(), MAX_ENCODED_BRANCH_BYTES).into_string();
        } else {
            self.branch_label.clear();
        }
        self.head_signature = Some(signature);
    }

    fn clear(&mut self) {
        self.workspace_root.clear();
        self.workspace_label.clear();
        self.head_path.clear();
        self.branch_label.clear();
        self.head_signature = None;
    }
}

fn encode_workspace_path(workspace_root: &str) -> String {
    match PathTail::encode(workspace_root.as_bytes(), MAX_ENCODED_WORKSPACE_BYTES) {
        Ok(tail) => tail.into_string(),
        Err(PathTailError::BasenameTooLong { .. }) | Err(PathTailError::NoBasename) => {
            TerminalSafe::encode(workspace_root.as_bytes(), MAX_ENCODED_WORKSPACE_BYTES).into_string()
        }
    }
}

async fn resolve_head_path(files: &dyn FileSystem, workspace_root: &Path) -> Option<PathBuf> {
    let mut candidate = workspace_root.to_path_buf();
    loop {
        match resolve_head_path_at(files, &candidate).await {
            HeadPathResolution::Found(head_path) => return Some(head_path),
            HeadPathResolution::Invalid => return None,
            HeadPathResolution::Missing => {}
        }
        let parent = candidate.parent()?;
        candidate = parent.to_path_buf();
    }
}

async fn resolve_head_path_at(files: &dyn FileSystem, candidate_root: &Path) -> HeadPathResolution {
    let dot_git = candidate_root.join(".git");
    let metadata = match entry(files, &dot_git).await {
        Entry::Present(metadata) => metadata,
        Entry::Missing => return HeadPathResolution::Missing,
        Entry::Unreadable => return HeadPathResolution::Invalid,
    };

    if metadata.is_dir {
        return HeadPathResolution::Found(dot_git.join("HEAD"));
    }
    if !metadata.is_file {
        return HeadPathResolution::Invalid;
    }

    let Some(content) = read_small_text(files, &dot_git, GIT_METADATA_FILE_BYTES).await else {
        return HeadPathResolution::Invalid;
    };
    let trimmed = content.trim_matches([' ', '\t', '\r', '\n']);
    let Some(raw) = trimmed.strip_prefix("gitdir:") else {
        return HeadPathResolution::Invalid;
    };
    let raw = raw.trim_matches([' ', '\t', '\r', '\n']);
    if raw.is_empty() {
        return HeadPathResolution::Invalid;
    }

    let git_dir = Path::new(raw);
    let git_dir = if git_dir.is_absolute() {
        git_dir.to_path_buf()
    } else {
        candidate_root.join(git_dir)
    };
    HeadPathResolution::Found(git_dir.join("HEAD"))
}

async fn read_small_text(files: &dyn FileSystem, path: &Path, max_bytes: usize) -> Option<String> {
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

fn parse_head(head: &str) -> Option<ParsedHead<'_>> {
    let trimmed = head.trim_matches([' ', '\t', '\r', '\n']);
    if trimmed.is_empty() {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix("ref:") {
        let reference = rest.trim_matches([' ', '\t', '\r', '\n']);
        if reference.is_empty() {
            return None;
        }
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        if branch.is_empty() {
            return None;
        }
        return Some(ParsedHead::Branch(branch));
    }

    if trimmed.len() < 7 {
        return None;
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(ParsedHead::Detached(&trimmed[..trimmed.len().min(12)]))
}

#[cfg(test)]
mod tests;
