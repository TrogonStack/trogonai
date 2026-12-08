//! The question a person is asked before a call runs.

use core::mem::size_of;

use trogonai_harness_contracts::{
    FileApprovalIntent, FileApprovalScope, MAX_EXTERNAL_SCOPE_TAIL_BYTES, MutationOperation,
};
use trogonai_harness_text::{
    FileChangePreview, MAX_ENCODED_LABEL_BYTES, MAX_REQUEST_PROJECTION_BYTES, PreviewRow, PreviewValidationError,
    TerminalSafe, mask_secrets,
};

mod constants;
pub use constants::{
    MAX_EXPLANATION_BYTES, MAX_FILE_REQUEST_FOOTPRINT_BYTES, MAX_REPOSITORY_GIT_PROGRAM_BYTES,
    MAX_REPOSITORY_GIT_PROGRAMS_BYTES, MAX_SUBAGENT_ORIGIN_BYTES, MAX_TOOL_ARGUMENTS_PREVIEW_BYTES,
    REPOSITORY_GIT_PROGRAMS_HEADING, REPOSITORY_GIT_PROGRAMS_INCOMPLETE,
};

/// Who the call being asked about belongs to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum RequestOrigin {
    /// The session the person is looking at.
    #[default]
    ActiveSession,
    /// A subagent running under it, by name.
    Subagent(String),
}

impl RequestOrigin {
    /// How much of the footprint this origin spends.
    fn charge(&self) -> Result<usize, RequestError> {
        match self {
            Self::ActiveSession => Ok(0),
            Self::Subagent(child_name) => {
                if child_name.len() > MAX_SUBAGENT_ORIGIN_BYTES {
                    return Err(RequestError::SubagentOriginTooLong);
                }
                Ok(child_name.len())
            }
        }
    }
}

/// The change a file mutation is asking permission for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileApprovalRequest {
    operation: MutationOperation,
    intent: FileApprovalIntent,
    preview: FileChangePreview<String>,
    scope: FileApprovalScope,
}

impl FileApprovalRequest {
    /// A request to make this change, as far as this scope reaches.
    #[must_use]
    pub const fn new(
        operation: MutationOperation,
        intent: FileApprovalIntent,
        preview: FileChangePreview<String>,
        scope: FileApprovalScope,
    ) -> Self {
        Self {
            operation,
            intent,
            preview,
            scope,
        }
    }

    /// Which tool asked.
    #[must_use]
    pub const fn operation(&self) -> MutationOperation {
        self.operation
    }

    /// Whether the answer permits the change or only saying it is unnecessary.
    #[must_use]
    pub const fn intent(&self) -> FileApprovalIntent {
        self.intent
    }

    /// The change, as the person is shown it.
    #[must_use]
    pub const fn preview(&self) -> &FileChangePreview<String> {
        &self.preview
    }

    /// How far an approval of it reaches.
    #[must_use]
    pub const fn scope(&self) -> &FileApprovalScope {
        &self.scope
    }

    /// How much of the footprint the scope spends.
    fn scope_charge(&self) -> Result<usize, RequestError> {
        match &self.scope {
            FileApprovalScope::WorkspaceFiles => Ok(0),
            FileApprovalScope::ExternalTree(root_tail) => {
                if root_tail.len() > MAX_EXTERNAL_SCOPE_TAIL_BYTES {
                    return Err(RequestError::ScopeProjectionTooLarge);
                }
                Ok(root_tail.len())
            }
        }
    }

    /// How much of one request's projection budget the preview alone spends.
    ///
    /// It is a second ceiling and not the same one: a preview that fits the file footprint can
    /// still be too large to project into a request.
    fn preview_charge(&self) -> Result<usize, RequestError> {
        let mut charge = self.preview.path().as_str().len();
        charge = add(
            charge,
            self.preview
                .lines()
                .len()
                .checked_mul(size_of::<PreviewRow<String>>())
                .ok_or(RequestError::RequestProjectionTooLarge)?,
        )?;
        for row in self.preview.lines() {
            charge = add(charge, row.text().len())?;
        }
        if charge > MAX_REQUEST_PROJECTION_BYTES {
            return Err(RequestError::RequestProjectionTooLarge);
        }
        Ok(charge)
    }
}

