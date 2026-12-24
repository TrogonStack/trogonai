//! What a file mutation has to prove before it may be applied.

use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_contracts::mutation::{
    FileApprovalIntent, MutationInput, MutationOperation, PolicyEvaluatedFileTargets, Preimage,
};
use trogonai_harness_permissions::FileGrantOffer;
use trogonai_harness_text::{FileChangePreview, FileReview};
use trogonai_harness_types::ContentHash;

/// Which call a prepared mutation was prepared for.
///
/// The arguments are held as their digest rather than as their text, because
/// what the binding is for is noticing that the arguments changed between
/// preparing and applying, and the digest answers that without keeping a second
/// copy of a call's whole payload alive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutationBinding {
    call_id: String,
    arguments_hash: ContentHash,
}

impl MutationBinding {
    /// Binds to a call as it was decoded.
    #[must_use]
    pub fn new(call_id: impl Into<String>, arguments_json: &str) -> Self {
        Self {
            call_id: call_id.into(),
            arguments_hash: ContentHash::of(arguments_json.as_bytes()),
        }
    }

    /// The call this was prepared for.
    #[must_use]
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// The digest of the arguments it was prepared from.
    #[must_use]
    pub const fn arguments_hash(&self) -> &ContentHash {
        &self.arguments_hash
    }

    /// Whether a call is the one this was prepared for, arguments included.
    ///
    /// The digest is recomputed here rather than passed in, so a caller cannot
    /// compare a binding against a hash of something else.
    #[must_use]
    pub fn matches(&self, call_id: &str, arguments_json: &str) -> bool {
        self.call_id == call_id && self.arguments_hash == ContentHash::of(arguments_json.as_bytes())
    }
}

/// The one commit a prepared mutation is good for.
///
/// A prepared mutation names a temporary file, a parent directory it may have
/// created, and a preimage it expects to still be there. Applying it twice would
/// commit the second one against a directory the first one already changed, so
/// the claim is taken once and the second attempt is a contract violation rather
/// than a write.
#[derive(Debug, Default)]
pub struct CommitClaim {
    claimed: AtomicBool,
}

impl CommitClaim {
    /// An unclaimed commit.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            claimed: AtomicBool::new(false),
        }
    }

    /// Whether the commit was already claimed.
    ///
    /// Advisory: a caller that acts on this has to take the claim afterwards,
    /// because the answer can be stale by the time it is read.
    #[must_use]
    pub fn is_taken(&self) -> bool {
        self.claimed.load(Ordering::SeqCst)
    }

    /// Takes the claim, reporting whether this call is the one that got it.
    #[must_use]
    pub fn take(&self) -> bool {
        !self.claimed.swap(true, Ordering::SeqCst)
    }
}

/// The change a prepared mutation would make.
///
/// A plain record: every field is what some other layer produced, and the
/// invariants belong to the parts rather than to the grouping. The preview owns
/// its rows because a prompt outlives the buffer they were escaped from, and the
/// review borrows the two texts because it is an index into them.
#[derive(Debug)]
pub struct PreparedContent<'c> {
    /// What was at the target before.
    pub preimage: Preimage<&'c str>,
    /// What would be there after.
    pub after_content: &'c str,
    /// The change, in the few rows a prompt has room for.
    pub preview: FileChangePreview<String>,
    /// The change in full, one viewport at a time.
    pub review: FileReview<'c>,
}

/// A mutation that has been resolved, proved and rendered, and not yet applied.
#[derive(Debug)]
pub struct PreparedFileMutation<'c> {
    binding: MutationBinding,
    operation: MutationOperation,
    policy_targets: PolicyEvaluatedFileTargets,
    content: PreparedContent<'c>,
    commit: CommitClaim,
}

impl<'c> PreparedFileMutation<'c> {
    /// A prepared mutation, with its commit unclaimed.
    #[must_use]
    pub fn new(
        binding: MutationBinding,
        operation: MutationOperation,
        policy_targets: PolicyEvaluatedFileTargets,
        content: PreparedContent<'c>,
    ) -> Self {
        Self {
            binding,
            operation,
            policy_targets,
            content,
            commit: CommitClaim::new(),
        }
    }

    /// The call it was prepared for.
    #[must_use]
    pub const fn binding(&self) -> &MutationBinding {
        &self.binding
    }

    /// Which mutation tool asked for it.
    #[must_use]
    pub const fn operation(&self) -> MutationOperation {
        self.operation
    }

