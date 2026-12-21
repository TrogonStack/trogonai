//! The approval a staged component mutation is held to.

use std::path::PathBuf;

use trogonai_harness_contracts::MutationApprover;
use trogonai_harness_types::{ContentHash, FileIdentity};

use crate::workspace_files::{Precondition, WorkspaceChange};

/// Workspace selected by the trusted tool admission service, never by a guest path.
#[derive(Clone)]
pub struct MutationWorkspace {
    /// Opaque workspace identity admitted to the invocation.
    pub id: String,
    /// Host-owned canonical workspace root.
    pub root: PathBuf,
    /// The directory tree the root lives in: this machine's filesystem, or
    /// the embedding's own when it serves the workspace.
    pub directories: std::sync::Arc<dyn trogonai_harness_host::DirectoryTree>,
}

impl std::fmt::Debug for MutationWorkspace {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MutationWorkspace")
            .field("id", &self.id)
            .field("root", &self.root)
            .finish_non_exhaustive()
    }
}

/// Two workspaces are the same when they share an id and a root. The tree is
/// how the root is reached, which one host does not vary between calls.
impl PartialEq for MutationWorkspace {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.root == other.root
    }
}

impl Eq for MutationWorkspace {}

/// What a host read from its own retained preview when it approved a change.
///
/// Every field comes from the host's preview of the staged change. A caller
/// that fills one from guest input defeats the approval.
#[derive(Debug)]
pub struct ApprovedMutation {
    /// The admitted workspace the change lands in.
    pub workspace: String,
    /// The approved file, workspace-relative.
    pub path: String,
    /// The identity of the workspace root the target was resolved under.
    pub anchor: FileIdentity,
    /// The deepest directory that exists above the target.
    pub parent: FileIdentity,
    /// The deepest directory the change creates, workspace-relative, when its
    /// parents are missing; `parent` is then the deepest one that exists.
    pub created_directory: Option<String>,
    /// The file being replaced, when there is one.
    pub identity: Option<FileIdentity>,
    /// The content being replaced, when there is some.
    pub before: Option<ContentHash>,
    /// The content the change writes.
    pub after: ContentHash,
    /// How many bytes the change writes.
    pub bytes: usize,
    /// Who approved the change.
    pub approver: MutationApprover,
}

/// A sealed approval issued from a retained host preview, never guest input.
#[derive(Debug)]
pub struct ComponentMutationApproval {
    approved: ApprovedMutation,
    write_staged: std::sync::atomic::AtomicBool,
    directory_created: std::sync::atomic::AtomicBool,
    refused_changed: std::sync::atomic::AtomicBool,
}

impl ComponentMutationApproval {
    /// Seals what the host approved.
    #[must_use]
    pub fn new(approved: ApprovedMutation) -> Self {
        Self {
            approved,
            write_staged: std::sync::atomic::AtomicBool::new(false),
            directory_created: std::sync::atomic::AtomicBool::new(false),
            refused_changed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Who approved the change.
    #[must_use]
    pub fn approver(&self) -> &MutationApprover {
        &self.approved.approver
    }

    /// The admitted workspace the change lands in.
    #[must_use]
    pub fn workspace(&self) -> &str {
        &self.approved.workspace
    }

    /// The identity of the workspace root the target was resolved under.
    #[must_use]
    pub fn anchor(&self) -> FileIdentity {
        self.approved.anchor
    }

    /// The deepest directory that existed above the target at approval.
    #[must_use]
    pub fn parent(&self) -> FileIdentity {
        self.approved.parent
    }

    /// The deepest directory the change creates, when its parents are missing.
    #[must_use]
    pub fn created_directory(&self) -> Option<&str> {
        self.approved.created_directory.as_deref()
    }

    /// Whether `change` creates exactly the missing directories this change
    /// was approved with, and nothing else.
    #[must_use]
    pub fn matches_directory(&self, change: &WorkspaceChange) -> bool {
        let WorkspaceChange::CreateDirectory { target, parents } = change else {
            return false;
        };
        *parents
            && target.workspace_id == self.approved.workspace
            && Some(target.relative_path.as_str()) == self.approved.created_directory.as_deref()
            && matches!(target.expected, Precondition::Absent)
    }

    /// Whether `change` writes exactly the content this approval was issued
    /// for, to the approved path, over the file it was previewed against.
    #[must_use]
    pub fn matches(&self, change: &WorkspaceChange) -> bool {
        self.check(change) == ApprovalCheck::Matches
    }

    /// How `change` stands against this approval.
    ///
    /// A write to the approved path over a file other than the one previewed
    /// is [`ApprovalCheck::Changed`]: the file changed after approval, which
    /// the component should be told apart from a change nobody approved.
    #[must_use]
    pub fn check(&self, change: &WorkspaceChange) -> ApprovalCheck {
        let WorkspaceChange::Write { target, bytes } = change else {
            return ApprovalCheck::Different;
        };
        if target.workspace_id != self.approved.workspace || target.relative_path != self.approved.path {
            return ApprovalCheck::Different;
        }
        let over_approved_file = match (&target.expected, self.approved.identity, self.approved.before) {
            (Precondition::Absent, None, None) => true,
            (Precondition::Matches(revision), Some(identity), Some(before)) => {
                revision.identity_bytes() == crate::workspace_files::encode_identity(&identity)
                    && revision.content_bytes() == *before.as_bytes()
            }
            _ => false,
        };
        if !over_approved_file {
            return ApprovalCheck::Changed;
        }
        if bytes.len() == self.approved.bytes && ContentHash::of(bytes) == self.approved.after {
            ApprovalCheck::Matches
        } else {
            ApprovalCheck::Different
        }
    }

    /// Records that the component's write was accepted for staging, so a
    /// failure after it can no longer be taken for a change nothing began.
    pub(crate) fn note_write_staged(&self) {
        self.write_staged.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the component staged the approved write, which is the only
    /// way it can reach the file.
    #[must_use]
    pub fn write_staged(&self) -> bool {
        self.write_staged.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records that the component began creating the approved directory
    /// chain, which stays on disk whatever happens to the write after it.
    pub(crate) fn note_directory_created(&self) {
        self.directory_created.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether the component created the approved directory chain, so a
    /// failure before its write still left that directory behind.
    #[must_use]
    pub fn directory_created(&self) -> bool {
        self.directory_created.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Records that a write was refused because the file is not the one
    /// previewed.
    pub(crate) fn note_changed(&self) {
        self.refused_changed.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Whether a write was refused because the file is not the one previewed.
    #[must_use]
    pub fn refused_changed(&self) -> bool {
        self.refused_changed.load(std::sync::atomic::Ordering::Acquire)
    }
}

/// How a staged change stands against its approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalCheck {
    /// It is the change that was approved.
    Matches,
    /// It writes the approved path over a file other than the one previewed.
    Changed,
    /// It is not the approved change.
    Different,
}