/// Why a request cannot be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RequestError {
    /// The label is longer than a prompt can carry.
    #[error("the label exceeds the request projection limit")]
    LabelTooLong,
    /// The explanation is longer than a prompt can carry.
    #[error("the explanation exceeds the request projection limit")]
    ExplanationTooLong,
    /// The argument projection is longer than a prompt can carry.
    #[error("the tool arguments preview exceeds the request projection limit")]
    ToolArgumentsPreviewTooLong,
    /// The name of the subagent asking is longer than a prompt can carry.
    #[error("the subagent origin exceeds the request projection limit")]
    SubagentOriginTooLong,
    /// The external tree an approval would reach is named by too much text.
    #[error("the approval scope exceeds the request projection limit")]
    ScopeProjectionTooLarge,
    /// Everything together is more than one prompt is given.
    #[error("the request exceeds the projection one approval is given")]
    RequestProjectionTooLarge,
    /// The change itself is not one that can be shown.
    #[error(transparent)]
    Preview(#[from] PreviewValidationError),
}

/// One question, with everything a surface needs to ask it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    id: u64,
    label: String,
    origin: RequestOrigin,
    explanation: Option<String>,
    tool_arguments_preview: Option<String>,
    command: Option<String>,
    repository_git_programs: Vec<String>,
    repository_git_programs_incomplete: bool,
    file: Option<FileApprovalRequest>,
    amendment_allowed: bool,
    confirmation_only: bool,
}

impl PermissionRequest {
    /// A question about a call, by the label the person reads.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::LabelTooLong`] when the label alone is more than
    /// a prompt can carry.
    pub fn new(id: u64, label: impl Into<String>) -> Result<Self, RequestError> {
        Self {
            id,
            label: label.into(),
            origin: RequestOrigin::ActiveSession,
            explanation: None,
            tool_arguments_preview: None,
            command: None,
            repository_git_programs: Vec::new(),
            repository_git_programs_incomplete: false,
            file: None,
            amendment_allowed: true,
            confirmation_only: false,
        }
        .sealed()
    }

    /// The same question, under the number the runtime hands out.
    ///
    /// A question is built where the call is decided and numbered where it is
    /// queued, so that an answer names the question it answers and not the one
    /// that replaced it.
    #[must_use]
    pub fn numbered(mut self, id: u64) -> Self {
        self.id = id;
        self
    }

    /// The same question, asked on behalf of a subagent.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::SubagentOriginTooLong`] when the name is longer
    /// than a prompt can carry, or [`RequestError::RequestProjectionTooLarge`]
    /// when it no longer fits beside everything else.
    pub fn from_subagent(mut self, child_name: impl Into<String>) -> Result<Self, RequestError> {
        self.origin = RequestOrigin::Subagent(child_name.into());
        self.sealed()
    }

    /// The same question, with the sentence saying why it is being asked.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::ExplanationTooLong`] when the sentence is longer
    /// than a prompt can carry.
    pub fn explaining(mut self, explanation: impl Into<String>) -> Result<Self, RequestError> {
        self.explanation = Some(explanation.into());
        self.sealed()
    }

    /// The same question, showing what the call was going to be given.
    ///
    /// These bytes are untrusted: they are a projection of arguments a model or
    /// an MCP server produced, kept for display only. Execution reads the
    /// original payload, never this.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::ToolArgumentsPreviewTooLong`] when the projection
    /// is longer than a prompt can carry.
    pub fn showing_arguments(mut self, preview: impl Into<String>) -> Result<Self, RequestError> {
        self.tool_arguments_preview = Some(preview.into());
        self.sealed()
    }

    /// The same question, about this command line.
    #[must_use]
    pub fn about_a_command(mut self, command: impl Into<String>) -> Self {
        self.command = Some(command.into());
        self
    }