    /// The name of the tool the operation belongs to.
    #[must_use]
    pub const fn tool_name(&self) -> &'static str {
        match self.operation {
            MutationOperation::Write => "write_file",
            MutationOperation::Edit => "edit_file",
        }
    }

    /// The proof of every directory the write will pass through.
    #[must_use]
    pub const fn policy_targets(&self) -> &PolicyEvaluatedFileTargets {
        &self.policy_targets
    }

    /// The canonical path of the entry being written.
    #[must_use]
    pub fn target_path(&self) -> &str {
        self.policy_targets.canonical_target_path()
    }

    /// The path as a prompt should show it, escaped and shortened.
    #[must_use]
    pub fn display_path(&self) -> &str {
        self.content.preview.path().as_str()
    }

    /// What was at the target before.
    #[must_use]
    pub const fn preimage(&self) -> &Preimage<&'c str> {
        &self.content.preimage
    }

    /// What would be there after.
    #[must_use]
    pub const fn after_content(&self) -> &'c str {
        self.content.after_content
    }

    /// The change, in the few rows a prompt has room for.
    #[must_use]
    pub const fn preview(&self) -> &FileChangePreview<String> {
        &self.content.preview
    }

    /// The change in full, one viewport at a time.
    #[must_use]
    pub const fn review(&self) -> &FileReview<'c> {
        &self.content.review
    }

    /// The commit this mutation is good for, once.
    #[must_use]
    pub const fn commit(&self) -> &CommitClaim {
        &self.commit
    }

    /// Whether applying it would leave the file exactly as it is.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.content.preimage.is_noop(self.content.after_content)
    }
}

/// Why a mutation could be resolved but not prepared.
///
/// The text is shown to the model, which is the point: a mutation that cannot be
/// prepared is a call the model can correct, not a failure of the turn.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct SemanticError(String);
/// Former name of [`SemanticError`].
pub type SemanticFailure = SemanticError;

impl SemanticError {
    /// A failure the model is told about in these words.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    /// What the model is told.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0
    }
}

