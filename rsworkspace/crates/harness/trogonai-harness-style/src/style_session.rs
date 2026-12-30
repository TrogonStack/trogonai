//! One session run the way a style says, prompt by prompt.

mod constants;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_acp::embedding::{CommandResult, Disposition, SessionRuntime, TurnTask};
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_types::path::is_absolute;
use trogonai_harness_types::{SessionId, TurnId, TurnPresentationOutcome};

use crate::instructions::{
    DiscoveredInstruction, InstructionDiscovery, Instructions, InstructionsError, append_discovered_to_system_prompt,
    discover_instructions, prepend_discovered,
};
use crate::model_call_plugin::ModelCallPlugin;
use crate::opening::{Opening, OpeningContext, OpeningError, compose_opening};
use crate::session_files::SessionFiles;
use crate::style::{InstructionPlacement, Style};

use constants::PROMPT_REQUEST_PREFIX;

/// A session that speaks with the style's prompt, runs the style's call hook
/// and hands back each prompt's final answer.
pub struct StyleSession<T> {
    runtime: SessionRuntime<T>,
    paths: SessionFiles,
    instructions: Option<Instructions>,
    discovered: Vec<DiscoveredInstruction>,
    opening: Option<OpeningContext>,
    placement: InstructionPlacement,
    prompts: Cell<u64>,
    observed: Rc<Observed>,
    style_hook: Option<Arc<dyn ModelCallHook>>,
}

/// What one prompt ended with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    /// The text of the model's last reply, the one that made no tool call.
    pub answer: String,
    /// The notices the session showed while the prompt ran, in order.
    pub notices: Vec<String>,
}