    /// The same question, showing what the repository's git config makes the
    /// command run: hooks, an ssh command, an `uploadpack`, and the rest. None
    /// of it is on the command line, and all of it runs when the command does.
    ///
    /// The lines are untrusted text from the repository, so each is masked
    /// for secrets and escaped before it is kept, then cut to
    /// [`MAX_REPOSITORY_GIT_PROGRAM_BYTES`], and the list to
    /// [`MAX_REPOSITORY_GIT_PROGRAMS_BYTES`]. Masking comes first, so a cut
    /// cannot leave half a secret showing. Anything cut, or `incomplete` from
    /// the scan, leaves the list marked incomplete, so a person is told there
    /// is more than they see.
    #[must_use]
    pub fn showing_repository_git_programs(mut self, programs: Vec<String>, incomplete: bool) -> Self {
        let mut kept = Vec::with_capacity(programs.len());
        let mut total = 0usize;
        let mut incomplete = incomplete;
        let count = programs.len();
        for (index, program) in programs.into_iter().enumerate() {
            let masked = mask_secrets(&program);
            let shown = TerminalSafe::encode(masked.as_str().as_bytes(), MAX_REPOSITORY_GIT_PROGRAM_BYTES);
            incomplete |= shown.was_truncated();
            let shown = shown.into_string();
            if total + shown.len() > MAX_REPOSITORY_GIT_PROGRAMS_BYTES {
                kept.push(format!("{} more not shown", count - index));
                incomplete = true;
                break;
            }
            total += shown.len();
            kept.push(shown);
        }
        self.repository_git_programs = kept;
        self.repository_git_programs_incomplete = incomplete;
        self
    }

    /// The same question, about this change to a file.
    ///
    /// # Errors
    ///
    /// Returns [`RequestError::RequestProjectionTooLarge`] when the change is
    /// more than one prompt can show.
    pub fn about_a_file(mut self, file: FileApprovalRequest) -> Result<Self, RequestError> {
        self.file = Some(file);
        self.sealed()
    }

    /// The same question, with the answer not open to being amended.
    #[must_use]
    pub const fn without_amendment(mut self) -> Self {
        self.amendment_allowed = false;
        self
    }

    /// The same question, where the only answer is whether to go ahead.
    #[must_use]
    pub const fn confirming_only(mut self) -> Self {
        self.confirmation_only = true;
        self
    }

    /// Which question this is.
    #[must_use]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// What the person reads as the thing being permitted.
    #[must_use]
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Who the call belongs to.
    #[must_use]
    pub const fn origin(&self) -> &RequestOrigin {
        &self.origin
    }

    /// Why the question is being asked, when there is a reason to give.
    #[must_use]
    pub fn explanation(&self) -> Option<&str> {
        self.explanation.as_deref()
    }

    /// What the call was going to be given, as untrusted display text.
    #[must_use]
    pub fn tool_arguments_preview(&self) -> Option<&str> {
        self.tool_arguments_preview.as_deref()
    }

    /// The command line the question is about, when it is about one.
    #[must_use]
    pub fn command(&self) -> Option<&str> {
        self.command.as_deref()
    }

    /// What the repository's git config makes the command run, one line
    /// each, already masked and escaped.
    #[must_use]
    pub fn repository_git_programs(&self) -> &[String] {
        &self.repository_git_programs
    }

    /// Whether git may run more than [`Self::repository_git_programs`] lists.
    #[must_use]
    pub const fn repository_git_programs_incomplete(&self) -> bool {
        self.repository_git_programs_incomplete
    }

    /// What the repository's git config makes the command run, as the text a
    /// person reads under the command: a heading, one indented line each, and
    /// a note when the list may not be all of it. `None` when there is
    /// nothing to say.
    #[must_use]
    pub fn repository_git_programs_text(&self) -> Option<String> {
        if self.repository_git_programs.is_empty() && !self.repository_git_programs_incomplete {
            return None;
        }
        let mut text = String::from(REPOSITORY_GIT_PROGRAMS_HEADING);
        for program in &self.repository_git_programs {
            text.push_str("\n  ");
            text.push_str(program);
        }
        if self.repository_git_programs_incomplete {
            text.push_str("\n  ");
            text.push_str(REPOSITORY_GIT_PROGRAMS_INCOMPLETE);
        }
        Some(text)
    }

