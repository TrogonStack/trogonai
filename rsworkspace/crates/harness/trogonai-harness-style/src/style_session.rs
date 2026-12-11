//! One session run the way a style says, prompt by prompt.

mod constants;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use trogonai_harness_acp::embedding::{Disposition, SessionRuntime};
use trogonai_harness_host::FileSystem;
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_output::session_event::{SessionEvent, SessionObserver, TextOrigin};
use trogonai_harness_types::{SessionId, TurnId, TurnPresentationOutcome};

use crate::instructions::{Instructions, InstructionsError, load_instructions};
use crate::session_files::SessionFiles;
use crate::style::{InstructionPlacement, Style};

use constants::PROMPT_REQUEST_PREFIX;

/// A session that speaks with the style's prompt, runs the style's call hook
/// and hands back each prompt's final answer.
pub struct StyleSession<T> {
    runtime: SessionRuntime<T>,
    paths: SessionFiles,
    instructions: Option<Instructions>,
    placement: InstructionPlacement,
    prompts: Cell<u64>,
    observed: Rc<Observed>,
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
    /// The session keeps no files on disk, so it has nowhere to put the style's files.
    #[error("the session keeps no files on disk")]
    NoDirectory,
    /// The workspace's guidance file exists and could not be used.
    #[error(transparent)]
    Instructions(#[from] InstructionsError),
    /// The session would not take the prompt.
    #[error("the prompt was refused: {0}")]
    Refused(String),
    /// The prompt started and did not finish.
    #[error("the prompt failed: {0}")]
    Failed(String),
}

impl<T: HttpTransport + Clone + 'static> StyleSession<T> {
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
        Self::take_over(style, runtime, files, workspace, 0).await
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
        Self::take_over(style, runtime, files, workspace, 1).await
    }

    async fn take_over(
        style: &Style,
        runtime: SessionRuntime<T>,
        files: Arc<dyn FileSystem>,
        workspace: &Path,
        prompted: u64,
    ) -> Result<Self, StyleSessionError> {
        let directory = runtime.directory().ok_or(StyleSessionError::NoDirectory)?;
        let paths = SessionFiles::in_directory(&directory);
        let instructions = load_instructions(files.as_ref(), workspace, style.instruction_files).await?;
        let policy = (style.definition)(&paths).policy();
        let policy = match &instructions {
            Some(found) if style.instruction_placement == InstructionPlacement::InSystemPrompt => {
                found.join_system_prompt(&policy)
            }
            _ => policy,
        };
        runtime.use_prompt_policy(policy);
        if let Some(hook) = style.call_hook {
            runtime.use_model_call_hook(hook(files, paths.clone()));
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
            placement: style.instruction_placement,
            prompts: Cell::new(prompted),
            observed,
        })
    }

    /// The session this runs, as the store names it.
    #[must_use]
    pub fn id(&self) -> &SessionId {
        self.runtime.id()
    }

    /// Where this session keeps the style's files.
    #[must_use]
    pub const fn paths(&self) -> &SessionFiles {
        &self.paths
    }

    /// The guidance file found in the workspace, when there is one.
    #[must_use]
    pub const fn instructions(&self) -> Option<&Instructions> {
        self.instructions.as_ref()
    }

    /// Runs `text` to the end and returns the model's final answer.
    ///
    /// # Errors
    /// Fails when the session refuses the prompt or the turn ends in failure.
    pub async fn prompt(&self, text: &str) -> Result<Reply, StyleSessionError> {
        let index = self.prompts.get();
        self.prompts.set(index.saturating_add(1));
        let text = match &self.instructions {
            Some(instructions) if self.placement.applies_to(index) => instructions.prepend_to(text),
            _ => text.to_owned(),
        };
        let request_id = format!("{PROMPT_REQUEST_PREFIX}{index}");
        self.observed.begin();
        let (admitted, task) = self.runtime.prompt(&request_id, &text, &[]).await;
        let Some(task) = task else {
            return Err(StyleSessionError::Refused(
                admitted
                    .message
                    .unwrap_or_else(|| format!("{:?}", admitted.disposition)),
            ));
        };
        task.await;
        let finished = self.runtime.result(&request_id);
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

/// What the session showed during the prompt that is running.
#[derive(Default)]
struct Observed {
    turn: RefCell<Turn>,
}

#[derive(Default)]
struct Turn {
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
    fn observe(&self, _session_id: &SessionId, _turn_id: TurnId, event: SessionEvent) {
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
