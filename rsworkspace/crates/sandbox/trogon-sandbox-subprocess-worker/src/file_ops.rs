//! Structured file operations over the host side of each lease's `/workspace`.
//!
//! The workspace directory is bind-mounted into the sandbox, so the worker serves the
//! `file_op` verb straight from the host directory through [`trogon_sandbox_file_ops::FsRoot`],
//! confined to that directory. Only the workspace is reachable: other sandbox paths (system
//! directories, extra mounts) are not visible to the worker and answer `InvalidPath`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use tokio_util::sync::CancellationToken;
use tokio_util::task::{TaskTracker, task_tracker::TaskTrackerToken};
use trogon_sandbox_contract::{
    FileContentHashing, FileOp, FileOpErrorKind, FileOpRequest, FileOpResponse, FileRecursion, LeaseId,
};
use trogon_sandbox_file_ops::{FileOpError, FsRoot, Manifest, ManifestSource, SandboxPrefix, Tracking};

use crate::constants::SANDBOX_WORKSPACE_PATH;

pub(crate) struct Workspace {
    root: PathBuf,
    readonly: bool,
    tracking_key: String,
    tracking: Arc<Tracking>,
    tasks: TaskTracker,
    stop: CancellationToken,
}

impl Workspace {
    fn close(&self) {
        self.tasks.close();
        self.stop.cancel();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.tracking.forget(&self.tracking_key);
    }
}

/// Host workspace directories of the leases this worker is running.
#[derive(Clone, Default)]
pub struct WorkspaceRegistry {
    leases: Arc<Mutex<HashMap<String, Arc<Workspace>>>>,
    tracking: Arc<Tracking>,
}

impl std::fmt::Debug for WorkspaceRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceRegistry").finish_non_exhaustive()
    }
}

/// A workspace seen through its host directory, for checkpoints and watches.
struct HostSource<'a> {
    workspace: &'a Arc<Workspace>,
    admitted: &'a Arc<TaskTrackerToken>,
}

fn workspace_fs(root: &std::path::Path) -> Result<FsRoot, FileOpError> {
    let unavailable =
        |e: &dyn std::fmt::Display| FileOpError::failed(FileOpErrorKind::Io, format!("workspace is unavailable: {e}"));
    let prefix = SandboxPrefix::new(SANDBOX_WORKSPACE_PATH).map_err(|e| unavailable(&e))?;
    FsRoot::new(root, Some(prefix)).map_err(|e| unavailable(&e))
}

impl ManifestSource for HostSource<'_> {
    async fn manifest(
        &self,
        path: &str,
        recursion: FileRecursion,
        hashing: FileContentHashing,
    ) -> Result<Manifest, FileOpError> {
        let workspace = self.workspace.clone();
        let admitted = self.admitted.clone();
        let path = path.to_string();
        tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            workspace_fs(&workspace.root)?.manifest(&path, recursion, hashing)
        })
        .await
        .unwrap_or_else(|e| {
            Err(FileOpError::failed(
                FileOpErrorKind::Io,
                format!("file tracking task failed: {e}"),
            ))
        })
    }
}

fn mutates(op: &FileOp) -> bool {
    matches!(
        op,
        FileOp::Write { .. }
            | FileOp::Edit { .. }
            | FileOp::Remove { .. }
            | FileOp::Mkdir { .. }
            | FileOp::Rename { .. }
            | FileOp::ArchivePut { .. }
    )
}