    /// The change the question is about, when it is about one.
    #[must_use]
    pub const fn file(&self) -> Option<&FileApprovalRequest> {
        self.file.as_ref()
    }

    /// The change the question is about, taken by value so a surface can hand
    /// its preview on without copying it.
    #[must_use]
    pub fn into_file(self) -> Option<FileApprovalRequest> {
        self.file
    }

    /// Whether the answer may be amended rather than only given.
    #[must_use]
    pub const fn amendment_allowed(&self) -> bool {
        self.amendment_allowed
    }

    /// Whether the only answer is whether to go ahead.
    #[must_use]
    pub const fn confirmation_only(&self) -> bool {
        self.confirmation_only
    }

    /// How much a file request spends of what one approval is given.
    #[must_use]
    pub fn file_footprint(&self) -> Option<usize> {
        self.file
            .as_ref()
            .map(|file| self.footprint_with(file).unwrap_or(usize::MAX))
    }

    /// Every bound this request has to be within, checked together.
    fn sealed(self) -> Result<Self, RequestError> {
        if self.label.len() > MAX_ENCODED_LABEL_BYTES {
            return Err(RequestError::LabelTooLong);
        }
        if let Some(file) = &self.file {
            file.preview_charge()?;
            let footprint = self.footprint_with(file)?;
            if footprint > MAX_FILE_REQUEST_FOOTPRINT_BYTES {
                return Err(RequestError::RequestProjectionTooLarge);
            }
            return Ok(self);
        }
        let mut footprint = self.label.len();
        footprint = add(footprint, self.origin.charge()?)?;
        footprint = add(footprint, self.explanation_charge()?)?;
        footprint = add(footprint, self.arguments_charge()?)?;
        if footprint > MAX_REQUEST_PROJECTION_BYTES {
            return Err(RequestError::RequestProjectionTooLarge);
        }
        Ok(self)
    }

    fn footprint_with(&self, file: &FileApprovalRequest) -> Result<usize, RequestError> {
        let mut footprint = size_of::<Self>();
        footprint = add(footprint, self.label.len())?;
        footprint = add(footprint, self.origin.charge()?)?;
        footprint = add(footprint, self.explanation_charge()?)?;
        footprint = add(footprint, self.arguments_charge()?)?;
        footprint = add(footprint, file.preview.path().as_str().len())?;
        footprint = add(footprint, file.scope_charge()?)?;
        footprint = add(
            footprint,
            file.preview
                .lines()
                .len()
                .checked_mul(size_of::<PreviewRow<String>>())
                .ok_or(RequestError::RequestProjectionTooLarge)?,
        )?;
        for row in file.preview.lines() {
            footprint = add(footprint, row.text().len())?;
        }
        Ok(footprint)
    }

    fn explanation_charge(&self) -> Result<usize, RequestError> {
        let Some(explanation) = &self.explanation else {
            return Ok(0);
        };
        if explanation.len() > MAX_EXPLANATION_BYTES {
            return Err(RequestError::ExplanationTooLong);
        }
        Ok(explanation.len())
    }

    fn arguments_charge(&self) -> Result<usize, RequestError> {
        let Some(preview) = &self.tool_arguments_preview else {
            return Ok(0);
        };
        if preview.len() > MAX_TOOL_ARGUMENTS_PREVIEW_BYTES {
            return Err(RequestError::ToolArgumentsPreviewTooLong);
        }
        Ok(preview.len())
    }
}

fn add(a: usize, b: usize) -> Result<usize, RequestError> {
    a.checked_add(b).ok_or(RequestError::RequestProjectionTooLarge)
}

#[cfg(test)]
mod tests;
