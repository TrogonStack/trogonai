//! The terminal's bookkeeping for the changes a turn stages with the host.
//!
//! Staging, committing and the wire conversions are shared with the core
//! component in [`crate::retained_mutation`].
use crate::bindings::trogonstack::trogonai::host_tools;
use crate::constants::MAX_PENDING;
use crate::retained_mutation::stage;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use trogonai_harness_contracts::mutation::{MutationInput, ResolutionFailure, ResolvedFileMutationTargets};
use trogonai_harness_contracts::{RetainedMutation, ToolError};
use trogonai_harness_permissions::mutation::PreparedMutationTargets;
use trogonai_harness_types::ToolCallId;
use trogonai_harness_workspace::WorkspaceRoot;

/// The host's proofs of the changes this turn staged, read back by preparation.
///
/// The terminal holds no directory of the workspace, so the only proof an
/// existing file can have is the one the host made when it staged the change.
#[derive(Default)]
pub(crate) struct Projections(Mutex<Vec<Projection>>);
struct Projection {
    call: ToolCallId,
    root: WorkspaceRoot,
    input: MutationInput,
    proof: ResolvedFileMutationTargets,
}
impl PreparedMutationTargets for Projections {
    fn resolve(
        &self,
        root: &WorkspaceRoot,
        input: &MutationInput,
    ) -> Result<ResolvedFileMutationTargets, ResolutionFailure> {
        self.0
            .lock()
            .map_err(|_| ResolutionFailure::FilesystemUnavailable)?
            .iter()
            .rev()
            .find(|entry| &entry.root == root && &entry.input == input)
            .map(|entry| entry.proof.clone())
            .ok_or(ResolutionFailure::StateChanged)
    }
}

/// The changes one turn has staged with the host and not yet handed on.
///
/// A change is staged when its call is validated, before preparation, so the
/// host's proof is what preparation reads. The dispatcher later takes it from
/// here as the call's retained change, instead of staging it a second time.
#[derive(Default)]
pub(crate) struct Mutations {
    pub(crate) projections: Arc<Projections>,
    staged: RefCell<BTreeMap<ToolCallId, RetainedMutation>>,
}
impl Mutations {
    /// Stages `call`'s change with the host and records the host's proof of it.
    pub(crate) async fn stage(
        &self,
        request: host_tools::ToolCall,
        root: WorkspaceRoot,
        input: MutationInput,
        session: trogonai_harness_types::SessionId,
        invocation: trogonai_harness_contracts::AdmittedToolInvocation,
    ) -> Result<(), ToolError> {
        let id = ToolCallId::new(&request.id).map_err(|e| ToolError::Failed(e.to_string()))?;
        if self.staged.borrow().contains_key(&id) {
            return Err(ToolError::Denied(
                "file mutation call identity was already staged".into(),
            ));
        }
        if self.staged.borrow().len() >= MAX_PENDING {
            return Err(ToolError::Denied("too many retained file mutations".into()));
        }
        let retained = stage(id.clone(), request, session, invocation)
            .await?
            .ok_or_else(|| ToolError::Denied("the host does not stage this file mutation".into()))?;
        if retained.0.proof().anchor_path()
            != root
                .as_path()
                .to_str()
                .ok_or_else(|| ToolError::Failed("invalid workspace root".into()))?
        {
            return Err(ToolError::Denied(
                "the host mutation belongs to a different workspace".into(),
            ));
        }
        self.projections
            .0
            .lock()
            .map_err(|_| ToolError::Failed("mutation projections unavailable".into()))?
            .push(Projection {
                call: id.clone(),
                root,
                input,
                proof: retained.0.proof().clone(),
            });
        self.staged.borrow_mut().insert(id, retained);
        Ok(())
    }

    /// Hands over the change staged for `call`, once.
    pub(crate) fn take(&self, call: &ToolCallId) -> Option<RetainedMutation> {
        if let Ok(mut projections) = self.projections.0.lock() {
            projections.retain(|entry| &entry.call != call);
        }
        self.staged.borrow_mut().remove(call)
    }
}
