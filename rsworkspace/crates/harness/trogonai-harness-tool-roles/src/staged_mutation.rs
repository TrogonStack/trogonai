//! File changes a host stages from a tool call, approves once, and has the
//! serving tool component commit.
//!
//! A host never writes a workspace file itself. It decodes the call, proves
//! the target, derives the change and its preview, and keeps all of it here;
//! the component that serves the tool is then run under a sealed approval of
//! exactly that change, and only after the target and its contents are
//! checked again.
//!
//! Nothing here names a wire format. The `host-mutations` WIT glue in the
//! component host and a native registry adapter drive the same service, so
//! the two cannot disagree about what a staged change is allowed to do.

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::FutureExt as _;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, MutationInput, PolicyEvaluatedFileTargets, Preimage, ResolutionError,
    ResolvedFileMutationTargets, TraversalScope, TraversalState,
};
use trogonai_harness_contracts::{
    AdmittedToolInvocation, MutationApprover, RetainedContents, RetainedFileMutation, ToolError, ToolOutcome,
};
use trogonai_harness_host::{CancelToken, DirectoryTree};
use trogonai_harness_permissions::FileTargetPreparer;
use trogonai_harness_text::FileChangePreview;
use trogonai_harness_tooling::mutation::{MutationBinding, PrepareFailure};
use trogonai_harness_tooling::mutation_change::MutationChange;
use trogonai_harness_tooling::mutation_preimage::UNREADABLE_PREIMAGE;
use trogonai_harness_tooling::mutation_prepare::{approved_change, prepared_mutation};
use trogonai_harness_types::{ContentHash, SessionId, ToolCall};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::mutation_approval::{ApprovedMutation, ComponentMutationApproval, MutationWorkspace};
use crate::native_tool_roles::{NativeToolRoles, RoleCallError, RoleCallRequest};
use crate::tool_types::trogonstack::trogonai_tool::types::{Definition, FileMutation, Outcome};
use crate::{
    Capability, CapabilityAuthority, HostToolCallContext, Invocation, InvocationError, InvocationInput,
    InvocationRegistry,
};

mod constants;
pub use constants::{MAX_MUTATION_CONTENT_BYTES, MAX_RETAINED_MUTATIONS};

/// Why a staged change was refused or stopped.
///
/// The variants are the ones a host can tell its caller apart, which is why
/// they line up with the `host-tools` tool error rather than collapsing into
/// one message.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StagedMutationError {
    /// The change cannot be made as asked, for a reason the caller can
    /// correct, such as an edit whose old text is not in the file. The
    /// message is the one a native preparation gives, so the model reads
    /// the same refusal wherever the tool runs.
    #[error("{0}")]
    Refused(String),
    /// No tool component serves the change, or a grant it needs is missing.
    #[error("no tool component can make this change")]
    Unavailable,
    /// The call, its arguments, or the change it asks for is out of bounds.
    #[error("the change is not a valid request")]
    InvalidRequest,
    /// The host refused the change.
    #[error("the host refused the change")]
    Denied,
    /// The invocation was cancelled.
    #[error("the change was cancelled")]
    Cancelled,
    /// The invocation's deadline passed.
    #[error("the change did not finish in time")]
    Deadline,
    /// The workspace no longer matches what was previewed, so the approval
    /// does not cover what a commit would now do.
    #[error("the file changed since the preview; read it again before retrying")]
    Stale,
    /// The host failed.
    #[error("the change failed")]
    Failed,
}

impl From<InvocationError> for StagedMutationError {
    fn from(error: InvocationError) -> Self {
        match error {
            InvocationError::Cancelled => Self::Cancelled,
            InvocationError::Deadline => Self::Deadline,
            InvocationError::Unavailable | InvocationError::Revoked => Self::Denied,
            InvocationError::InvalidIdentity
            | InvocationError::InvalidWorkspace
            | InvocationError::InvalidBudget
            | InvocationError::Duplicate => Self::InvalidRequest,
        }
    }
}

impl From<RoleCallError> for StagedMutationError {
    fn from(error: RoleCallError) -> Self {
        match error {
            RoleCallError::Unavailable => Self::Unavailable,
            RoleCallError::InvalidRequest => Self::InvalidRequest,
            RoleCallError::Denied => Self::Denied,
            RoleCallError::Cancelled => Self::Cancelled,
            RoleCallError::Deadline => Self::Deadline,
            RoleCallError::Failed | RoleCallError::Role(_) => Self::Failed,
        }
    }
}

/// What the host serving a file tool says about it, asked at every step.
///
/// Asked again before a preview is shown, an approval is taken, and a commit
/// starts, so a tool withdrawn or redefined after staging cannot be committed
/// under the definition it was staged with.
pub trait MutationAdmission {
    /// Every tool definition the host currently offers.
    ///
    /// # Errors
    ///
    /// Returns why the host cannot list its tools.
    fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError>;

    /// Whether `name` is a file tool no component serves.
    ///
    /// Such a tool cannot be staged at all: the host writes no workspace file
    /// of its own.
    fn requires_mutation_resource(&self, name: &str) -> bool;

