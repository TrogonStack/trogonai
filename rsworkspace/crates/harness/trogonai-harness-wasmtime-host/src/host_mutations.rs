//! The `host-mutations` WIT glue over the shared staged-change service.
//!
//! Staging, approval, the commit-start rechecks, and the sealed approval a
//! component is held to live in `trogonai-harness-tool-roles`, where a native
//! host reuses them. This module keeps only what the guest sees: the resource
//! table, the WIT values, and how a refusal is spelled on the wire.
#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use std::sync::Arc;

use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, PermissionTargetKind, ResolvedFileMutationTargets, TraversalState,
};
use trogonai_harness_contracts::{MutationApprover, Rationale, Risk};
use trogonai_harness_text::PreviewRow;
use trogonai_harness_tool_roles::staged_mutation::{
    MutationAdmission, StageRequest, StagedChange, StagedCommit, StagedMutationError, StagedMutations, changes_files,
};
use trogonai_harness_tool_roles::{CapabilityAuthority, InvocationRegistry};
use trogonai_harness_types::{FileIdentity, FileKind};
use wasmtime::component::{Accessor, HasSelf, Resource, ResourceTable};

use crate::core::trogonstack::trogonai::{host_mutations as wit, host_tools};
use crate::core::trogonstack::trogonai_tool::types::HostReplayPolicy;
pub use trogonai_harness_tool_roles::mutation_approval::{ComponentMutationApproval, MutationWorkspace};

use crate::{HostPolicy, HostState};
use host_tools::{Definition, ToolCall, ToolError};

type Data = HasSelf<HostState>;

/// Bounded resource table for pending and settled one-call mutations.
#[derive(Default)]
pub(crate) struct MutationResources {
    table: ResourceTable,
    staged: StagedMutations,
}

struct Mutation {
    request: ToolCall,
    /// Taken out while its commit starts, because that start walks the
    /// workspace off the store and so cannot hold the store borrowed.
    staged: Option<StagedChange>,
    preview: wit::Preview,
    /// What every later commit answers once the change has settled.
    outcome: Option<Box<wit::Publication>>,
    cleanup: Vec<wit::CleanupResidue>,
}

enum ComponentCommit {
    Immediate(Box<wit::Publication>),
    Running(futures_util::future::BoxFuture<'static, wit::Publication>),
}

/// What staging a guest's call needs once the store is let go.
struct Staging {
    request: ToolCall,
    policy: Arc<dyn HostPolicy>,
    service: StagedMutations,
    invocations: InvocationRegistry,
    authority: CapabilityAuthority,
}

impl Staging {
    /// Stages the call; its workspace walk runs on the blocking pool.
    async fn stage(&self) -> Result<StagedChange, ToolError> {
        let request = &self.request;
        self.service
            .stage(
                &Admission {
                    policy: self.policy.as_ref(),
                    request,
                },
                &self.invocations,
                &self.authority,
                StageRequest {
                    session_id: request.session_id.clone(),
                    turn_id: request.turn_id,
                    id: request.id.clone(),
                    name: request.name.clone(),
                    input_json: request.input_json.clone(),
                    workspace_ids: request.workspace_ids.clone(),
                    input_byte_length: request.input_byte_length,
                    max_result_bytes: request.max_result_bytes,
                    deadline_after: request.deadline_after_nanos.map(std::time::Duration::from_nanos),
                },
            )
            .await
            .map_err(tool_error)
    }
}

/// A commit whose change was taken out of the table to be started.
struct Starting {
    staged: StagedChange,
    request: ToolCall,
    policy: Arc<dyn HostPolicy>,
    authority: CapabilityAuthority,
}

impl Starting {
    /// Starts the commit; its workspace walk runs on the blocking pool.
    async fn begin(&mut self) -> Result<StagedCommit, StagedMutationError> {
        let admission = Admission {
            policy: self.policy.as_ref(),
            request: &self.request,
        };
        self.staged.begin_commit(&admission, &self.authority).await
    }
}

enum CommitStart {
    Settled(Box<wit::Publication>),
    Starting(Box<Starting>),
}

/// The host policy, asked about one guest call.
struct Admission<'a> {
    policy: &'a dyn HostPolicy,
    request: &'a ToolCall,
}