impl WorkspaceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn leases(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Workspace>>> {
        self.leases.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn insert(&self, lease_id: &LeaseId, root: PathBuf, readonly: bool) {
        self.register(lease_id, root, readonly);
    }

    pub(crate) fn register(&self, lease_id: &LeaseId, root: PathBuf, readonly: bool) -> Arc<Workspace> {
        // The tree as it stands now is what `changes` without a checkpoint compares against.
        // A workspace too large to track has no such baseline and `changes` asks for a
        // checkpoint instead.
        let baseline = workspace_fs(&root).and_then(|fs| {
            fs.manifest(
                SANDBOX_WORKSPACE_PATH,
                FileRecursion::Recursive,
                FileContentHashing::default(),
            )
        });
        let workspace = Arc::new(Workspace {
            root,
            readonly,
            tracking_key: uuid::Uuid::now_v7().simple().to_string(),
            tracking: self.tracking.clone(),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        });
        if let Ok(manifest) = baseline {
            self.tracking
                .set_start_baseline(&workspace.tracking_key, SANDBOX_WORKSPACE_PATH, manifest);
        }
        let replaced = self.leases().insert(lease_id.to_string(), workspace.clone());
        if let Some(replaced) = replaced {
            replaced.close();
        }
        workspace
    }

    pub fn remove(&self, lease_id: &LeaseId) {
        let removed = self.leases().remove(lease_id.as_str());
        if let Some(removed) = removed {
            removed.close();
        }
    }

    pub(crate) async fn retire(&self, lease_id: &LeaseId, workspace: &Arc<Workspace>) {
        {
            let mut leases = self.leases();
            if leases
                .get(lease_id.as_str())
                .is_some_and(|current| Arc::ptr_eq(current, workspace))
            {
                leases.remove(lease_id.as_str());
            }
        }
        workspace.close();
        workspace.tasks.wait().await;
    }

    /// Watch overflows recorded since the last call, as evidence subjects and records.
    pub fn take_overflow_evidence(
        &self,
        lease_id: &LeaseId,
    ) -> Vec<(String, trogon_sandbox_contract::FileWatchOverflowEvidence)> {
        let workspace = self.leases().get(lease_id.as_str()).cloned();
        workspace
            .map(|workspace| self.tracking.take_overflow_evidence(&workspace.tracking_key, lease_id))
            .unwrap_or_default()
    }

    pub fn contains(&self, lease_id: &LeaseId) -> bool {
        self.leases().contains_key(lease_id.as_str())
    }

    /// Runs the operation for a lease this worker owns. `None` means the lease is not
    /// here, and the caller stays silent so the worker that owns it answers.
    pub async fn execute(&self, request: &FileOpRequest) -> Option<FileOpResponse> {
        let (workspace, admitted) = {
            let leases = self.leases();
            let workspace = leases.get(request.lease_id.as_str())?.clone();
            let admitted = Arc::new(workspace.tasks.token());
            (workspace, admitted)
        };
        if request.as_user.is_some() {
            return Some(FileOpResponse::Unsupported {
                message: "the subprocess provider has no per-lease users, so a file operation cannot run as one"
                    .to_string(),
            });
        }
        if workspace.readonly && mutates(&request.op) {
            return Some(FileOpResponse::Failed {
                kind: FileOpErrorKind::PermissionDenied,
                message: "the workspace is mounted read-only".to_string(),
            });
        }
        let source = HostSource {
            workspace: &workspace,
            admitted: &admitted,
        };
        let tracking = tokio::select! {
            biased;
            _ = workspace.stop.cancelled() => return Some(FileOpResponse::Failed {
                kind: FileOpErrorKind::Io,
                message: "the workspace lease ended".to_owned(),
            }),
            reply = self.tracking.serve(&workspace.tracking_key, &request.op, &source) => reply,
        };
        if let Some(reply) = tracking {
            return Some(reply);
        }
        let op = request.op.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            let _admitted = admitted;
            match workspace_fs(&workspace.root) {
                Ok(root) => root.execute(&op),
                Err(e) => e.into(),
            }
        })
        .await;
        Some(outcome.unwrap_or_else(|e| FileOpResponse::Failed {
            kind: FileOpErrorKind::Io,
            message: format!("file operation task failed: {e}"),
        }))
    }
}

#[cfg(test)]
mod tests;
