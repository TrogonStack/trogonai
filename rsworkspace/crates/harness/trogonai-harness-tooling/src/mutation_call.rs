//! Turning a tool call into a change to a file, before anybody decides about it.
//!
//! Preparation happens before admission because a person cannot be asked about
//! arguments: they can only be asked about a change to a named file. Resolving
//! the path is also what produces the proof of what reaching it would touch, and
//! that proof is what a later write is checked against.

use trogonai_harness_contracts::ToolError;
use trogonai_harness_contracts::mutation::{
    MutationInput, ResolutionFailure, ResolvedFileMutationTargets, TraversalScope,
};
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_types::{ContentHash, ContentHasher, ToolCall, ToolCallId, ToolName};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::registry::Registry;

/// Why a call could not be prepared as a change to a file.
///
/// The arms are separate here because the caller shows the model the text and nothing else, so
/// the text has to be reproduced exactly, and a message built at three call sites is a message
/// that drifts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MutationCallError {
    /// Nothing is registered under the name the call used.
    #[error("file mutation tool is not registered")]
    NotRegistered,
    /// Something is registered under that name, and its calls are not changes
    /// to a file.
    #[error("unsupported file mutation tool")]
    Unsupported,
    /// The arguments do not describe a change this tool can make.
    #[error("{0}")]
    Arguments(String),
    /// The path could not be resolved into a proof of what it would touch.
    #[error("file mutation target resolution failed: {}", .0.tag_name())]
    Resolution(ResolutionFailure),
}

/// The name [`MutationCallError`] had before every error type ended in `Error`.
pub type MutationCallFailure = MutationCallError;

/// What one call to a file mutation tool turned out to be.
///
/// Holds the proof beside the change, because neither is worth anything alone:
/// the change says what to write, and the proof says which entry, on which
/// device, the decision was made about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedFileMutationCall {
    call_id: ToolCallId,
    tool_name: ToolName,
    arguments_hash: ContentHash,
    workspace_root: WorkspaceRoot,
    input: MutationInput,
    targets: ResolvedFileMutationTargets,
    retained: Option<trogonai_harness_contracts::RetainedMutation>,
}

impl PreparedFileMutationCall {
    /// The host lease, retained from preparation through admission and execution.
    #[must_use]
    pub fn retained(&self) -> Option<&trogonai_harness_contracts::RetainedMutation> {
        self.retained.as_ref()
    }

    /// Replaces the lexical projection with the actual host-retained proof.
    ///
    /// # Errors
    /// Returns a refusal when the resource belongs to another call, workspace, or classified target.
    pub fn with_retained(
        mut self,
        retained: trogonai_harness_contracts::RetainedMutation,
    ) -> Result<Self, MutationCallError> {
        let call = retained.0.call();
        if call.id != self.call_id
            || call.name != self.tool_name
            || ContentHash::of(call.arguments_json.as_bytes()) != self.arguments_hash
            || Some(retained.0.proof().anchor_path()) != self.workspace_root.as_path().to_str()
            || retained.0.proof().canonical_target_path() != self.targets.canonical_target_path()
        {
            return Err(MutationCallError::Arguments(
                "retained mutation does not match call, workspace, and classified target".into(),
            ));
        }
        self.targets = retained.0.proof().clone();
        self.retained = Some(retained);
        Ok(self)
    }

    /// The call this was prepared for.
    #[must_use]
    pub const fn call_id(&self) -> &ToolCallId {
        &self.call_id
    }

    /// The digest of the arguments as the model sent them.
    ///
    /// A preparation is kept across the decision it is being made for, and the
    /// call that eventually runs has to be the call that was approved. The
    /// digest is what says so without keeping the arguments themselves.
    #[must_use]
    pub const fn arguments_hash(&self) -> ContentHash {
        self.arguments_hash
    }

    /// The workspace this was resolved against.
    #[must_use]
    pub const fn workspace_root(&self) -> &WorkspaceRoot {
        &self.workspace_root
    }

    /// The change the call asks for.
    #[must_use]
    pub const fn input(&self) -> &MutationInput {
        &self.input
    }

    /// What reaching the target would touch.
    #[must_use]
    pub const fn targets(&self) -> &ResolvedFileMutationTargets {
        &self.targets
    }

    /// The entry the change is aimed at.
    #[must_use]
    pub fn target_path(&self) -> &str {
        self.targets.canonical_target_path()
    }

    /// What this call is, for a target outside the workspace.
    #[must_use]
    pub fn external_action_identity(&self) -> Option<FileMutationActionIdentity> {
        if self.targets.anchor().scope != TraversalScope::External {
            return None;
        }
        Some(FileMutationActionIdentity::of(self.target_path(), &self.input))
    }