    /// The workspace a change by the tool named `name` lands in.
    ///
    /// # Errors
    ///
    /// Returns why the tool may not change any workspace.
    fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, StagedMutationError>;

    /// Whether the host commits a change on `approver`'s say-so.
    ///
    /// A host that wants every change put to a person refuses the reviewer's
    /// and a rule's approvals here.
    fn accepts_mutation_approval(&self, approver: &MutationApprover) -> bool {
        let _ = approver;
        true
    }
}

impl MutationAdmission for NativeToolRoles {
    fn definitions(&self) -> Result<Vec<Definition>, StagedMutationError> {
        Ok(NativeToolRoles::definitions(self))
    }

    fn requires_mutation_resource(&self, name: &str) -> bool {
        !self.serves(name)
    }

    fn mutation_workspace(&self, name: &str) -> Result<MutationWorkspace, StagedMutationError> {
        NativeToolRoles::mutation_workspace(self, name).map_err(StagedMutationError::from)
    }
}

/// Whether `name` is a file tool, which only a staged, approved change may run.
///
/// A host refuses such a tool a direct call: the role that serves it trusts
/// its caller to have approved the exact change, and a direct call carries no
/// approval at all.
#[must_use]
pub fn changes_files(admission: &dyn MutationAdmission, name: &str) -> bool {
    admission.definitions().is_ok_and(|definitions| {
        definitions
            .iter()
            .any(|definition| definition.name == name && crate::tool_adapter::stages_content(definition))
    })
}

/// Runs the component that commits a staged change, under its approval.
#[async_trait(?Send)]
pub trait StagedMutationRunner {
    /// Runs `request` held to `approval`.
    ///
    /// # Errors
    ///
    /// Returns why the component produced no outcome.
    async fn run_staged(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError>;
}

#[async_trait(?Send)]
impl StagedMutationRunner for NativeToolRoles {
    async fn run_staged(
        &self,
        request: RoleCallRequest,
        context: HostToolCallContext,
        approval: Arc<ComponentMutationApproval>,
    ) -> Result<Outcome, RoleCallError> {
        self.call_staged_mutation(request, context, approval).await
    }
}

/// One call to stage, as the host that admitted it names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageRequest {
    /// Persisted session identity.
    pub session_id: String,
    /// Turn identity within the session.
    pub turn_id: u64,
    /// The call's identity within the turn.
    pub id: String,
    /// The tool the call names.
    pub name: String,
    /// The argument document, exactly as the model sent it.
    pub input_json: String,
    /// The workspaces the call was admitted to.
    pub workspace_ids: Vec<String>,
    /// The byte length the caller says `input_json` has.
    pub input_byte_length: u64,
    /// The most result bytes the caller accepts.
    pub max_result_bytes: u64,
    /// How long the call may take, on the host clock.
    pub deadline_after: Option<Duration>,
}

/// The staging service one host keeps for every change it retains.
///
/// It bounds how many changes are retained at once. Each [`StagedChange`]
/// holds its place until it is dropped, so a caller that loses a change
/// cannot leak the slot. A clone shares the bound, so a host can stage from
/// a copy while its own is borrowed elsewhere.
#[derive(Clone, Debug, Default)]
pub struct StagedMutations {
    retained: Arc<AtomicUsize>,
}

/// One retained change's place in its service's bound.
#[derive(Debug)]
struct RetentionSlot(Arc<AtomicUsize>);

impl Drop for RetentionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl StagedMutations {
    /// A service retaining nothing yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How many staged changes are retained now.
    #[must_use]
    pub fn retained(&self) -> usize {
        self.retained.load(Ordering::Acquire)
    }

    /// Stages the change `request` asks for, creating and writing nothing.
    ///
    /// # Errors
    ///
    /// Returns why the change cannot be staged: too many are retained, the
    /// call is malformed or out of bounds, no component serves the tool, the
    /// call names another workspace, its target lies outside the workspace,
    /// or its invocation is no longer live.
    ///
    /// The workspace walk the proof and the change take runs on the
    /// runtime's blocking pool, as [`walked`] says, so a caller on an executor
    /// thread is not held while the tree answers.
    pub async fn stage(
        &self,
        admission: &(impl MutationAdmission + ?Sized),
        invocations: &InvocationRegistry,
        authority: &CapabilityAuthority,
        request: StageRequest,
    ) -> Result<StagedChange, StagedMutationError> {
        if self.retained() >= MAX_RETAINED_MUTATIONS || request.input_byte_length != request.input_json.len() as u64 {
            return Err(StagedMutationError::InvalidRequest);
        }
        let definition = admission
            .definitions()?
            .into_iter()
            .find(|definition| definition.name == request.name)
            .ok_or(StagedMutationError::Denied)?;
        // A file change is made by the tool component that serves it; the host
        // writes no workspace file of its own, so a tool no component serves
        // cannot be staged at all.
        if admission.requires_mutation_resource(&request.name) {
            return Err(StagedMutationError::Unavailable);
        }
        let workspace = admission.mutation_workspace(&request.name)?;
        if request.workspace_ids != [workspace.id.clone()] {
            return Err(StagedMutationError::Denied);
        }
        let invocation = invocations.begin(
            InvocationInput {
                session: request.session_id.clone(),
                turn: request.turn_id,
                call: Some(request.id.clone()),
                workspaces: request.workspace_ids.clone(),
                max_input_bytes: request.input_byte_length,
                max_result_bytes: request.max_result_bytes,
                deadline_after: request.deadline_after,
            },
            authority,
            Capability::ToolCall,
        )?;
        invocation.ensure_live(authority)?;
        let staged = StagedChange::prepare(&request, definition, workspace, invocation, || {
            self.retained.fetch_add(1, Ordering::AcqRel);
            RetentionSlot(Arc::clone(&self.retained))
        })
        .await?;
        // The path the component will be approved to write has to be
        // expressible before anyone is asked to approve it. Any directory it
        // creates lies on that path.
        staged.component_target_path()?;
        staged.invocation.ensure_live(authority)?;
        Ok(staged)
    }
}

