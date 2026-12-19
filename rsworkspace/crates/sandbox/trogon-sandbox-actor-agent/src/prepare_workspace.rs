use serde::{Deserialize, Serialize};
use trogon_sandbox_contract::{DispatchAttemptId, LeaseId, LeaseRequestKey};
use trogon_sandbox_workspace_index::IndexWitness;

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspacePreparationScope {
    pub lease_id: LeaseId,
    pub attempt_id: DispatchAttemptId,
    pub reservation: LeaseRequestKey,
}

#[derive(Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareWorkspace<'a> {
    pub scope: WorkspacePreparationScope,
    pub index: &'a IndexWitness,
}

#[cfg(all(target_os = "macos", feature = "native-workspace"))]
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IncomingWorkspacePreparation {
    pub(crate) scope: WorkspacePreparationScope,
    pub(crate) index: IndexWitness,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PreparedWorkspace {
    pub scope: WorkspacePreparationScope,
    pub seeded_index: bool,
}