    /// Whether this preparation is still the call it was prepared for.
    ///
    /// Preparation and admission are separate steps, and a caller holding both a preparation
    /// and a call has to be able to say they belong together before acting on either. The
    /// registered tool, not its name, decided which change was prepared, so the name is
    /// compared as sent.
    #[must_use]
    pub fn matches(&self, call: &ToolCall, root: &WorkspaceRoot) -> bool {
        self.tool_name == call.name
            && self.call_id == call.id
            && &self.workspace_root == root
            && self.arguments_hash == ContentHash::of(call.arguments_json.as_bytes())
    }

    /// Hands out the change and the proof together.
    ///
    /// Moving out of `self` consumes it, so the pair cannot be separated and there is no
    /// half-taken preparation to assert about.
    #[must_use]
    pub fn into_parts(self) -> (MutationInput, ResolvedFileMutationTargets) {
        (self.input, self.targets)
    }
}

/// What one change to a file outside the workspace is, whatever call carried it.
///
/// Fixed size on purpose: it is retained for a turn, and retaining the decoded arguments or the
/// proof instead would keep a megabyte of content alive to answer a question about sameness.
///
/// The sentinel exists to fill the second hash of a write, and two calls compare equal on
/// exactly the same terms without it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileMutationActionIdentity {
    /// Replacing a file's contents.
    Write {
        /// The entry being written.
        target: ContentHash,
        /// What would be written.
        content: ContentHash,
    },
    /// Replacing spans of a file's contents.
    Edit {
        /// The entry being edited.
        target: ContentHash,
        /// The texts to find, in order.
        old_string: ContentHash,
        /// The texts to put in their place, in order.
        new_string: ContentHash,
    },
}

impl FileMutationActionIdentity {
    /// What a change to `canonical_target_path` is.
    #[must_use]
    pub fn of(canonical_target_path: &str, input: &MutationInput) -> Self {
        let target = ContentHash::of(canonical_target_path.as_bytes());
        match input {
            MutationInput::Write { content, .. } => Self::Write {
                target,
                content: ContentHash::of(content.as_bytes()),
            },
            MutationInput::Edit { edits, .. } => Self::Edit {
                target,
                old_string: joined(edits.iter().map(|edit| edit.old_string.as_str())),
                new_string: joined(edits.iter().map(|edit| edit.new_string.as_str())),
            },
        }
    }
}

/// One digest over every replacement's side, in order.
///
/// A single replacement hashes its text alone, so a single-edit call keeps the
/// identity it always had; several are length-prefixed so no two lists of
/// texts share a digest.
fn joined<'a>(mut texts: impl ExactSizeIterator<Item = &'a str>) -> ContentHash {
    if texts.len() == 1
        && let Some(text) = texts.next()
    {
        return ContentHash::of(text.as_bytes());
    }
    let mut hasher = ContentHasher::new();
    for text in texts {
        hasher.update(&(text.len() as u64).to_le_bytes());
        hasher.update(text.as_bytes());
    }
    hasher.finish()
}

/// Reads a call as a change to a file, and resolves what it would touch.
///
/// # Errors
///
/// Returns [`MutationCallError`] carrying the text the model is shown. Every
/// arm is something the model can act on, which is why the call is refused here
/// rather than allowed to reach a person as an approval nobody can answer.
pub async fn prepare_file_mutation_call(
    registry: &Registry,
    preparer: &FileTargetPreparer,
    root: &WorkspaceRoot,
    call: &ToolCall,
) -> Result<PreparedFileMutationCall, MutationCallError> {
    let tool = registry.get(&call.name).ok_or(MutationCallError::NotRegistered)?;
    let mutation = tool.file_mutation().ok_or(MutationCallError::Unsupported)?;

    let arguments = serde_json::from_str::<serde_json::Value>(&call.arguments_json)
        .map_err(|error| MutationCallError::Arguments(format!("arguments were not valid JSON: {error}")))?;
    let input = mutation.mutation_input(&arguments).map_err(refusal)?;

    let targets = preparer
        .prepare(root, &input)
        .await
        .map_err(MutationCallError::Resolution)?;

    Ok(PreparedFileMutationCall {
        call_id: call.id.clone(),
        tool_name: call.name.clone(),
        arguments_hash: ContentHash::of(call.arguments_json.as_bytes()),
        workspace_root: root.clone(),
        input,
        targets,
        retained: None,
    })
}

/// The text a tool refusing its own arguments produces.
fn refusal(error: ToolError) -> MutationCallError {
    match error {
        ToolError::InvalidArguments(reason) | ToolError::Denied(reason) => MutationCallError::Arguments(reason),
        other => MutationCallError::Arguments(other.to_string()),
    }
}
