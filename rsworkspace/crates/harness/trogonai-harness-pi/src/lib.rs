#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Pi: an agent with four tools, a short prompt, and history summarized only
//! when the window is nearly full.
//!
//! The model reads, edits and writes files in the workspace and runs `bash`
//! there, and is told nothing else: no runtime context, no pacing, no project
//! notes, no skills hint and no finish review. The workspace's `AGENTS.md`, or
//! `CLAUDE.md` when there is none, sits at the end of the system prompt under
//! a "Project context" heading. Every turn is sent whole until a turn ends
//! with its last request within [`PI_SUMMARY_RESERVE`] tokens of the model's
//! window; the older turns are then summarized once and the conversation
//! carries on from the summary.
//!
//! [`pi`] states the style. [`launch`], [`open`] and [`run`] run it on the
//! person's existing profile, provider and model.

mod constants;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_cli::entry::EntryDeps;
use trogonai_harness_cli::entry::embedded::{EmbeddedSessionError, Transport};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_style::{
    BashTool, ComposeError, ComposeInputs, EditTool, InstructionPlacement, OutputShape, ReadTool, Reply, SessionFiles,
    Style, StyleSession, StyleSessionError, WriteTool, compose,
};

pub use constants::{PI_INSTRUCTION_FILES, PI_SUMMARY_RESERVE, PI_SYSTEM_PROMPT, STYLE_NAME};

/// The Pi style.
#[must_use]
pub fn pi() -> Style {
    Style {
        name: STYLE_NAME,
        definition,
        tools: four_tools,
        output: OutputShape::pi(),
        instruction_files: &PI_INSTRUCTION_FILES,
        instruction_placement: InstructionPlacement::InSystemPrompt,
        history: HistoryStrategy::Summarize {
            reserve: PI_SUMMARY_RESERVE,
        },
        pacing: StepPacing::Silent,
        steps: MaxAgentSteps::Unbounded,
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: None,
        title_call: false,
    }
}

/// The definition Pi's system prompt is built from: its identity and nothing else.
///
/// Pi keeps no files of its own beside the session, so where the session
/// keeps them does not change the prompt.
fn definition(_paths: &SessionFiles) -> AgentDefinition {
    AgentDefinition::empty().with_part(DefinitionPart::Identity, PI_SYSTEM_PROMPT.to_owned())
}

/// `read`, `bash`, `edit` and `write`, in the order the model is offered them.
fn four_tools(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(ReadTool::new(shape)),
        Arc::new(BashTool::new(shape)),
        Arc::new(EditTool::new()),
        Arc::new(WriteTool::new()),
    ]
}

/// A Pi launch over the person's profile, not yet opened.
pub struct Launch {
    /// What the session runs.
    pub cfg: LaunchConfig<Transport>,
    /// The credential the session resolves from the profile when it opens.
    pub credential: ResolvedCredential,
    /// The repository the agent works in.
    pub workspace: PathBuf,
}

/// Why Pi did not run a prompt to the end.
#[derive(Debug, thiserror::Error)]
pub enum PiError {
    /// The style did not compose into a launch.
    #[error(transparent)]
    Compose(#[from] ComposeError),
    /// The session did not open.
    #[error(transparent)]
    Open(#[from] EmbeddedSessionError),
    /// The session did not take the style, or the prompt did not finish.
    #[error(transparent)]
    Session(#[from] StyleSessionError),
}

/// Pi composed over the gateway, secrets and workspace `deps` provide.
///
/// # Errors
/// Fails when the style does not compose.
pub fn launch(deps: &EntryDeps) -> Result<Launch, PiError> {
    let embedded = deps.embedded_launch();
    let workspace = embedded.workspace.clone();
    let cfg = compose(
        &pi(),
        ComposeInputs {
            default_model: embedded.default_model,
            retry_count: embedded.retry_count,
            chat_url: embedded.chat_url,
            models_path: embedded.models_path,
            gateway: embedded.gateway,
            secrets: embedded.secrets,
            workspace: embedded.workspace,
        },
    )?;
    Ok(Launch {
        cfg,
        credential: embedded.credential,
        workspace,
    })
}

/// Opens one Pi session for `launch` in the profile's session store.
///
/// It blocks until the session is ready, so call it outside any executor.
///
/// # Errors
/// Fails when the session does not open, keeps no files on disk, or finds a
/// guidance file it cannot read.
pub fn open(deps: &EntryDeps, launch: Launch) -> Result<StyleSession<Transport>, PiError> {
    let opening = deps.open_embedded_session(launch.cfg, launch.credential)?;
    block_on(async {
        let runtime = opening.await?;
        let session = StyleSession::start(&pi(), runtime, deps.machine.files.clone(), &launch.workspace).await?;
        Ok(session)
    })
}

/// Runs `prompt` in a new Pi session and returns its final answer.
///
/// It blocks until the answer arrives, so call it outside any executor.
///
/// # Errors
/// Fails when the session does not open or the prompt does not finish.
pub fn run(deps: &EntryDeps, prompt: &str) -> Result<Reply, PiError> {
    let session = open(deps, launch(deps)?)?;
    let reply = block_on(session.prompt(prompt));
    session.close();
    Ok(reply?)
}
