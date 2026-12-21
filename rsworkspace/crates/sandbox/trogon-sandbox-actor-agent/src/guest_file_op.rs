use std::path::PathBuf;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use trogon_sandbox_contract::{FileOpRequest, FileOpResponse, LeaseError};
use trogon_sandbox_file_ops::{FsRoot, SandboxPrefix};

use crate::AgentState;

pub(crate) async fn execute(
    State(state): State<Arc<AgentState>>,
    Json(request): Json<FileOpRequest>,
) -> Json<FileOpResponse> {
    let binding = match state.binding.resolve(&request.lease_id).await {
        Ok(binding) => binding,
        Err(error) => return Json(FileOpResponse::Denied(error.into())),
    };
    if request.as_user.is_some() {
        return Json(FileOpResponse::Unsupported {
            message: "structured guest file operations run as the lease user".into(),
        });
    }
    let directory = PathBuf::from(binding.working_dir.as_deref().unwrap_or("/workspace"));
    let result = tokio::task::spawn_blocking(move || {
        let name = directory
            .to_str()
            .ok_or_else(|| "workspace path must be UTF-8".to_owned())?;
        let prefix = name.parse::<SandboxPrefix>().map_err(|e| e.to_string())?;
        let root = FsRoot::new(&directory, Some(prefix)).map_err(|e| e.to_string())?;
        Ok::<_, String>(root.execute(&request.op))
    })
    .await;
    Json(match result {
        Ok(Ok(reply)) => reply,
        Ok(Err(message)) => FileOpResponse::Denied(LeaseError::Backend { message }),
        Err(_) => FileOpResponse::Denied(LeaseError::Backend {
            message: "guest file operation interrupted".into(),
        }),
    })
}