impl MutationAdmission for Admission<'_> {
    fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
        self.policy.list_tools().map_err(staged_error)
    }

    fn requires_mutation_resource(&self, name: &str) -> bool {
        self.policy.requires_mutation_resource(name)
    }

    fn mutation_workspace(&self, _name: &str) -> Result<MutationWorkspace, StagedMutationError> {
        self.policy
            .component_mutation_workspace(self.request)
            .map_err(staged_error)
    }

    fn accepts_mutation_approval(&self, approver: &MutationApprover) -> bool {
        self.policy.accepts_mutation_approval(approver)
    }
}

/// Whether `name` is a file tool the policy lists, which no direct call may run.
pub(crate) fn is_file_tool(policy: &dyn HostPolicy, name: &str) -> bool {
    struct Listed<'a>(&'a dyn HostPolicy);
    impl MutationAdmission for Listed<'_> {
        fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
            self.0.list_tools().map_err(staged_error)
        }
        fn requires_mutation_resource(&self, name: &str) -> bool {
            self.0.requires_mutation_resource(name)
        }
        fn mutation_workspace(&self, _name: &str) -> Result<MutationWorkspace, StagedMutationError> {
            Err(StagedMutationError::Denied)
        }
    }
    changes_files(&Listed(policy), name)
}

fn staged_error(error: ToolError) -> StagedMutationError {
    match error {
        ToolError::Unavailable => StagedMutationError::Unavailable,
        ToolError::InvalidRequest => StagedMutationError::InvalidRequest,
        ToolError::Denied => StagedMutationError::Denied,
        ToolError::Cancelled => StagedMutationError::Cancelled,
        ToolError::Deadline => StagedMutationError::Deadline,
        ToolError::Failed => StagedMutationError::Failed,
    }
}

fn tool_error(error: StagedMutationError) -> ToolError {
    match error {
        StagedMutationError::Unavailable => ToolError::Unavailable,
        StagedMutationError::InvalidRequest | StagedMutationError::Refused(_) => ToolError::InvalidRequest,
        StagedMutationError::Denied => ToolError::Denied,
        StagedMutationError::Cancelled => ToolError::Cancelled,
        StagedMutationError::Deadline => ToolError::Deadline,
        StagedMutationError::Stale | StagedMutationError::Failed => ToolError::Failed,
    }
}

fn preview_to_wit(staged: &StagedChange) -> Result<wit::Preview, ToolError> {
    let preview = staged.preview();
    Ok(wit::Preview {
        proof: proof_to_wit(staged.proof()),
        display_path: preview.path().as_str().to_owned(),
        basename_start: preview.path().basename_start() as u32,
        path_truncated: preview.path().source_truncated(),
        rows: preview.lines().iter().map(row_to_wit).collect(),
        additions: u32::try_from(preview.summary().additions).map_err(|_| ToolError::Failed)?,
        deletions: u32::try_from(preview.summary().deletions).map_err(|_| ToolError::Failed)?,
        truncated: preview.summary().truncated,
        before_sha256: staged.before_hash().map(|hash| hash.as_bytes().to_vec()),
        after_sha256: staged.after_hash().as_bytes().to_vec(),
        after_bytes: staged.after_bytes() as u64,
    })
}

impl HostState {
    fn mutation(&mut self, resource: &Resource<wit::StagedMutation>) -> Result<&mut Mutation, ToolError> {
        self.mutation_resources
            .table
            .get_mut(&Resource::<Mutation>::new_borrow(resource.rep()))
            .map_err(|_| ToolError::Denied)
    }