enum Phase {
    Pending,
    Approved(MutationApprover),
    Settled,
}

/// One retained change: its call, proof, derived contents and preview.
///
/// It is approved at most once and committed at most once. Dropping it
/// cancels its invocation.
pub struct StagedChange {
    name: String,
    input_json: String,
    max_result_bytes: u64,
    definition: Definition,
    workspace: MutationWorkspace,
    input: MutationInput,
    proof: ResolvedFileMutationTargets,
    preview: FileChangePreview<String>,
    change: MutationChange,
    invocation: Arc<Invocation>,
    phase: Phase,
    _slot: RetentionSlot,
}

impl std::fmt::Debug for StagedChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedChange")
            .field("name", &self.name)
            .field("target", &self.proof.canonical_target_path())
            .finish_non_exhaustive()
    }
}

impl Drop for StagedChange {
    fn drop(&mut self) {
        self.invocation.cancel();
    }
}

impl StagedChange {
    async fn prepare(
        request: &StageRequest,
        definition: Definition,
        workspace: MutationWorkspace,
        invocation: Invocation,
        slot: impl FnOnce() -> RetentionSlot,
    ) -> Result<Self, StagedMutationError> {
        let input = decode(&definition, &request.input_json)?;
        let root = WorkspaceRoot::new(workspace.root.clone()).map_err(|_| StagedMutationError::Denied)?;
        let proof = target_proof(Arc::clone(&workspace.directories), root, input.clone())
            .await?
            .map_err(|_| StagedMutationError::Denied)?;
        // A target reached outside the workspace, such as through a path the
        // session admitted separately, is not one a component may change.
        if proof.anchor().scope != TraversalScope::Workspace {
            return Err(StagedMutationError::Denied);
        }
        let relative = Path::new(proof.canonical_target_path())
            .strip_prefix(&workspace.root)
            .map_err(|_| StagedMutationError::Denied)?
            .to_str()
            .ok_or(StagedMutationError::InvalidRequest)?
            .to_owned();
        crate::workspace_files::relative_components(&relative).map_err(|_| StagedMutationError::Denied)?;
        if proof.canonical_target_path().len().saturating_add(512) as u64 > request.max_result_bytes {
            return Err(StagedMutationError::InvalidRequest);
        }
        let targets = trogonai_harness_permissions::authorize_prepared(proof.clone());
        let (targets, change) = change_against(Arc::clone(&workspace.directories), input.clone(), targets).await?;
        let change = change.map_err(|failure| match failure {
            PrepareFailure::Refused(refusal) => StagedMutationError::Refused(refusal.message().to_owned()),
            PrepareFailure::Host(_) => StagedMutationError::InvalidRequest,
        })?;
        // `approved_change` has already charged both sides against
        // `MAX_MUTATION_CONTENT_BYTES`, so a change past it never gets here.
        debug_assert!(
            change.before_content().len() <= MAX_MUTATION_CONTENT_BYTES
                && change.after_content().len() <= MAX_MUTATION_CONTENT_BYTES
        );
        let preview = prepared_mutation(
            &change,
            MutationBinding::new(&request.id, &request.input_json),
            &input,
            targets,
        )
        .map_err(|refusal| StagedMutationError::Refused(refusal.message().to_owned()))?
        .preview()
        .clone();
        Ok(Self {
            name: request.name.clone(),
            input_json: request.input_json.clone(),
            max_result_bytes: request.max_result_bytes,
            definition,
            workspace,
            input,
            proof,
            preview,
            change,
            invocation: Arc::new(invocation),
            phase: Phase::Pending,
            _slot: slot(),
        })
    }

    /// The host-owned proof of the target and every directory above it.
    #[must_use]
    pub fn proof(&self) -> &ResolvedFileMutationTargets {
        &self.proof
    }

