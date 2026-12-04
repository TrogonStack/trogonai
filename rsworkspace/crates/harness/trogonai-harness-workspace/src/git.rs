//! What the runtime can learn about a repository without running git.
//!
//! The bounds are part of the contract rather than a safety net. This runs
//! against a directory the user chose, and a `.git` that is hostile or merely
//! enormous has to leave the runtime answering "unknown" rather than reading until it
//! runs out of memory.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use trogonai_harness_host::{Clock, FileSystem, FsError, Metadata};

mod constants;
pub use constants::{
    DETACHED_HEAD_PREFIX_LEN, GIT_CONFIG_FILE_BYTES, GIT_INDEX_ENTRIES, GIT_INDEX_FILE_BYTES, GIT_METADATA_FILE_BYTES,
    GIT_READ_BUDGET, GITHUB_HOST,
};
use constants::{DIRTY_MARKERS, GIT_INDEX_ENTRY_HEADER_BYTES, LINK_METADATA};

/// Everything one turn learned about the repository.
///
/// Every field is optional or has an "unknown" value, because every one of them
/// comes from a read that is allowed to fail. A repository the runtime could not read is
/// reported as one it could not read, never as one that is clean.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GitInfo {
    /// What `HEAD` points at, when it could be read.
    pub head: Option<HeadRef>,
    /// Whether the worktree has changes the runtime could prove.
    pub worktree: WorktreeState,
    /// The GitHub repository `origin` points at, when it points at one.
    pub remote: Option<GitHubRepoIdentity>,
}

/// What a bounded read could prove about the worktree.
///
/// There is no `clean`: the reads the runtime does can prove that a tracked file changed, and can prove
/// nothing at all about untracked files, so the absence of evidence is reported as the absence
/// of evidence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum WorktreeState {
    /// A tracked file differs from what the index recorded.
    Dirty,
    /// The bounded read could not decide.
    #[default]
    Unknown,
}

impl WorktreeState {
    /// The word this state is written as in the turn context.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Dirty => "dirty",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for WorktreeState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

/// What `HEAD` names.
///
/// They are kept apart here because they are not the same claim: a branch is somewhere commits
/// can land, a bare ref is somewhere they cannot, and a detached head is nowhere at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadRef {
    /// A branch, named without its `refs/heads/` prefix.
    Branch(String),
    /// A ref that is not a branch, named in full.
    Ref(String),
    /// No ref at all, abbreviated to the first [`DETACHED_HEAD_PREFIX_LEN`]
    /// bytes of whatever `HEAD` held.
    Detached(String),
}

impl HeadRef {
    /// Reads what `HEAD` points at.
    #[must_use]
    pub fn parse(head: &str) -> Option<Self> {
        let trimmed = head.trim_matches([' ', '\t', '\r', '\n']);
        if trimmed.is_empty() {
            return None;
        }

        if let Some(rest) = trimmed.strip_prefix("ref:") {
            let reference = rest.trim_matches([' ', '\t', '\r', '\n']);
            return Some(match reference.strip_prefix("refs/heads/") {
                Some(branch) => Self::Branch(branch.to_owned()),
                None => Self::Ref(reference.to_owned()),
            });
        }

        Some(Self::Detached(
            trogonai_harness_text::prefix_by_bytes(trimmed, DETACHED_HEAD_PREFIX_LEN).to_owned(),
        ))
    }
}

impl fmt::Display for HeadRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Branch(name) | Self::Ref(name) => f.write_str(name),
            Self::Detached(short) => write!(f, "detached:{short}"),
        }
    }
}

/// The GitHub repository a remote points at.
///
/// Here only the parts are stored and the pair is derived, so the two cannot describe different
/// repositories.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitHubRepoIdentity {
    owner: String,
    name: String,
}

impl GitHubRepoIdentity {
    /// The owner, without the repository name.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The repository name, without its owner.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The `owner/name` pair.
    #[must_use]
    pub fn repo(&self) -> String {
        format!("{}/{}", self.owner, self.name)
    }