/// Why a mutation could not be prepared at all.
///
/// The two arms are for two different readers. A refusal is the model's to act
/// on, because what it asked for is not what is there. A host failure is
/// nobody's to act on: the answer is missing rather than negative, and
/// reporting it as a refusal would tell the model its call was wrong when the
/// filesystem simply did not answer.
#[derive(Debug, thiserror::Error)]
pub enum MutationPrepareError {
    /// The call cannot be prepared, in these words.
    #[error(transparent)]
    Refused(#[from] SemanticError),
    /// The host could not answer.
    #[error(transparent)]
    Host(#[from] trogonai_harness_host::FsError),
}

/// The name [`MutationPrepareError`] had before every error type ended in `Error`.
pub type PrepareFailure = MutationPrepareError;

/// What preparing a mutation produced.
pub type PrepareResult<'c> = Result<PreparedFileMutation<'c>, SemanticError>;

/// The proof a mutation carries, prepared or not yet.
///
/// One variant holds one proof, so there is no second copy to disagree.
#[derive(Debug)]
enum AuthorizedTargets<'c> {
    Resolved(PolicyEvaluatedFileTargets),
    Prepared(Box<PreparedFileMutation<'c>>),
}

/// The change an authorization carries: prepared here, or staged by the host.
#[derive(Debug)]
pub enum AuthorizedChange<'a, 'c> {
    /// The guest prepared the change and holds it in full.
    Prepared(&'a PreparedFileMutation<'c>),
    /// The host staged the change; the guest knows it by the host's preview.
    Retained(&'a trogonai_harness_contracts::RetainedMutation),
}

/// A mutation that has been admitted, with whatever the admission produced.
#[derive(Debug)]
pub struct FileExecutionAuthorization<'c> {
    input: MutationInput,
    targets: AuthorizedTargets<'c>,
    grant_offer: Option<FileGrantOffer>,
    approval_intent: Option<FileApprovalIntent>,
    read_disclosure_required: bool,
    retained: Option<trogonai_harness_contracts::RetainedMutation>,
}

impl<'c> FileExecutionAuthorization<'c> {
    /// An authorization for a call whose targets are proved but not prepared.
    #[must_use]
    pub const fn new(input: MutationInput, policy_targets: PolicyEvaluatedFileTargets) -> Self {
        Self {
            input,
            targets: AuthorizedTargets::Resolved(policy_targets),
            grant_offer: None,
            approval_intent: None,
            read_disclosure_required: false,
            retained: None,
        }
    }

    /// An authorization for a call whose mutation has already been prepared.
    ///
    /// Here the prepared mutation owns the only copy, so an authorization made from one starts
    /// out holding it.
    #[must_use]
    pub fn from_prepared(input: MutationInput, prepared: PreparedFileMutation<'c>) -> Self {
        Self {
            input,
            targets: AuthorizedTargets::Prepared(Box::new(prepared)),
            grant_offer: None,
            approval_intent: None,
            read_disclosure_required: false,
            retained: None,
        }
    }

    /// The same authority carrying its host-owned staged change.
    #[must_use]
    pub fn with_retained(mut self, retained: trogonai_harness_contracts::RetainedMutation) -> Self {
        self.retained = Some(retained);
        self
    }

    /// The host-owned lease when this is a remote file mutation.
    #[must_use]
    pub fn retained(&self) -> Option<&trogonai_harness_contracts::RetainedMutation> {
        self.retained.as_ref()
    }

    /// The host-owned lease, only when it is still for `call` and for the
    /// target this authority was decided against.
    ///
    /// Every executor commits through this check, so a call or target that
    /// changed after admission is never committed on the earlier approval.
    #[must_use]
    pub fn retained_for(
        &self,
        call: &trogonai_harness_types::ToolCall,
    ) -> Option<&trogonai_harness_contracts::RetainedMutation> {
        self.retained.as_ref().filter(|retained| {
            retained.0.call() == call
                && retained.0.proof().canonical_target_path() == self.policy_targets().canonical_target_path()
        })
    }

    /// The change this authorization carries, if admission got that far.
    ///
    /// A change the host staged is the one that lands, so it wins.
    #[must_use]
    pub fn change(&self) -> Option<AuthorizedChange<'_, 'c>> {
        self.retained
            .as_ref()
            .map(AuthorizedChange::Retained)
            .or_else(|| self.prepared().map(AuthorizedChange::Prepared))
    }

    /// The preview shared by native and retained mutations.
    #[must_use]
    pub fn preview(&self) -> Option<&FileChangePreview<String>> {
        self.change().map(|change| match change {
            AuthorizedChange::Prepared(prepared) => prepared.preview(),
            AuthorizedChange::Retained(retained) => retained.0.preview(),
        })
    }

    /// The same authorization, carrying the mutation that was prepared from it.
    #[must_use]
    pub fn with_prepared(mut self, prepared: PreparedFileMutation<'c>) -> Self {
        self.targets = AuthorizedTargets::Prepared(Box::new(prepared));
        self
    }

    /// The same authorization, carrying the one approval it can be answered with.
    #[must_use]
    pub fn with_grant_offer(mut self, offer: FileGrantOffer) -> Self {
        self.grant_offer = Some(offer);
        self
    }

    /// The same authorization, naming what the approval would be for.
    #[must_use]
    pub const fn with_approval_intent(mut self, intent: FileApprovalIntent) -> Self {
        self.approval_intent = Some(intent);
        self
    }

    /// The same authorization, noting that saying the file already matches is
    /// itself a disclosure the user has to allow.
    #[must_use]
    pub const fn requiring_read_disclosure(mut self) -> Self {
        self.read_disclosure_required = true;
        self
    }

    /// The decoded call.
    #[must_use]
    pub const fn input(&self) -> &MutationInput {
        &self.input
    }

    /// The proof, whether or not the mutation was prepared.
    #[must_use]
    pub fn policy_targets(&self) -> &PolicyEvaluatedFileTargets {
        match &self.targets {
            AuthorizedTargets::Resolved(targets) => targets,
            AuthorizedTargets::Prepared(prepared) => prepared.policy_targets(),
        }
    }

    /// The prepared mutation, if admission got that far.
    #[must_use]
    pub fn prepared(&self) -> Option<&PreparedFileMutation<'c>> {
        match &self.targets {
            AuthorizedTargets::Resolved(_) => None,
            AuthorizedTargets::Prepared(prepared) => Some(prepared),
        }
    }

    /// The one approval this call can be answered with.
    #[must_use]
    pub const fn grant_offer(&self) -> Option<&FileGrantOffer> {
        self.grant_offer.as_ref()
    }

    /// What the approval would be for.
    #[must_use]
    pub const fn approval_intent(&self) -> Option<FileApprovalIntent> {
        self.approval_intent
    }

    /// Whether telling the model the file already matches needs an approval.
    #[must_use]
    pub const fn read_disclosure_required(&self) -> bool {
        self.read_disclosure_required
    }
}

#[cfg(test)]
mod tests;