    /// The bounded preview of the change.
    #[must_use]
    pub fn preview(&self) -> &FileChangePreview<String> {
        &self.preview
    }

    /// Digest of the content being replaced, or `None` for a new file.
    #[must_use]
    pub fn before_hash(&self) -> Option<ContentHash> {
        match self.change.preimage() {
            Preimage::Absent => None,
            Preimage::Present { content_hash, .. } => Some(*content_hash),
        }
    }

    /// Digest of the content the change writes.
    #[must_use]
    pub fn after_hash(&self) -> ContentHash {
        ContentHash::of(self.change.after_content().as_bytes())
    }

    /// How many bytes the change writes.
    #[must_use]
    pub fn after_bytes(&self) -> usize {
        self.change.after_content().len()
    }

    /// Who approved the change, once someone has and it has not started.
    #[must_use]
    pub fn approver(&self) -> Option<&MutationApprover> {
        match &self.phase {
            Phase::Approved(approver) => Some(approver),
            Phase::Pending | Phase::Settled => None,
        }
    }

    /// Whether the change was cancelled or its commit has started.
    #[must_use]
    pub fn is_settled(&self) -> bool {
        matches!(self.phase, Phase::Settled)
    }

    /// Checks that the tool is still served as it was staged and the
    /// invocation is still live, as a host does before showing the preview.
    ///
    /// # Errors
    ///
    /// Returns [`StagedMutationError::Denied`] when the tool or its workspace
    /// changed, or why the invocation ended.
    pub fn check(
        &self,
        admission: &(impl MutationAdmission + ?Sized),
        authority: &CapabilityAuthority,
    ) -> Result<(), StagedMutationError> {
        self.revalidate(admission)?;
        self.invocation.ensure_live(authority)?;
        Ok(())
    }

    /// Records who approved the change.
    ///
    /// # Errors
    ///
    /// Returns [`StagedMutationError::Denied`] when the host does not accept
    /// `approver`, the tool changed since staging, or the change was already
    /// approved or settled; or why the invocation ended.
    pub fn approve(
        &mut self,
        admission: &(impl MutationAdmission + ?Sized),
        authority: &CapabilityAuthority,
        approver: MutationApprover,
    ) -> Result<(), StagedMutationError> {
        if !admission.accepts_mutation_approval(&approver) {
            return Err(StagedMutationError::Denied);
        }
        self.revalidate(admission)?;
        self.invocation.ensure_live(authority)?;
        if !matches!(self.phase, Phase::Pending) {
            return Err(StagedMutationError::Denied);
        }
        self.phase = Phase::Approved(approver);
        Ok(())
    }

    /// Cancels the change unless it already settled.
    ///
    /// Returns whether this call settled it.
    pub fn cancel(&mut self) -> bool {
        if matches!(self.phase, Phase::Settled) {
            return false;
        }
        self.invocation.cancel();
        self.phase = Phase::Settled;
        true
    }

    /// Checks the approved change once more and hands out what its commit
    /// runs under. The change is settled either way; it never commits twice.
    ///
    /// # Errors
    ///
    /// Returns [`StagedMutationError::Stale`] when the target, its preimage,
    /// or the contents it would get changed since the preview,
    /// [`StagedMutationError::Refused`] when the target can no longer be read,
    /// [`StagedMutationError::Failed`] when the host could not look, and
    /// [`StagedMutationError::Denied`] when the change was never approved,
    /// already started, or the tool changed since staging.
    ///
    /// The change is settled before the workspace is walked again, so a
    /// caller that stops waiting partway cannot start it a second time. The
    /// walk runs on the runtime's blocking pool, as [`walked`] says.
    pub async fn begin_commit(
        &mut self,
        admission: &(impl MutationAdmission + ?Sized),
        authority: &CapabilityAuthority,
    ) -> Result<StagedCommit, StagedMutationError> {
        let checked = self.revalidate(admission).and_then(|()| {
            self.invocation.ensure_live(authority)?;
            Ok(())
        });
        let Phase::Approved(approver) = std::mem::replace(&mut self.phase, Phase::Settled) else {
            checked?;
            return Err(StagedMutationError::Denied);
        };
        checked?;
        self.start(authority, approver).await
    }

    async fn start(
        &self,
        authority: &CapabilityAuthority,
        approver: MutationApprover,
    ) -> Result<StagedCommit, StagedMutationError> {
        self.ensure_unchanged().await?;
        let approval = Arc::new(self.component_approval(approver)?);
        let context = HostToolCallContext {
            cancel: self.invocation.cancel_token(),
            deadline: self.invocation.remaining_deadline(authority)?,
            max_result_bytes: self.max_result_bytes,
        };
        Ok(StagedCommit {
            approval,
            context,
            invocation: Arc::clone(&self.invocation),
        })
    }