    /// Stages a declared file tool using the same host invocation replay ledger.
    ///
    /// # Errors
    ///
    /// Returns why the call cannot be staged.
    pub async fn stage_host_mutation(&mut self, request: ToolCall) -> Result<Resource<wit::StagedMutation>, ToolError> {
        let staging = self.staging(request)?;
        let staged = staging.stage().await;
        self.retain_mutation(staging.request, staged)
    }

    fn staging(&self, request: ToolCall) -> Result<Staging, ToolError> {
        if request.cancelled {
            return Err(ToolError::Cancelled);
        }
        if !request.metadata.is_empty() || request.replay_policy != HostReplayPolicy::Never {
            return Err(ToolError::InvalidRequest);
        }
        Ok(Staging {
            request,
            policy: Arc::clone(&self.policy),
            service: self.mutation_resources.staged.clone(),
            invocations: self.invocations.clone(),
            authority: self.authority.clone(),
        })
    }

    fn retain_mutation(
        &mut self,
        request: ToolCall,
        staged: Result<StagedChange, ToolError>,
    ) -> Result<Resource<wit::StagedMutation>, ToolError> {
        let staged = staged?;
        let preview = preview_to_wit(&staged)?;
        let resource = self
            .mutation_resources
            .table
            .push(Mutation {
                request,
                staged: Some(staged),
                preview,
                outcome: None,
                cleanup: Vec::new(),
            })
            .map_err(|_| ToolError::Failed)?;
        Ok(Resource::new_own(resource.rep()))
    }

    /// Takes the change out of the table to start its commit, unless it
    /// already settled.
    fn take_for_commit(&mut self, resource: &Resource<wit::StagedMutation>) -> CommitStart {
        let authority = self.authority.clone();
        let policy = Arc::clone(&self.policy);
        let mutation = match self.mutation(resource) {
            Ok(mutation) => mutation,
            Err(error) => return CommitStart::Settled(Box::new(wit::Publication::NotApplied(error))),
        };
        if let Some(outcome) = &mutation.outcome {
            return CommitStart::Settled(outcome.clone());
        }
        let Some(staged) = mutation.staged.take() else {
            return CommitStart::Settled(Box::new(wit::Publication::NotApplied(ToolError::Denied)));
        };
        // Until the start settles, a second commit learns only that this one
        // started and may have changed the file.
        mutation.outcome = Some(Box::new(wit::Publication::Indeterminate(ToolError::Failed)));
        CommitStart::Starting(Box::new(Starting {
            staged,
            request: mutation.request.clone(),
            policy,
            authority,
        }))
    }

    /// Puts the change back and runs the component under what its start
    /// handed out, or records why it did not start.
    fn run_component_mutation(
        &mut self,
        resource: &Resource<wit::StagedMutation>,
        starting: Starting,
        commit: Result<StagedCommit, StagedMutationError>,
    ) -> ComponentCommit {
        let Starting {
            staged,
            request,
            policy,
            authority,
        } = starting;
        let mutation = match self.mutation(resource) {
            Ok(mutation) => mutation,
            Err(error) => return ComponentCommit::Immediate(Box::new(wit::Publication::NotApplied(error))),
        };
        mutation.staged = Some(staged);
        let commit = match commit {
            Ok(commit) => commit,
            Err(error) => {
                let outcome = wit::Publication::NotApplied(tool_error(error));
                mutation.outcome = Some(Box::new(outcome.clone()));
                return ComponentCommit::Immediate(Box::new(outcome));
            }
        };
        ComponentCommit::Running(Box::pin(async move {
            let expected = request.id.clone();
            let maximum = request.max_result_bytes;
            let outcome = policy
                .call_staged_component_mutation(request, commit.context(), commit.approval())
                .await;
            if let Err(error) = commit.still_live(&authority) {
                return wit::Publication::Indeterminate(tool_error(error));
            }
            match outcome {
                Ok(result)
                    if result.call_id == expected
                        && crate::validated_tool_result_bytes(&result).is_some_and(|bytes| bytes <= maximum) =>
                {
                    wit::Publication::Applied(result)
                }
                Ok(_) => wit::Publication::Indeterminate(ToolError::Failed),
                Err(error) => wit::Publication::Indeterminate(error),
            }
        }))
    }
}

