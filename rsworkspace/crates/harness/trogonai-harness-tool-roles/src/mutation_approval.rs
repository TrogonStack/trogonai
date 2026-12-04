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
}

impl ComponentMutationApproval {
    /// Seals what the host approved.
    #[must_use]
    pub fn new(approved: ApprovedMutation) -> Self {
        Self { approved }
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
        let WorkspaceChange::Write { target, bytes } = change else {
            return false;
        };
        if target.workspace_id != self.approved.workspace
            || target.relative_path != self.approved.path
            || bytes.len() != self.approved.bytes
            || ContentHash::of(bytes) != self.approved.after
        {
            return false;
        }
        match (&target.expected, self.approved.identity, self.approved.before) {
            (Precondition::Absent, None, None) => true,
            (Precondition::Matches(revision), Some(identity), Some(before)) => {
                revision.identity_bytes() == crate::workspace_files::encode_identity(&identity)
                    && revision.content_bytes() == *before.as_bytes()
            }
            _ => false,
        }
    }
}