    /// Whether the workspace still holds what the change was previewed
    /// against.
    ///
    /// # Errors
    ///
    /// Returns [`StagedMutationError::Stale`] when the target, its preimage,
    /// or the contents the change would now get differ from the preview.
    async fn ensure_unchanged(&self) -> Result<(), StagedMutationError> {
        self.validate().await?;
        let targets = trogonai_harness_permissions::authorize_prepared(self.proof.clone());
        // Prepared again against the workspace as it now stands. The same input
        // prepared when it was staged, so a refusal now, such as an edit whose
        // `old_string` another writer removed, means the file changed. A file
        // that cannot be read is the exception: permission to read it can go
        // while its contents stay, so it keeps the native wording.
        let (_, current) = change_against(Arc::clone(&self.workspace.directories), self.input.clone(), targets).await?;
        let current = current.map_err(|error| match error {
            trogonai_harness_tooling::mutation::PrepareFailure::Refused(refusal)
                if refusal.message() == UNREADABLE_PREIMAGE =>
            {
                StagedMutationError::Refused(refusal.message().to_owned())
            }
            trogonai_harness_tooling::mutation::PrepareFailure::Refused(_) => StagedMutationError::Stale,
            trogonai_harness_tooling::mutation::PrepareFailure::Host(_) => StagedMutationError::Failed,
        })?;
        if current.preimage() != self.change.preimage() || current.after_content() != self.change.after_content() {
            return Err(StagedMutationError::Stale);
        }
        Ok(())
    }

    fn revalidate(&self, admission: &(impl MutationAdmission + ?Sized)) -> Result<(), StagedMutationError> {
        let workspace = admission.mutation_workspace(&self.name)?;
        let descriptor = admission
            .definitions()?
            .into_iter()
            .find(|definition| definition.name == self.name)
            .ok_or(StagedMutationError::Denied)?;
        if workspace != self.workspace || !same_definition(&self.definition, &descriptor) {
            return Err(StagedMutationError::Denied);
        }
        Ok(())
    }

    async fn validate(&self) -> Result<(), StagedMutationError> {
        let root = WorkspaceRoot::new(self.workspace.root.clone()).map_err(|_| StagedMutationError::Denied)?;
        let current = target_proof(Arc::clone(&self.workspace.directories), root, self.input.clone())
            .await?
            .map_err(|error| match error {
                // The path resolved when it was staged, so a walk that can no
                // longer reach it, such as after a delete, is stale too.
                ResolutionError::NotFound | ResolutionError::NotDirectory | ResolutionError::StateChanged => {
                    StagedMutationError::Stale
                }
                _ => StagedMutationError::Denied,
            })?;
        // The target is still admissible but no longer the one approved, such
        // as a file created or replaced since the preview: the change fails as
        // stale rather than being refused.
        if current != self.proof {
            return Err(StagedMutationError::Stale);
        }
        Ok(())
    }

    /// The workspace-relative path a component writes.
    fn component_target_path(&self) -> Result<String, StagedMutationError> {
        Ok(Path::new(self.proof.canonical_target_path())
            .strip_prefix(&self.workspace.root)
            .map_err(|_| StagedMutationError::Denied)?
            .to_str()
            .ok_or(StagedMutationError::InvalidRequest)?
            .to_owned())
    }

    /// The sealed approval handed to a component, naming who approved it.
    ///
    /// # Errors
    ///
    /// Returns why the approved path cannot be expressed inside the workspace.
    pub fn component_approval(
        &self,
        approver: MutationApprover,
    ) -> Result<ComponentMutationApproval, StagedMutationError> {
        let path = self.component_target_path()?;
        let directories = self.proof.traversal_directories();
        // The change lands under the deepest directory that exists now; any
        // below it are created first, all the way down to the last one.
        let parent = directories
            .iter()
            .rev()
            .find_map(|directory| match directory.state {
                TraversalState::Existing(identity) => Some(identity),
                TraversalState::Create { .. } => None,
            })
            .unwrap_or(self.proof.anchor().identity);
        let created_directory = directories
            .last()
            .filter(|directory| matches!(directory.state, TraversalState::Create { .. }))
            .map(|directory| {
                Path::new(&self.proof.canonical_target_path()[..directory.path_end])
                    .strip_prefix(&self.workspace.root)
                    .map_err(|_| StagedMutationError::Denied)?
                    .to_str()
                    .map(str::to_owned)
                    .ok_or(StagedMutationError::InvalidRequest)
            })
            .transpose()?;
        let identity = self
            .proof
            .items()
            .iter()
            .find(|target| target.disposition == FileTargetDisposition::TargetEntry)
            .and_then(|target| target.expected_identity);
        Ok(ComponentMutationApproval::new(ApprovedMutation {
            workspace: self.workspace.id.clone(),
            path,
            anchor: self.proof.anchor().identity,
            parent,
            created_directory,
            identity,
            before: self.before_hash(),
            after: self.after_hash(),
            bytes: self.after_bytes(),
            approver,
        }))
    }
}

/// What a started commit runs under: the sealed approval and the call's
/// remaining authority.
pub struct StagedCommit {
    approval: Arc<ComponentMutationApproval>,
    context: HostToolCallContext,
    invocation: Arc<Invocation>,
}

