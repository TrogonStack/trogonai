use trogonai_harness_host::Metadata;

/// How long the whole git read may take before it gives up.
///
/// The budget covers the reads together, not each one: a turn that spends fifty milliseconds
/// learning the branch name has already spent too much, however it was divided up.
pub const GIT_READ_BUDGET: std::time::Duration = std::time::Duration::from_millis(50);

/// How much of a `.git` metadata file is read before it is refused.
///
/// `HEAD` and `commondir` hold one short line each.
pub const GIT_METADATA_FILE_BYTES: usize = 4096;

/// How much of `.git/config` is read before it is refused.
pub const GIT_CONFIG_FILE_BYTES: usize = 16 * 1024;

/// How large `.git/index` may be before the worktree is called unknown.
///
/// A repository with more than this in its index is one where the cheap dirty check was never
/// going to be cheap.
pub const GIT_INDEX_FILE_BYTES: u64 = 16 * 1024;

/// How many index entries are examined before the worktree is called unknown.
pub const GIT_INDEX_ENTRIES: u32 = 32;

/// How much of a detached `HEAD` is shown.
///
/// Twelve characters is enough to look a commit up and short enough to read.
pub const DETACHED_HEAD_PREFIX_LEN: usize = 12;

/// The only host these identities are recognized for.
///
/// A self-hosted Enterprise instance is deliberately not matched: the point of naming the
/// repository is that the tools which act on it know where to reach, and they only know this
/// one.
pub const GITHUB_HOST: &str = "github.com";

/// What names in `.git` mean the worktree is mid-operation.
///
/// Each one is a file or directory git writes while an operation is in flight, so its presence
/// proves the tree is not in a settled state without reading anything.
pub(super) const DIRTY_MARKERS: [&str; 5] = [
    "MERGE_HEAD",
    "CHERRY_PICK_HEAD",
    "REVERT_HEAD",
    "rebase-merge",
    "rebase-apply",
];

/// How many bytes of an index entry come before its path.
pub(super) const GIT_INDEX_ENTRY_HEADER_BYTES: usize = 62;

/// What a symlink looks like to a caller that will not follow it.
///
/// Neither a file nor a directory, which is what makes every caller here treat
/// it as the thing it is: not the file they were asking about.
pub(super) const LINK_METADATA: Metadata = Metadata {
    is_dir: false,
    is_file: false,
    len: 0,
    modified: None,
};