/// Why a style session did not start or a prompt did not finish.
#[derive(Debug, thiserror::Error)]
pub enum StyleSessionError {
    /// Neither the runtime nor the caller supplied a directory for the style's files.
    #[error("the session keeps no files on disk")]
    NoDirectory,
    /// The caller supplied a relative path or a directory inside the workspace.
    #[error("the portable session needs an absolute private directory outside the workspace")]
    InvalidDirectory,
    /// The workspace's guidance file exists and could not be used.
    #[error(transparent)]
    Instructions(#[from] InstructionsError),
    /// Opening context could not be composed from the granted files.
    #[error(transparent)]
    Opening(#[from] OpeningError),
    /// The session would not take the prompt.
    #[error("the prompt was refused: {0}")]
    Refused(String),
    /// The prompt started and did not finish.
    #[error("the prompt failed: {0}")]
    Failed(String),
}

impl<T: HttpTransport + Clone + 'static> StyleSession<T> {
    /// Start a portable session with a private directory in the granted filesystem.
    ///
    /// The caller owns the directory and keeps it separate from the workspace.
    /// A runtime with its own session directory continues to use it.
    ///
    /// # Errors
    /// Fails if the private directory is invalid or a selected guidance file cannot be read.
    pub async fn start_in(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        workspace: &Path,
        directory: &Path,
    ) -> Result<Self, StyleSessionError> {
        let discovery = InstructionDiscovery::workspace_root(workspace, style.instruction_files);
        Self::take_over(style, runtime, files, &discovery, None, 0, Some(directory)).await
    }

    /// Resume a portable session with the same private directory as [`Self::start_in`].
    ///
    /// # Errors
    /// Fails if the private directory is invalid or a selected guidance file cannot be read.
    pub async fn resume_in(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        workspace: &Path,
        directory: &Path,
    ) -> Result<Self, StyleSessionError> {
        let discovery = InstructionDiscovery::workspace_root(workspace, style.instruction_files);
        Self::take_over(style, runtime, files, &discovery, None, 1, Some(directory)).await
    }

    /// Takes over `runtime`, an open session, and runs it as `style` says.
    ///
    /// The style's files go in the session's own directory. The guidance file
    /// is read once, from `workspace` through `files`, and goes where the
    /// style places it: in front of prompts, or at the end of the system
    /// prompt for the whole session. The style's call hook writes through
    /// `files` too.
    ///
    /// # Errors
    /// Fails when the session keeps no files on disk, or when a guidance file
    /// exists and cannot be read.
    pub async fn start(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        workspace: &Path,
    ) -> Result<Self, StyleSessionError> {
        Self::start_with_discovery(
            style,
            runtime,
            files,
            &InstructionDiscovery::workspace_root(workspace, style.instruction_files),
        )
        .await
    }

    /// Like [`Self::start`] with an explicit guidance policy and host grant.
    ///
    /// # Errors
    /// Fails if the session has no directory or a selected file cannot be read.
    pub async fn start_with_discovery(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
    ) -> Result<Self, StyleSessionError> {
        Self::take_over(style, runtime, files, discovery, None, 0, None).await
    }

    /// Like [`Self::start_with_discovery`], composing `opening` for the first prompt
    /// or the system prompt.
    ///
    /// # Errors
    /// Fails if the session has no directory, a selected file cannot be read,
    /// or the opening cannot be composed.
    pub async fn start_with_opening(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
        opening: &Opening<'_>,
    ) -> Result<Self, StyleSessionError> {
        let composed = compose_opening(files.as_ref(), discovery, opening).await?;
        Self::take_over(style, runtime, files, discovery, Some(composed), 0, None).await
    }

    /// Takes over `runtime`, a session loaded again after an earlier run
    /// prompted it, and runs it as `style` says, as [`Self::start`] does.
    ///
    /// The session's first prompt is behind it, so guidance the style puts
    /// in front of the first prompt is not put in front of the next one: the
    /// session already carries it.
    ///
    /// # Errors
    /// Fails as [`Self::start`] does.
    pub async fn resume(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        workspace: &Path,
    ) -> Result<Self, StyleSessionError> {
        Self::resume_with_discovery(
            style,
            runtime,
            files,
            &InstructionDiscovery::workspace_root(workspace, style.instruction_files),
        )
        .await
    }

    /// Like [`Self::resume`] with an explicit guidance policy and host grant.
    ///
    /// # Errors
    /// Fails if the session has no directory or a selected file cannot be read.
    pub async fn resume_with_discovery(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
    ) -> Result<Self, StyleSessionError> {
        Self::take_over(style, runtime, files, discovery, None, 1, None).await
    }

    /// Like [`Self::resume_with_discovery`], composing `opening` again so a
    /// resumed system prompt still carries it, without repeating first-user
    /// context.
    ///
    /// # Errors
    /// Fails as [`Self::start_with_opening`] does.
    pub async fn resume_with_opening(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
        opening: &Opening<'_>,
    ) -> Result<Self, StyleSessionError> {
        let composed = compose_opening(files.as_ref(), discovery, opening).await?;
        Self::take_over(style, runtime, files, discovery, Some(composed), 1, None).await
    }

    /// Compose an opening with granted host facts and portable session storage.
    /// On resume, first-user guidance is already present in the retained history.
    ///
    /// # Errors
    /// Returns the same errors as [`Self::start_with_opening`] and rejects a
    /// private directory inside the workspace.
    pub async fn open_in(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
        opening: &Opening<'_>,
        directory: &Path,
        resume: bool,
    ) -> Result<Self, StyleSessionError> {
        let composed = compose_opening(files.as_ref(), discovery, opening).await?;
        Self::take_over(
            style,
            runtime,
            files,
            discovery,
            Some(composed),
            u64::from(resume),
            Some(directory),
        )
        .await
    }

    async fn take_over(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        discovery: &InstructionDiscovery<'_>,
        opening: Option<OpeningContext>,
        prompted: u64,
        private_directory: Option<&Path>,
    ) -> Result<Self, StyleSessionError> {
        let paths = session_files(runtime.directory().as_deref(), private_directory, discovery.workspace)?;
        let discovered = discover_instructions(files.as_ref(), discovery).await?;
        let instructions = discovered.first().map(DiscoveredInstruction::as_instructions);
        let policy = (style.definition)(&paths).policy();
        let policy = if let Some(system) = opening.as_ref().and_then(OpeningContext::system_prompt) {
            let shared = policy.shared();
            PromptPolicy::new(system.to_owned())
                .with_turn_guidance(shared.turn_guidance().to_owned())
                .with_finish_review(shared.finish_review().unwrap_or_default().to_owned())
        } else if style.instruction_placement == InstructionPlacement::InSystemPrompt && !discovered.is_empty() {
            let shared = policy.shared();
            PromptPolicy::new(append_discovered_to_system_prompt(&discovered, shared.system_prompt()))
                .with_turn_guidance(shared.turn_guidance().to_owned())
                .with_finish_review(shared.finish_review().unwrap_or_default().to_owned())
        } else {
            policy
        };
        runtime.use_prompt_policy(policy);
        let style_hook = style.call_hook.map(|hook| hook(files, paths.clone()));
        if let Some(hook) = &style_hook {
            runtime.use_model_call_hook(Arc::clone(hook));
        }
        if !style.title_call {
            runtime.skip_title_call();
        }
        let observed = Rc::new(Observed::default());
        runtime.observe(observed.clone()).await;
        Ok(Self {
            runtime,
            paths,
            instructions,
            discovered,
            opening,
            placement: style.instruction_placement,
            prompts: Cell::new(prompted),
            observed,
            style_hook,
        })
    }

    /// Runs `plugin` around every later model call of this session, after
    /// the style's own call hook when it has one.
    pub fn use_model_call_plugin(&self, plugin: ModelCallPlugin) {
        self.runtime.use_model_call_hook(plugin.hook(self.style_hook.clone()));
    }

    /// The session this runs, as the store names it.
    #[must_use]
    pub fn id(&self) -> &SessionId {
        self.runtime.id()
    }

    /// Install a source event observer alongside the style's reply collection.
    pub fn observe(&self, observer: Rc<dyn SessionObserver>) {
        *self.observed.listener.borrow_mut() = Some(observer);
    }

    /// Where this session keeps the style's files.
    #[must_use]
    pub const fn paths(&self) -> &SessionFiles {
        &self.paths
    }

    /// All guidance in placement order.
    #[must_use]
    pub fn discovered(&self) -> &[DiscoveredInstruction] {
        &self.discovered
    }

    /// The first guidance file, when there is one.
    #[must_use]
    pub const fn instructions(&self) -> Option<&Instructions> {
        self.instructions.as_ref()
    }

    /// Answer a permission request received through [`Self::observe`].
    pub fn respond_permission(
        &self,
        request_id: &str,
        permission_id: trogonai_harness_output::session_event::PermissionRequestId,
        choice: trogonai_harness_acp::prompt::permission_option::PermissionOption,
    ) -> trogonai_harness_acp::embedding::CommandResult {
        self.runtime.respond_permission(request_id, permission_id, choice)
    }

    /// Runs `text` to the end and returns the model's final answer.
    ///
    /// # Errors
    /// Fails when the session refuses the prompt or the turn ends in failure.
    pub async fn prompt(&self, text: &str) -> Result<Reply, StyleSessionError> {
        let index = self.prompts.get();
        self.prompts.set(index.saturating_add(1));
        let text = if let Some(opening) = &self.opening {
            prompt_with_opening(index, Some(opening), text)
        } else {
            prompt_with_discovered(self.placement, index, &self.discovered, text)
        };
        let request_id = format!("{PROMPT_REQUEST_PREFIX}{index}");
        self.observed.begin();
        let (admitted, task) = self.runtime.prompt(&request_id, &text, &[]).await;
        self.finish(&request_id, admitted, task).await
    }

    /// Continue a journaled turn after reopening in a host with no prior output.
    /// The runtime checks the captured authority and recovers the original input.
    ///
    /// # Errors
    /// Fails if the runtime refuses recovery or the resumed turn fails.
    pub async fn resume_in_fresh_host(&self) -> Result<Reply, StyleSessionError> {
        let request_id = format!("style-resume-{}", self.prompts.get());
        self.observed.begin();
        let (admitted, task) = self.runtime.resume_in_fresh_host(&request_id).await;
        self.finish(&request_id, admitted, task).await
    }

    async fn finish(
        &self,
        request_id: &str,
        admitted: CommandResult,
        task: Option<TurnTask>,
    ) -> Result<Reply, StyleSessionError> {
        let Some(task) = task else {
            return Err(StyleSessionError::Refused(
                admitted
                    .message
                    .unwrap_or_else(|| format!("{:?}", admitted.disposition)),
            ));
        };
        task.await;
        let finished = self.runtime.result(request_id);
        let observed = self.observed.take();
        match (finished.disposition, observed.failure) {
            (Disposition::Accepted, None) => Ok(Reply {
                answer: observed.answer,
                notices: observed.notices,
            }),
            (_, Some(failure)) => Err(StyleSessionError::Failed(failure)),
            (disposition, None) => Err(StyleSessionError::Failed(
                finished.message.unwrap_or_else(|| format!("{disposition:?}")),
            )),
        }
    }

    /// Ends the session.
    pub fn close(self) {
        self.runtime.close();
    }
}

fn session_files(
    runtime_directory: Option<&Path>,
    private_directory: Option<&Path>,
    workspace: &Path,
) -> Result<SessionFiles, StyleSessionError> {
    if let Some(directory) = runtime_directory {
        return Ok(SessionFiles::in_directory(directory));
    }
    let directory = private_directory.ok_or(StyleSessionError::NoDirectory)?;
    if [directory, workspace]
        .iter()
        .any(|path| !is_absolute(path) || path.components().any(|part| part == std::path::Component::ParentDir))
        || directory.starts_with(workspace)
        || workspace.starts_with(directory)
    {
        return Err(StyleSessionError::InvalidDirectory);
    }
    Ok(SessionFiles::in_directory(directory))
}

/// The prompt text after the style's guidance placement.
///
/// Resume starts at prompt index 1, so guidance that belongs only on the first
/// prompt is not put in front of the next one.
pub(super) fn prompt_with_discovered(
    placement: InstructionPlacement,
    index: u64,
    discovered: &[DiscoveredInstruction],
    text: &str,
) -> String {
    if discovered.is_empty() || !placement.applies_to(index) {
        text.to_owned()
    } else {
        prepend_discovered(discovered, text)
    }
}

/// The prompt text after opening context, when a session composed one.
///
/// Resume starts at prompt index 1, so a first-user opening is not repeated.
pub(super) fn prompt_with_opening(index: u64, opening: Option<&OpeningContext>, text: &str) -> String {
    match opening {
        Some(opening) if index == 0 => opening.apply_first_prompt(text),
        _ => text.to_owned(),
    }
}

/// What the session showed during the prompt that is running.
#[derive(Default)]
struct Observed {
    turn: RefCell<Turn>,
    listener: RefCell<Option<Rc<dyn SessionObserver>>>,
}

#[derive(Default)]
struct Turn {
    generating: Option<trogonai_harness_types::StepId>,
    answer: String,
    notices: Vec<String>,
    failure: Option<String>,
}

impl Observed {
    fn begin(&self) {
        *self.turn.borrow_mut() = Turn::default();
    }