impl std::fmt::Debug for StagedCommit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedCommit")
            .field("approval", &self.approval)
            .finish_non_exhaustive()
    }
}

impl StagedCommit {
    /// The approval the component is held to.
    #[must_use]
    pub fn approval(&self) -> Arc<ComponentMutationApproval> {
        Arc::clone(&self.approval)
    }

    /// The cancellation, deadline, and result bound the component runs under.
    #[must_use]
    pub fn context(&self) -> HostToolCallContext {
        self.context.clone()
    }

    /// Whether the invocation outlived the component's run.
    ///
    /// A run that ends after its invocation did cannot say whether the
    /// change landed, so a host reports its outcome as indeterminate.
    ///
    /// # Errors
    ///
    /// Returns why the invocation ended.
    pub fn still_live(&self, authority: &CapabilityAuthority) -> Result<(), StagedMutationError> {
        Ok(self.invocation.ensure_live(authority)?)
    }
}

/// Decodes a file tool's arguments under the definition it was staged with.
///
/// The document has to satisfy the declared schema and carry exactly the keys
/// the change needs, so nothing the host does not commit can ride along.
///
/// # Errors
///
/// Returns [`StagedMutationError::Denied`] when the definition is not a
/// serial, host-executed file tool or the keys are not exactly its own, and
/// [`StagedMutationError::InvalidRequest`] when the document is malformed,
/// too large, or fails the schema, and [`StagedMutationError::Refused`] with
/// the native tool's words when an edit's arguments do not form a change.
pub fn decode(definition: &Definition, arguments: &str) -> Result<MutationInput, StagedMutationError> {
    if !definition.available || definition.provider_executed || definition.runs_in_parallel {
        return Err(StagedMutationError::Denied);
    }
    if arguments.len() > 2 * MAX_MUTATION_CONTENT_BYTES {
        return Err(StagedMutationError::InvalidRequest);
    }
    let value: serde_json::Value = serde_json::from_str(arguments).map_err(|_| StagedMutationError::InvalidRequest)?;
    if definition.input_schema_json.len() > 64 * 1024 {
        return Err(StagedMutationError::InvalidRequest);
    }
    let schema: serde_json::Value =
        serde_json::from_str(&definition.input_schema_json).map_err(|_| StagedMutationError::InvalidRequest)?;
    if !matches!(
        trogonai_harness_mcp::schema::validate_value(&schema, &value, &Default::default()),
        Ok(trogonai_harness_mcp::schema::Outcome::Valid)
    ) {
        return Err(StagedMutationError::InvalidRequest);
    }
    let object = value.as_object().ok_or(StagedMutationError::InvalidRequest)?;
    let string = |name: &str| {
        object
            .get(name)
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .ok_or(StagedMutationError::InvalidRequest)
    };
    let input = match definition.file_mutation {
        Some(FileMutation::Write) if object.len() == 2 => MutationInput::Write {
            path: string("path")?,
            content: string("content")?,
        },
        Some(FileMutation::Edit)
            if object
                .keys()
                .all(|key| matches!(key.as_str(), "path" | "old_string" | "new_string" | "edits")) =>
        {
            // The schema leaves `old_string` and `new_string` optional so
            // `edits` can stand in for them; a call giving neither shape is
            // refused in the words the native tool uses, naming what is missing.
            trogonai_harness_tooling::mutation_arguments::edit_input(&value).map_err(|error| match error {
                ToolError::InvalidArguments(message) => StagedMutationError::Refused(message),
                _ => StagedMutationError::InvalidRequest,
            })?
        }
        _ => return Err(StagedMutationError::Denied),
    };
    if input.path().len() > 4096 {
        return Err(StagedMutationError::InvalidRequest);
    }
    Ok(input)
}

/// Proves where `input` lands under `root`, walking `tree` as [`walked`] says.
async fn target_proof(
    tree: Arc<dyn DirectoryTree>,
    root: WorkspaceRoot,
    input: MutationInput,
) -> Result<Result<ResolvedFileMutationTargets, ResolutionError>, StagedMutationError> {
    walked(async move || FileTargetPreparer::new(tree).prepare(&root, &input).await).await
}

/// Derives the change `input` makes to `targets`, walking `tree` as
/// [`walked`] says, and hands `targets` back.
async fn change_against(
    tree: Arc<dyn DirectoryTree>,
    input: MutationInput,
    targets: PolicyEvaluatedFileTargets,
) -> Result<(PolicyEvaluatedFileTargets, Result<MutationChange, PrepareFailure>), StagedMutationError> {
    walked(async move || {
        let change = approved_change(tree.as_ref(), &input, &targets).await;
        (targets, change)
    })
    .await
}

