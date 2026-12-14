#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! FreeHand: an agent with one `bash` tool and its own conversation on disk.
//!
//! The model works through `bash` alone, sees its whole conversation, and may
//! rewrite the transcript file to drop what it no longer needs; the next
//! request is built from its edit. Nothing else reaches it: no runtime
//! context, no pacing, no project notes and no finish review. The workspace's
//! `AGENTS.md`, or `CLAUDE.md` when there is none, goes in front of the first
//! prompt.
//!
//! [`freehand`] states the style. [`launch`], [`open`] and [`run`] run it on
//! the person's existing profile, provider and model; [`reopen`] loads a
//! session it ran before.

mod constants;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::builtin_prompt::{AgentDefinition, DefinitionPart};
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_cli::entry::EntryDeps;
use trogonai_harness_cli::entry::embedded::{EmbeddedSessionError, Transport};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_host::FileSystem;
use trogonai_harness_style::{
    BashTool, ComposeError, ComposeInputs, FREEHAND_INSTRUCTION_FILES, InstructionPlacement, OutputShape, Reply,
    SessionFiles, Style, StyleSession, StyleSessionError, TranscriptFile, compose,
};
use trogonai_harness_types::SessionId;

pub use constants::{FREEHAND_STEP_LIMIT, STYLE_NAME};

/// The FreeHand style.
#[must_use]
pub fn freehand() -> Style {
    Style {
        name: STYLE_NAME,
        definition,
        tools: bash_only,
        output: OutputShape::freehand(),
        instruction_files: &FREEHAND_INSTRUCTION_FILES,
        instruction_placement: InstructionPlacement::BeforeFirstPrompt,
        history: HistoryStrategy::Whole,
        pacing: StepPacing::Silent,
        steps: MaxAgentSteps::from_count(FREEHAND_STEP_LIMIT),
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: Some(transcript_hook),
        title_call: false,
    }
}

/// What FreeHand tells the model, naming where this session keeps its files.
#[must_use]
pub fn system_prompt(paths: &SessionFiles) -> String {
    format!(
        "You are working in a software repository through one tool, `bash`, which runs a command in the repository root and returns its output and exit code. Read, edit, build and test by running commands.\n\
         The whole conversation so far is kept as JSON at {transcript}. You may read it, and you may rewrite it to drop or shorten earlier content you no longer need; the next request is built from your edited copy. If the provider refuses an edited copy, the last accepted one comes back and you are told why.\n\
         After each model call, a line in {transcript_log} records the call number, context size, tokens used, cost and elapsed time.\n\
         When the task is done, reply with a short summary of what you changed and how you checked it, and make no tool call.",
        transcript = paths.transcript().display(),
        transcript_log = paths.log().display(),
    )
}

fn definition(paths: &SessionFiles) -> AgentDefinition {
    AgentDefinition::empty().with_part(DefinitionPart::Identity, system_prompt(paths))
}

fn bash_only(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(BashTool::new(shape))]
}

fn transcript_hook(files: Arc<dyn FileSystem>, paths: SessionFiles) -> Arc<dyn ModelCallHook> {
    Arc::new(TranscriptFile::new(files, paths))
}

/// A FreeHand launch over the person's profile, not yet opened.
pub struct Launch {
    /// What the session runs.
    pub cfg: LaunchConfig<Transport>,
    /// The credential the session resolves from the profile when it opens.
    pub credential: ResolvedCredential,
    /// The repository the agent works in.
    pub workspace: PathBuf,
}

/// Why FreeHand did not run a prompt to the end.
#[derive(Debug, thiserror::Error)]
pub enum FreeHandError {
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

/// FreeHand composed over the gateway, secrets and workspace `deps` provide.
///
/// # Errors
/// Fails when the style does not compose.
pub fn launch(deps: &EntryDeps) -> Result<Launch, FreeHandError> {
    let embedded = deps.embedded_launch();
    let workspace = embedded.workspace.clone();
    let cfg = compose(
        &freehand(),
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

/// Opens one FreeHand session for `launch` in the profile's session store.
///
/// It blocks until the session is ready, so call it outside any executor.
///
/// # Errors
/// Fails when the session does not open, keeps no files on disk, or finds a
/// guidance file it cannot read.
pub fn open(deps: &EntryDeps, launch: Launch) -> Result<StyleSession<Transport>, FreeHandError> {
    let opening = deps.open_embedded_session(launch.cfg, launch.credential)?;
    block_on(async {
        let runtime = opening.await?;
        let session = StyleSession::start(&freehand(), runtime, deps.machine.files.clone(), &launch.workspace).await?;
        Ok(session)
    })
}

/// Loads the FreeHand session `id` names from the profile's session store and
/// runs it for `launch`, picking up where its last prompt left off.
///
/// A conversation the model edited and the provider accepted is part of the
/// session's log, so the next request is built from it, and from what the
/// session recorded after it, even when the transcript file is gone.
///
/// It blocks until the session is loaded, so call it outside any executor.
///
/// # Errors
/// Fails when the store does not hold the session or it does not load, keeps
/// no files on disk, or finds a guidance file it cannot read.
pub fn reopen(deps: &EntryDeps, launch: Launch, id: &SessionId) -> Result<StyleSession<Transport>, FreeHandError> {
    let loading = deps.reopen_embedded_session(launch.cfg, launch.credential, id)?;
    block_on(async {
        let runtime = loading.await?;
        let session = StyleSession::resume(&freehand(), runtime, deps.machine.files.clone(), &launch.workspace).await?;
        Ok(session)
    })
}

/// Runs `prompt` in a new FreeHand session and returns its final answer.
///
/// It blocks until the answer arrives, so call it outside any executor.
///
/// # Errors
/// Fails when the session does not open or the prompt does not finish.
pub fn run(deps: &EntryDeps, prompt: &str) -> Result<Reply, FreeHandError> {
    let session = open(deps, launch(deps)?)?;
    let reply = block_on(session.prompt(prompt));
    session.close();
    Ok(reply?)
}