/// Who a guest says approved a staged change, checked before the host acts on it.
///
/// A reviewer's approval carries the reviewer's own reason, bounded exactly as a
/// verdict's is, so a guest cannot pass off an empty or unbounded one.
fn approver_from_wit(by: wit::Approval) -> Result<MutationApprover, ToolError> {
    Ok(match by {
        wit::Approval::PersonOnce => MutationApprover::PersonOnce,
        wit::Approval::PersonAlways => MutationApprover::PersonAlways,
        wit::Approval::Rule => MutationApprover::Rule,
        wit::Approval::Reviewer(review) => MutationApprover::Reviewer {
            risk: match review.risk {
                wit::ReviewRisk::Low => Risk::Low,
                wit::ReviewRisk::Medium => Risk::Medium,
                wit::ReviewRisk::High => Risk::High,
                wit::ReviewRisk::Critical => Risk::Critical,
            },
            rationale: Rationale::try_from(review.rationale).map_err(|_| ToolError::InvalidRequest)?,
        },
    })
}

impl wit::Host for HostState {
    fn required(&mut self, name: String) -> bool {
        self.policy.requires_mutation_resource(&name) || is_file_tool(self.policy.as_ref(), &name)
    }
}
impl wit::HostStagedMutation for HostState {
    fn preview(&mut self, resource: Resource<wit::StagedMutation>) -> Result<wit::Preview, ToolError> {
        let policy = Arc::clone(&self.policy);
        let authority = self.authority.clone();
        let mutation = self.mutation(&resource)?;
        let admission = Admission {
            policy: policy.as_ref(),
            request: &mutation.request,
        };
        mutation
            .staged
            .as_ref()
            .ok_or(ToolError::Denied)?
            .check(&admission, &authority)
            .map_err(tool_error)?;
        Ok(mutation.preview.clone())
    }
    fn approve(&mut self, resource: Resource<wit::StagedMutation>, by: wit::Approval) -> Result<(), ToolError> {
        let approver = approver_from_wit(by)?;
        let policy = Arc::clone(&self.policy);
        let authority = self.authority.clone();
        let mutation = self.mutation(&resource)?;
        let admission = Admission {
            policy: policy.as_ref(),
            request: &mutation.request,
        };
        mutation
            .staged
            .as_mut()
            .ok_or(ToolError::Denied)?
            .approve(&admission, &authority, approver)
            .map_err(tool_error)
    }
    fn cancel(&mut self, resource: Resource<wit::StagedMutation>) {
        if let Ok(mutation) = self.mutation(&resource)
            && mutation.staged.as_mut().is_some_and(StagedChange::cancel)
        {
            mutation.outcome = Some(Box::new(wit::Publication::NotApplied(ToolError::Cancelled)));
        }
    }
    fn cleanup(&mut self, resource: Resource<wit::StagedMutation>) -> Vec<wit::CleanupResidue> {
        self.mutation(&resource)
            .map(|mutation| mutation.cleanup.clone())
            .unwrap_or_default()
    }
    fn drop(&mut self, resource: Resource<wit::StagedMutation>) -> wasmtime::Result<()> {
        // Dropping the change frees its place in the retention bound.
        self.mutation_resources
            .table
            .delete(Resource::<Mutation>::new_own(resource.rep()))?;
        Ok(())
    }
}
impl wit::HostWithStore<HostState> for Data {
    async fn stage(
        a: &Accessor<HostState, Self>,
        request: ToolCall,
    ) -> Result<Resource<wit::StagedMutation>, ToolError> {
        let staging = a.with(|mut access| access.get().staging(request))?;
        let staged = staging.stage().await;
        a.with(|mut access| access.get().retain_mutation(staging.request, staged))
    }
}
impl wit::HostStagedMutationWithStore<HostState> for Data {
    async fn commit(a: &Accessor<HostState, Self>, resource: Resource<wit::StagedMutation>) -> wit::Publication {
        let mut starting = match a.with(|mut access| access.get().take_for_commit(&resource)) {
            CommitStart::Settled(outcome) => return *outcome,
            CommitStart::Starting(starting) => starting,
        };
        let commit = starting.begin().await;
        let started = a.with(|mut access| access.get().run_component_mutation(&resource, *starting, commit));
        match started {
            ComponentCommit::Immediate(outcome) => *outcome,
            ComponentCommit::Running(run) => {
                let outcome = run.await;
                a.with(|mut access| {
                    if let Ok(mutation) = access.get().mutation(&resource) {
                        mutation.outcome = Some(Box::new(outcome.clone()));
                    }
                });
                outcome
            }
        }
    }
}

