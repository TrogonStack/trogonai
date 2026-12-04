use std::io;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use trogon_sandbox_workspace_index::seed_index;

use crate::prepare_workspace::IncomingWorkspacePreparation;
use crate::{AgentState, PreparedWorkspace};

pub(crate) async fn prepare(
    State(state): State<Arc<AgentState>>,
    Json(request): Json<IncomingWorkspacePreparation>,
) -> Result<Json<PreparedWorkspace>, StatusCode> {
    let startup = state
        .binding
        .prepare_workspace(&request.scope.lease_id)
        .await
        .ok_or(StatusCode::CONFLICT)?;
    tokio::task::spawn_blocking(move || {
        // Keep the guest unbound even if the HTTP caller drops the request.
        let _startup = startup;
        mount_workspace().map_err(|error| {
            tracing::warn!(%error, "could not mount the managed workspace");
            StatusCode::INTERNAL_SERVER_ERROR
        })?;
        let seeded_index = match seed_index(Path::new("/workspace"), &request.index) {
            Ok(()) => true,
            Err(error) => {
                tracing::info!(%error, "managed workspace will use Git's normal index refresh");
                false
            }
        };
        Ok(Json(PreparedWorkspace {
            scope: request.scope,
            seeded_index,
        }))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
}

fn mount_workspace() -> io::Result<()> {
    match std::fs::symlink_metadata("/workspace") {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => return Err(io::Error::other("guest workspace mount point is not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::fs::create_dir("/workspace")?,
        Err(error) => return Err(error),
    }
    checked_command("/sbin/mount", &["-t", "virtiofs", "workspace", "/workspace"])?;
    checked_command("/bin/sysctl", &["-w", "vfs.generic.virtiofs.entry_cache=0"])
}

fn checked_command(binary: &str, args: &[&str]) -> io::Result<()> {
    let status = Command::new(binary)
        .args(args)
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!("{binary} exited with {status}")))
    }
}