/// Runs `walk` over a workspace tree on the runtime's blocking pool.
///
/// A [`DirectoryTree`] may block the thread that polls it, as the native one
/// does with every syscall (see [`Directory`](trogonai_harness_host::Directory)).
/// Staging and a commit's start are reached from inside an agent loop's
/// executor and from a WIT host call, so the walk holds a pool thread rather
/// than the executor's, and is driven to its answer there whether or not the
/// tree's futures yield. A walk only reads, so one whose caller stops waiting
/// is left to finish and its answer dropped.
///
/// Outside a runtime there is no executor to hold up, but blocking on a second
/// executor from inside the caller's own panics. The walk is polled once there,
/// and one that would wait is a failure rather than a stall.
async fn walked<T: Send + 'static>(walk: impl AsyncFnOnce() -> T + Send + 'static) -> Result<T, StagedMutationError> {
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        let walked = runtime.spawn_blocking(move || futures_executor::block_on(walk()));
        return walked.await.map_err(|_| StagedMutationError::Failed);
    }
    walk().now_or_never().ok_or(StagedMutationError::Failed)
}

fn same_definition(before: &Definition, after: &Definition) -> bool {
    before.name == after.name
        && before.file_mutation == after.file_mutation
        && before.input_schema_json == after.input_schema_json
        && before.approval_policy == after.approval_policy
        && before.permission_target == after.permission_target
        && before.risk == after.risk
        && before.requires_approval == after.requires_approval
        && after.available
        && !after.provider_executed
        && !after.runs_in_parallel
}

/// The call a lease was staged for, as the shared agent loop admitted it.
#[derive(Clone, Debug)]
pub struct StagedCall {
    /// The exact call staged before admission.
    pub call: ToolCall,
    /// The session whose turn admitted it.
    pub session: SessionId,
    /// The turn identity and bounds it was admitted under.
    pub invocation: AdmittedToolInvocation,
}

/// A staged change leased to the shared agent loop, committed at most once.
///
/// The lease is shared as an `Rc`, so it stays on the thread that staged it;
/// the runner it holds is how a commit reaches the component.
pub struct StagedFileMutation {
    /// Taken out while its commit starts, so no borrow is held across the
    /// walk that start awaits.
    staged: RefCell<Option<StagedChange>>,
    proof: ResolvedFileMutationTargets,
    preview: FileChangePreview<String>,
    before: Option<ContentHash>,
    after: ContentHash,
    before_content: Option<String>,
    after_content: String,
    call: StagedCall,
    admission: Rc<dyn MutationAdmission>,
    runner: Rc<dyn StagedMutationRunner>,
    authority: CapabilityAuthority,
    consumed: Cell<bool>,
}

impl std::fmt::Debug for StagedFileMutation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagedFileMutation")
            .field("call", &self.call.call.id)
            .finish_non_exhaustive()
    }
}

impl StagedFileMutation {
    /// Leases `staged` for `call`, to be committed by `runner` after
    /// `admission` is asked again.
    #[must_use]
    pub fn new(
        staged: StagedChange,
        call: StagedCall,
        admission: Rc<dyn MutationAdmission>,
        runner: Rc<dyn StagedMutationRunner>,
        authority: CapabilityAuthority,
    ) -> Self {
        Self {
            proof: staged.proof.clone(),
            preview: staged.preview.clone(),
            before: staged.before_hash(),
            after: staged.after_hash(),
            // Kept beside the staged change so the agent loop can report and
            // track the commit exactly as it would a native one.
            before_content: match staged.change.preimage() {
                Preimage::Absent => None,
                Preimage::Present { .. } => Some(staged.change.before_content().to_owned()),
            },
            after_content: staged.change.after_content().to_owned(),
            staged: RefCell::new(Some(staged)),
            call,
            admission,
            runner,
            authority,
            consumed: Cell::new(false),
        }
    }

    fn role_request(&self, staged: &StagedChange) -> RoleCallRequest {
        RoleCallRequest {
            session_id: self.call.session.as_str().to_owned(),
            turn_id: self.call.invocation.turn_id.get(),
            id: self.call.call.id.as_str().to_owned(),
            name: staged.name.clone(),
            input_json: staged.input_json.clone(),
            input_byte_length: staged.input_json.len() as u64,
            // A staged change is a write, and only a `workspace-read` role is
            // ever lent an approved external target; staging already asked
            // with none, so the commit must not widen what the role reaches.
            approved_read: None,
            // A mutation role does not search.
            home: None,
            read_judge: None,
        }
    }
}

fn not_applied(error: StagedMutationError) -> ToolError {
    match error {
        StagedMutationError::Denied => ToolError::Denied("the host refused the file mutation".to_owned()),
        StagedMutationError::Cancelled => ToolError::Cancelled,
        error => ToolError::Failed(format!("file mutation not applied: {error}")),
    }
}

/// A component failed before it had a write accepted for staging, so it wrote
/// nothing. Keeps its own error text; a denial or cancellation is already a
/// definite answer and passes through.
fn component_not_applied(error: ToolError) -> ToolError {
    match error {
        ToolError::Failed(message) => ToolError::Failed(format!("file mutation not applied: {message}")),
        error => error,
    }
}