    /// The host this repository lives on.
    #[must_use]
    pub const fn host(&self) -> &'static str {
        GITHUB_HOST
    }

    /// Reads the identity out of a `.git/config`.
    ///
    /// Only `origin` is consulted, and only its first `url`: a repository with several remotes
    /// has no rule saying which one it is, and picking one anyway would name a different
    /// repository on different machines.
    #[must_use]
    pub fn from_config(config: &str) -> Option<Self> {
        let mut in_origin = false;
        for line in config.split('\n') {
            let trimmed = line.trim_matches([' ', '\t', '\r', '\n']);
            if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
                continue;
            }
            if trimmed.starts_with('[') {
                in_origin = is_origin_remote_section(trimmed);
                continue;
            }
            if !in_origin {
                continue;
            }

            let Some((key, value)) = trimmed.split_once('=') else {
                continue;
            };
            if key.trim_matches([' ', '\t']) != "url" {
                continue;
            }
            return Self::from_remote_url(value.trim_matches([' ', '\t']));
        }
        None
    }

    /// Reads the identity out of a remote URL.
    ///
    /// Three spellings are recognized and nothing else. An `https://` URL carrying userinfo is
    /// refused outright: `https://github.com@evil.example/o/r` has a host of `evil.example`,
    /// and a parser that reported it as GitHub would hand a credential to the wrong machine.
    #[must_use]
    pub fn from_remote_url(raw: &str) -> Option<Self> {
        if let Some(without_scheme) = raw.strip_prefix("https://") {
            let (host, path) = without_scheme.split_once('/')?;
            if host.contains('@') || host != GITHUB_HOST {
                return None;
            }
            return Self::from_repo_path(path);
        }

        if let Some(path) = raw.strip_prefix("git@github.com:") {
            return Self::from_repo_path(path);
        }

        if let Some(path) = raw.strip_prefix("ssh://git@github.com/") {
            return Self::from_repo_path(path);
        }

        None
    }

    /// Reads the identity out of the path part of a remote URL.
    ///
    /// Exactly two components, no query and no fragment: anything else is a URL this parser
    /// does not understand, and a misread owner is a name the runtime would go on to print as fact.
    #[must_use]
    pub fn from_repo_path(raw_path: &str) -> Option<Self> {
        let path = raw_path.trim_matches([' ', '\t', '\r', '\n']);
        let without_suffix = path.strip_suffix(".git").unwrap_or(path);
        if without_suffix.is_empty() {
            return None;
        }
        if without_suffix.contains('?') || without_suffix.contains('#') {
            return None;
        }

        let (owner, name) = without_suffix.split_once('/')?;
        if name.contains('/') {
            return None;
        }
        if !is_safe_path_component(owner) || !is_safe_path_component(name) {
            return None;
        }

        Some(Self {
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// Whether a config section header names the `origin` remote.
///
/// The trailing check is what keeps `[remote "origin" extra]` out: git would not accept it
/// either, and a section the runtime misreads as origin is a remote URL attributed to the wrong remote.
fn is_origin_remote_section(line: &str) -> bool {
    let Some(section) = line.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')) else {
        return false;
    };
    let section = section.trim_matches([' ', '\t']);
    let Some(rest) = section.strip_prefix("remote") else {
        return false;
    };
    let rest = rest.trim_matches([' ', '\t']);
    let Some(quoted) = rest.strip_prefix('"') else {
        return false;
    };
    let Some((name, tail)) = quoted.split_once('"') else {
        return false;
    };
    name == "origin" && tail.trim_matches([' ', '\t']).is_empty()
}

/// Whether a URL path component is one this parser will repeat.
///
/// The allowed set is narrower than what GitHub accepts, on purpose: the value is written into
/// a prompt and passed to tools that build URLs from it, so anything that could change the
/// meaning of either is refused rather than escaped.
fn is_safe_path_component(component: &str) -> bool {
    if component.is_empty() || component == "." || component == ".." {
        return false;
    }
    component
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

pub use trogonai_harness_types::time::CivilDate;

/// Reads what a repository will say about itself, within a budget.
///
/// Nothing here runs a program: this happens on the way into every turn, and a turn is not
/// allowed to wait on a `git status` over a large tree or on a lock some other process is
/// holding. Reading the plumbing files is cheap enough to do unconditionally, and every one of
/// these reads is allowed to fail without failing the turn.
pub struct GitReader {
    files: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
}

impl GitReader {
    /// A reader over one host.
    ///
    /// The clock arrives beside the filesystem because the budget is not
    /// advisory. Without it the reads are unbounded, and the case this exists to
    /// survive is exactly the repository where they take too long.
    #[must_use]
    pub fn new(files: Arc<dyn FileSystem>, clock: Arc<dyn Clock>) -> Self {
        Self { files, clock }
    }

    /// Everything one turn can cheaply learn about the repository at a root.
    ///
    /// Returns an empty [`GitInfo`] rather than an error for every failure, including running
    /// out of budget: the caller is building a prompt, and there is nothing it could do with
    /// the distinction between "not a repository" and "did not finish looking" that it would
    /// not also do with "knows nothing".
    pub async fn collect(&self, workspace_root: &Path) -> GitInfo {
        if workspace_root.as_os_str().is_empty() {
            return GitInfo::default();
        }

        let budget = ReadBudget::start(&self.clock);
        let Some(git_dir) = self.git_dir(workspace_root).await else {
            return GitInfo::default();
        };
        if budget.expired(&self.clock) {
            return GitInfo::default();
        }

        let Some(head) = self
            .read_small_text(&git_dir.join("HEAD"), GIT_METADATA_FILE_BYTES)
            .await
        else {
            return GitInfo::default();
        };
        if budget.expired(&self.clock) {
            return GitInfo::default();
        }

        let common_git_dir = self.common_git_dir(&git_dir).await;
        let remote = if budget.expired(&self.clock) {
            None
        } else {
            self.github_identity(&common_git_dir, &budget).await
        };

        GitInfo {
            head: HeadRef::parse(&head),
            worktree: self.worktree_state(workspace_root, &git_dir, &budget).await,
            remote,
        }
    }

    /// Where the repository keeps its own files.
    ///
    /// `.git` is a directory in an ordinary clone and a file holding a `gitdir:` pointer in a
    /// linked worktree or a submodule, and a turn inside one of those should report the branch
    /// it is actually on. A `.git` that is a symlink is refused: the stat here does not follow,
    /// so a link is neither the directory nor the pointer file, and resolving it would mean
    /// trusting a redirect nobody in the repository wrote.
    async fn git_dir(&self, workspace_root: &Path) -> Option<PathBuf> {
        let dot_git = workspace_root.join(".git");
        let Entry::Present(metadata) = self.entry(&dot_git).await else {
            return None;
        };

        if metadata.is_dir {
            return Some(dot_git);
        }
        if !metadata.is_file {
            return None;
        }

        let content = self.read_small_text(&dot_git, GIT_METADATA_FILE_BYTES).await?;
        let pointer = content
            .trim_matches([' ', '\t', '\r', '\n'])
            .strip_prefix("gitdir:")?
            .trim_matches([' ', '\t', '\r', '\n']);
        if pointer.is_empty() {
            return None;
        }

        let target = Path::new(pointer);
        Some(if target.is_absolute() {
            target.to_path_buf()
        } else {
            workspace_root.join(target)
        })
    }

    /// Where the repository keeps what all its worktrees share.
    ///
    /// A linked worktree has its own `HEAD` but not its own `config`, so the remote has to be
    /// read from the directory `commondir` points at. No `commondir` means there is nothing to
    /// share with, which is the ordinary clone.
    async fn common_git_dir(&self, git_dir: &Path) -> PathBuf {
        let Some(content) = self
            .read_small_text(&git_dir.join("commondir"), GIT_METADATA_FILE_BYTES)
            .await
        else {
            return git_dir.to_path_buf();
        };

        let pointer = content.trim_matches([' ', '\t', '\r', '\n']);
        if pointer.is_empty() {
            return git_dir.to_path_buf();
        }

        let target = Path::new(pointer);
        if target.is_absolute() {
            target.to_path_buf()
        } else {
            git_dir.join(target)
        }
    }

    /// The GitHub repository `origin` points at, when the config says so.
    async fn github_identity(&self, git_dir: &Path, budget: &ReadBudget) -> Option<GitHubRepoIdentity> {
        if budget.expired(&self.clock) {
            return None;
        }
        let config = self
            .read_small_text(&git_dir.join("config"), GIT_CONFIG_FILE_BYTES)
            .await?;
        if budget.expired(&self.clock) {
            return None;
        }
        GitHubRepoIdentity::from_config(&config)
    }

    /// What a bounded read can prove about the worktree.
    ///
    /// The order is deliberate: an interrupted merge or rebase settles the question without
    /// reading the index at all, and `index.lock` means another process is rewriting the index
    /// right now, so anything read from it would describe a state that no longer holds.
    async fn worktree_state(&self, workspace_root: &Path, git_dir: &Path, budget: &ReadBudget) -> WorktreeState {
        if budget.expired(&self.clock) {
            return WorktreeState::Unknown;
        }

        for marker in DIRTY_MARKERS {
            match self.entry(&git_dir.join(marker)).await {
                Entry::Present(_) => return WorktreeState::Dirty,
                Entry::Unreadable => return WorktreeState::Unknown,
                Entry::Missing => {}
            }
        }
        match self.entry(&git_dir.join("index.lock")).await {
            Entry::Present(_) | Entry::Unreadable => return WorktreeState::Unknown,
            Entry::Missing => {}
        }
        if budget.expired(&self.clock) {
            return WorktreeState::Unknown;
        }

        let index_path = git_dir.join("index");
        let Entry::Present(metadata) = self.entry(&index_path).await else {
            return WorktreeState::Unknown;
        };
        if !metadata.is_file || metadata.len > GIT_INDEX_FILE_BYTES {
            return WorktreeState::Unknown;
        }

        let allowed = usize::try_from(metadata.len).map(|len| len + 1);
        let Ok(allowed) = allowed else {
            return WorktreeState::Unknown;
        };
        let Some(index) = self.read_small(&index_path, allowed).await else {
            return WorktreeState::Unknown;
        };
        if budget.expired(&self.clock) {
            return WorktreeState::Unknown;
        }

        self.state_from_index(workspace_root, &index, budget).await
    }

    /// Reads a small index far enough to find one changed file.
    ///
    /// Only the entries are walked; the extensions after them, the tree cache included, are not
    /// read. Note that walking every entry without finding a change returns
    /// [`WorktreeState::Unknown`] rather than clean, and that is the point: the index says
    /// nothing whatsoever about a file that was never added, so "found nothing" and "there is
    /// nothing" are different answers here.
    async fn state_from_index(&self, workspace_root: &Path, index: &[u8], budget: &ReadBudget) -> WorktreeState {
        if index.len() < 12 || &index[0..4] != b"DIRC" {
            return WorktreeState::Unknown;
        }
        let (Some(version), Some(entry_count)) = (be_u32(index, 4), be_u32(index, 8)) else {
            return WorktreeState::Unknown;
        };
        if version != 2 && version != 3 {
            return WorktreeState::Unknown;
        }
        if entry_count == 0 || entry_count > GIT_INDEX_ENTRIES {
            return WorktreeState::Unknown;
        }

        let mut offset = 12;
        for _ in 0..entry_count {
            if budget.expired(&self.clock) {
                return WorktreeState::Unknown;
            }
            let entry_start = offset;
            let Some(entry) = index.get(entry_start..) else {
                return WorktreeState::Unknown;
            };
            if entry.len() < GIT_INDEX_ENTRY_HEADER_BYTES {
                return WorktreeState::Unknown;
            }

            let Some(flags) = be_u16(index, entry_start + 60) else {
                return WorktreeState::Unknown;
            };
            if (flags >> 12) & 0x3 != 0 {
                return WorktreeState::Dirty;
            }

            let path_start = entry_start + GIT_INDEX_ENTRY_HEADER_BYTES;
            let named_length = usize::from(flags & 0x0fff);
            let path_end = if named_length < 0x0fff {
                let end = path_start + named_length;
                if index.get(end) != Some(&0) {
                    return WorktreeState::Unknown;
                }
                end
            } else {
                match index[path_start..].iter().position(|byte| *byte == 0) {
                    Some(relative_end) => path_start + relative_end,
                    None => return WorktreeState::Unknown,
                }
            };

            let Ok(path) = std::str::from_utf8(&index[path_start..path_end]) else {
                return WorktreeState::Unknown;
            };
            if !is_safe_index_path(path) {
                return WorktreeState::Unknown;
            }

            match self.entry_matches_worktree(workspace_root, entry, path).await {
                IndexMatch::Clean => {}
                IndexMatch::Dirty => return WorktreeState::Dirty,
                IndexMatch::Unknown => return WorktreeState::Unknown,
            }

            offset = entry_start + align_index_entry_len(path_end - entry_start + 1);
            if offset > index.len() {
                return WorktreeState::Unknown;
            }
        }

        WorktreeState::Unknown
    }

    /// Whether one indexed file still looks the way the index recorded it.
    ///
    /// This is the same size-and-mtime comparison git itself uses to decide a file is unchanged
    /// without hashing it, which is why it is cheap and why it can only ever say "changed" or
    /// "looks untouched", never "identical".
    async fn entry_matches_worktree(&self, workspace_root: &Path, entry: &[u8], path: &str) -> IndexMatch {
        if entry.len() < GIT_INDEX_ENTRY_HEADER_BYTES {
            return IndexMatch::Unknown;
        }
        let (Some(mode), Some(indexed_seconds), Some(indexed_nanoseconds), Some(indexed_size)) = (
            be_u32(entry, 24),
            be_u32(entry, 8),
            be_u32(entry, 12),
            be_u32(entry, 36),
        ) else {
            return IndexMatch::Unknown;
        };
        if mode & 0o170000 != 0o100000 {
            return IndexMatch::Unknown;
        }

        let metadata = match self.entry(&workspace_root.join(path)).await {
            Entry::Present(metadata) => metadata,
            Entry::Missing => return IndexMatch::Dirty,
            Entry::Unreadable => return IndexMatch::Unknown,
        };
        if !metadata.is_file {
            return IndexMatch::Dirty;
        }
        if metadata.len != u64::from(indexed_size) {
            return IndexMatch::Dirty;
        }

        let Some(modified) = metadata.modified else {
            return IndexMatch::Unknown;
        };
        let Ok(since_epoch) = modified.duration_since(UNIX_EPOCH) else {
            return IndexMatch::Unknown;
        };
        let Ok(seconds) = u32::try_from(since_epoch.as_secs()) else {
            return IndexMatch::Unknown;
        };
        if seconds != indexed_seconds || since_epoch.subsec_nanos() != indexed_nanoseconds {
            return IndexMatch::Dirty;
        }
        IndexMatch::Clean
    }

    /// Reads at most `max_bytes`, refusing anything longer.
    ///
    /// Refusing matters: every caller here parses what comes back, and a truncated `HEAD` or
    /// `config` parses into a confident wrong answer where a refusal produces no answer at all.
    async fn read_small(&self, path: &Path, max_bytes: usize) -> Option<Vec<u8>> {
        let bytes = self.files.read_prefix(path, max_bytes.saturating_add(1)).await.ok()?;
        (bytes.len() <= max_bytes).then_some(bytes)
    }

    /// Reads at most `max_bytes` of text, refusing anything longer or not UTF-8.
    ///
    /// Refusing lands in behavior it already has, since every one of these reads is allowed to
    /// produce nothing.
    async fn read_small_text(&self, path: &Path, max_bytes: usize) -> Option<String> {
        String::from_utf8(self.read_small(path, max_bytes).await?).ok()
    }

    /// Describes the entry a name refers to, without following it.
    async fn entry(&self, path: &Path) -> Entry {
        match self.files.read_link(path).await {
            Ok(Some(_)) => return Entry::Present(LINK_METADATA),
            Ok(None) => {}
            Err(_) => return Entry::Unreadable,
        }
        match self.files.metadata(path).await {
            Ok(metadata) => Entry::Present(metadata),
            Err(FsError::NotFound(_)) => Entry::Missing,
            Err(_) => Entry::Unreadable,
        }
    }
}

/// What a name refers to, if anything.
///
/// `Unreadable` is separate from `Missing` because they lead to opposite answers: a name that
/// is not there proves something, and a name the runtime was refused proves nothing.
enum Entry {
    /// Something is there.
    Present(Metadata),
    /// Nothing is there.
    Missing,
    /// The host would not say.
    Unreadable,
}

/// What comparing one index entry against the worktree proved.
enum IndexMatch {
    /// The file still looks the way the index recorded it.
    Clean,
    /// The file is gone or no longer matches.
    Dirty,
    /// The comparison could not be made.
    Unknown,
}

/// How long the whole read has left.
///
/// One budget covers all the reads together, and it is checked between them rather than
/// enforced during them: nothing here can interrupt a read in progress, so the guarantee is
/// that runtime stops asking for more, not that any single answer arrives in time.
struct ReadBudget {
    started: Duration,
}

impl ReadBudget {
    /// Opens a budget at the current monotonic reading.
    fn start(clock: &Arc<dyn Clock>) -> Self {
        Self {
            started: clock.elapsed(),
        }
    }

    /// Whether more than [`GIT_READ_BUDGET`] has gone by.
    fn expired(&self, clock: &Arc<dyn Clock>) -> bool {
        clock.elapsed().saturating_sub(self.started) > GIT_READ_BUDGET
    }
}

/// Whether a path out of the index is one the runtime will go and stat.
///
/// An index is a file on disk like any other, and an entry naming `/etc/passwd` or climbing out
/// with `..` would send the stat somewhere the workspace never authorized. Refusing the entry
/// costs a "did not finish looking", which is the cheapest possible answer to give.
fn is_safe_index_path(path: &str) -> bool {
    if path.is_empty() || Path::new(path).is_absolute() {
        return false;
    }
    path.split('/')
        .all(|part| !part.is_empty() && part != "." && part != "..")
}

/// Rounds an index entry's length up to the eight-byte boundary git pads to.
const fn align_index_entry_len(len: usize) -> usize {
    (len + 7) & !7
}

/// A big-endian `u32` at a byte offset, when the bytes are there.
fn be_u32(bytes: &[u8], at: usize) -> Option<u32> {
    bytes
        .get(at..at + 4)
        .and_then(|slice| slice.try_into().ok())
        .map(u32::from_be_bytes)
}

/// A big-endian `u16` at a byte offset, when the bytes are there.
fn be_u16(bytes: &[u8], at: usize) -> Option<u16> {
    bytes
        .get(at..at + 2)
        .and_then(|slice| slice.try_into().ok())
        .map(u16::from_be_bytes)
}

#[cfg(test)]
mod tests;