    fn take(&self) -> Turn {
        std::mem::take(&mut *self.turn.borrow_mut())
    }
}

impl SessionObserver for Observed {
    fn observe(&self, session_id: &SessionId, turn_id: TurnId, event: SessionEvent) {
        let listener = self.listener.borrow().clone();
        if let Some(listener) = listener {
            listener.observe(session_id, turn_id, event.clone());
        }
        let mut turn = self.turn.borrow_mut();
        match event {
            SessionEvent::TextChunk {
                origin: TextOrigin::Assistant,
                text,
            } => turn.answer.push_str(&text),
            SessionEvent::TextChunk {
                origin: TextOrigin::Operational,
                text,
            } => turn.notices.push(text),
            // Text before a tool call is the model thinking aloud; only the
            // reply that ends the prompt is its answer.
            SessionEvent::ToolStarted { .. } => turn.answer.clear(),
            // A cutoff can start another answer without running a tool. Keep
            // streamed chunks within that step together, including after thinking.
            SessionEvent::TurnPhase {
                step_id,
                phase: trogonai_harness_types::TurnPhase::Generating,
            } => {
                if turn
                    .generating
                    .replace(step_id)
                    .is_some_and(|previous| previous != step_id)
                {
                    turn.answer.clear();
                }
            }
            SessionEvent::Error { message } => {
                if turn.failure.is_none() {
                    turn.failure = Some(message);
                }
            }
            SessionEvent::TurnFinished {
                outcome: TurnPresentationOutcome::Failed | TurnPresentationOutcome::Interrupted,
            } if turn.failure.is_none() => {
                turn.failure = Some(turn.notices.last().cloned().unwrap_or_default());
            }
            _ => {}
        }
    }
}