/// A component that created the approved directory chain before failing wrote
/// no file, but the directories it made are still there: say so, so a retry or
/// a person looking at the tree is not surprised by them.
///
/// Every outcome that carries text for the model says it, a failure and a
/// denial alike. A cancellation has no text to add to: the one who cancelled
/// knows, and the model is only told that the call was cancelled.
fn left_directory(failure: ToolError, approval: &ComponentMutationApproval) -> ToolError {
    let Some(directory) = approval.created_directory().filter(|_| approval.directory_created()) else {
        return failure;
    };
    let note = |message: String| format!("{message}; the directory {directory} was created and still exists");
    match failure {
        ToolError::Failed(message) => ToolError::Failed(note(message)),
        ToolError::Denied(message) => ToolError::Denied(note(message)),
        failure => failure,
    }
}

fn indeterminate(error: impl std::fmt::Display) -> ToolError {
    ToolError::Failed(format!(
        "file mutation outcome is indeterminate: {error}; inspect target before a new call"
    ))
}

impl StagedFileMutation {
    /// Whether the file changed after the commit started, which is why a
    /// component that never staged a write failed.
    ///
    /// It is the file changing when the component's staging was refused over
    /// it, or when the preview no longer holds now (an edit whose `old_string`
    /// was removed fails in the component before it stages anything).
    async fn changed_since_preview(&self, started: &StagedCommit) -> bool {
        if started.approval().refused_changed() {
            return true;
        }
        // The approval lets the component make the missing directory chain, so
        // once it has, the walk no longer matches the preview by that alone.
        // That is not a change by anyone else, and calling it one would hide
        // the component's own denial or failure behind "the file changed".
        if started.approval().directory_created() {
            return false;
        }
        // Taken out for the walk, as `commit` does, so no borrow is held
        // across it. The change is consumed, so nothing else reads it here.
        let Some(staged) = self.staged.borrow_mut().take() else {
            return false;
        };
        let changed = matches!(staged.ensure_unchanged().await, Err(StagedMutationError::Stale));
        *self.staged.borrow_mut() = Some(staged);
        changed
    }
}

#[async_trait(?Send)]
impl RetainedFileMutation for StagedFileMutation {
    fn session_id(&self) -> &SessionId {
        &self.call.session
    }

    fn invocation(&self) -> AdmittedToolInvocation {
        self.call.invocation
    }

    fn call(&self) -> &ToolCall {
        &self.call.call
    }

    fn proof(&self) -> &ResolvedFileMutationTargets {
        &self.proof
    }

    fn preview(&self) -> &FileChangePreview<String> {
        &self.preview
    }

    fn before_hash(&self) -> Option<ContentHash> {
        self.before
    }

    fn after_hash(&self) -> ContentHash {
        self.after
    }

    fn contents(&self) -> Option<RetainedContents<'_>> {
        Some(RetainedContents {
            before: self.before_content.as_deref(),
            after: &self.after_content,
        })
    }

    async fn commit(&self, approver: &MutationApprover, cancel: &CancelToken) -> Result<ToolOutcome, ToolError> {
        if cancel.is_cancelled() {
            if let Some(staged) = self.staged.borrow_mut().as_mut() {
                staged.cancel();
            }
            return Err(ToolError::Cancelled);
        }
        if self.consumed.replace(true) {
            return Err(ToolError::Denied("retained mutation was already consumed".to_owned()));
        }
        let Some(mut staged) = self.staged.borrow_mut().take() else {
            return Err(ToolError::Denied("retained mutation was already consumed".to_owned()));
        };
        let started = match staged.approve(self.admission.as_ref(), &self.authority, approver.clone()) {
            Ok(()) => staged.begin_commit(self.admission.as_ref(), &self.authority).await,
            Err(error) => Err(error),
        };
        let request = self.role_request(&staged);
        *self.staged.borrow_mut() = Some(staged);
        let started = started.map_err(not_applied)?;
        let run = self.runner.run_staged(request, started.context(), started.approval());
        let cancelled = cancel.cancelled();
        futures_util::pin_mut!(run, cancelled);
        let outcome = match futures_util::future::select(run, cancelled).await {
            futures_util::future::Either::Left((outcome, _)) => outcome,
            futures_util::future::Either::Right(((), _)) => return Err(ToolError::Cancelled),
        };
        // A component reaches the file only through a write accepted for
        // staging, so one that failed without any wrote nothing: a definite
        // failure, not an indeterminate outcome.
        let outcome = match outcome {
            Err(error) if !started.approval().write_staged() => {
                let failure = if self.changed_since_preview(&started).await {
                    not_applied(StagedMutationError::Stale)
                } else {
                    component_not_applied(crate::tool_adapter::tool_error(error))
                };
                return Err(left_directory(failure, &started.approval()));
            }
            outcome => outcome,
        };
        started.still_live(&self.authority).map_err(indeterminate)?;
        match outcome {
            Ok(outcome) => Ok(crate::tool_adapter::tool_outcome(outcome)),
            Err(error) => Err(indeterminate(crate::tool_adapter::tool_error(error))),
        }
    }
}

#[cfg(test)]
#[path = "staged_mutation_tests.rs"]
mod tests;