fn identity_to_wit(identity: FileIdentity) -> wit::Identity {
    wit::Identity {
        device: identity.device,
        inode: identity.inode,
        kind: match identity.kind {
            FileKind::File => wit::EntryKind::File,
            FileKind::Directory => wit::EntryKind::Directory,
            FileKind::SymLink => wit::EntryKind::SymLink,
            FileKind::Other => wit::EntryKind::Other,
        },
    }
}

fn proof_to_wit(proof: &ResolvedFileMutationTargets) -> wit::TargetProof {
    let anchor = proof.anchor();
    wit::TargetProof {
        canonical_path: proof.canonical_target_path().to_owned(),
        anchor: wit::Anchor {
            path_end: anchor.path_end as u32,
            identity: identity_to_wit(anchor.identity),
            components: anchor
                .relative_components
                .iter()
                .map(|span| wit::Span {
                    start: span.start as u32,
                    end: span.end as u32,
                })
                .collect(),
        },
        directories: proof
            .traversal_directories()
            .iter()
            .map(|directory| wit::Directory {
                component_index: directory.component_index as u32,
                path_end: directory.path_end as u32,
                state: match directory.state {
                    TraversalState::Existing(identity) => wit::DirectoryState::Existing(identity_to_wit(identity)),
                    TraversalState::Create {
                        permission_target_index,
                    } => wit::DirectoryState::Create(permission_target_index as u32),
                },
            })
            .collect(),
        targets: proof
            .items()
            .iter()
            .map(|target| wit::Target {
                kind: match target.kind {
                    PermissionTargetKind::Target => wit::TargetKind::Target,
                    PermissionTargetKind::Parent => wit::TargetKind::Parent,
                },
                disposition: match target.disposition {
                    FileTargetDisposition::TargetEntry => wit::Disposition::TargetEntry,
                    FileTargetDisposition::ExistingParent => wit::Disposition::ExistingParent,
                    FileTargetDisposition::CreateParent => wit::Disposition::CreateParent,
                },
                path_end: target.path_end as u32,
                expected: target.expected_identity.map(identity_to_wit),
            })
            .collect(),
    }
}

fn row_to_wit(row: &PreviewRow<String>) -> wit::PreviewRow {
    wit::PreviewRow {
        kind: match row {
            PreviewRow::Context { .. } => wit::RowKind::Context,
            PreviewRow::Addition { .. } => wit::RowKind::Addition,
            PreviewRow::Deletion { .. } => wit::RowKind::Deletion,
            PreviewRow::Elision { .. } => wit::RowKind::Elision,
            PreviewRow::Notice { .. } => wit::RowKind::Notice,
        },
        old_line: row.old_line(),
        new_line: row.new_line(),
        text: row.text().to_owned(),
    }
}
#[cfg(test)]
mod tests;
