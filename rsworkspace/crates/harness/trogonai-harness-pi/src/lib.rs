#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Pi: an agent with four tools, a short prompt, and history summarized only
//! when the window is nearly full.
//!
//! Pi offers file operations and Bash, with guidance and skills in the
//! system prompt. When reported input passes the window less
//! [`PI_SUMMARY_RESERVE`], the session can summarize older turns or
//! completed steps. An eligible overflow can also trigger a single retry.
//!
//! [`pi`] states the style. [`launch`], [`open`], [`reopen`] and [`run`] use the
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
    BashPresentation, BashTool, ComposeError, ComposeInputs, EditPresentation, EditTool, InstructionDiscovery,
    InstructionOrigin, InstructionPlacement, InstructionWalk, Opening, OpeningFacts, OpeningKind, OutputShape,
    ReadPresentation, ReadTool, Reply, SessionFiles, SessionId, SkillCollision, SkillRoot, Style, StyleSession,
    StyleSessionError, WriteTool, compose, named_reasoning,
};

pub use constants::{
    PI_INSTRUCTION_FILES, PI_KEEP_RECENT, PI_REASONING, PI_SUMMARY_RESERVE, PI_SYSTEM_PROMPT, STYLE_NAME,
};

/// Pi guidance with workspace-only access until the host supplies trust,
/// any additional grants and the optional agent directory.
#[must_use]
pub fn pi_instructions(workspace: &std::path::Path) -> InstructionDiscovery<'_> {
    InstructionDiscovery {
        walk: InstructionWalk::AncestorsFromCwd,
        cwd: Some(workspace),
        strip_bom: true,
        ..InstructionDiscovery::workspace_root(workspace, &PI_INSTRUCTION_FILES)
    }
}

/// Workspace skill directories Pi can list with the workspace grant.
#[must_use]
pub fn pi_skill_roots(workspace: &std::path::Path) -> Vec<SkillRoot> {
    vec![SkillRoot {
        directory: workspace.join(".pi").join("skills"),
        origin: InstructionOrigin::Project,
    }]
}

/// Replacement prompt files Pi looks for in the workspace.
#[must_use]
pub fn pi_replace_candidates(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![workspace.join(".pi").join("SYSTEM.md")]
}

/// Appended prompt files Pi looks for in the workspace.
#[must_use]
pub fn pi_append_candidates(workspace: &std::path::Path) -> Vec<std::path::PathBuf> {
    vec![workspace.join(".pi").join("APPEND_SYSTEM.md")]
}

/// System-section opening Pi composes from the workspace and host cwd.
///
/// The agent directory, docs paths and model identity stay unset until the
/// host supplies them. The binary does not read process environment variables.
#[must_use]
pub fn pi_opening<'a>(
    workspace: &'a std::path::Path,
    skill_roots: &'a [SkillRoot],
    replace_candidates: &'a [std::path::PathBuf],
    append_candidates: &'a [std::path::PathBuf],
) -> Opening<'a> {
    Opening {
        kind: OpeningKind::SystemSections,
        collision: SkillCollision::FirstWins,
        max_instruction_chars: None,
        facts: OpeningFacts {
            cwd: workspace,
            date: None,
            os: None,
            arch: None,
            shell: None,
            git_root: None,
            model: None,
            tools: &["read", "bash", "edit", "write"],
            docs: None,
            integrations: &[],
            include_environment: false,
        },
        skill_roots,
        replace_candidates,
        append_candidates,
    }
}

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
            keep_recent: crate::constants::PI_KEEP_RECENT,
        },
        pacing: StepPacing::Silent,
        turn_policy: trogonai_harness_agent::runtime_config::TurnPolicy {
            tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation::Verbatim,
            ..Default::default()
        },
        steps: MaxAgentSteps::Unbounded,
        effort: named_reasoning(PI_REASONING),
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
        Arc::new(ReadTool::presented(ReadPresentation::Pi)),
        Arc::new(BashTool::presented(BashPresentation::Pi, shape).with_shell_session()),
        Arc::new(EditTool::presented(EditPresentation::Pi)),
        Arc::new(WriteTool::new().with_receipt(|path, _| format!("Successfully wrote to {path}"))),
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
    open_session(deps, launch, None)
}

/// Loads the named Pi session and rebuilds its system sections for this run.
/// Call outside an executor, as for [`open`].
///
/// # Errors
/// Fails if the session cannot be loaded or guidance cannot be read.
pub fn reopen(deps: &EntryDeps, launch: Launch, id: &SessionId) -> Result<StyleSession<Transport>, PiError> {
    open_session(deps, launch, Some(id))
}

fn open_session(deps: &EntryDeps, launch: Launch, id: Option<&SessionId>) -> Result<StyleSession<Transport>, PiError> {
    let runtime = match id {
        Some(id) => block_on(deps.reopen_embedded_session(launch.cfg, launch.credential, id)?)?,
        None => block_on(deps.open_embedded_session(launch.cfg, launch.credential)?)?,
    };
    block_on(async {
        let discovery = pi_instructions(&launch.workspace);
        let skills = pi_skill_roots(&launch.workspace);
        let replace = pi_replace_candidates(&launch.workspace);
        let append = pi_append_candidates(&launch.workspace);
        let opening = pi_opening(&launch.workspace, &skills, &replace, &append);
        let files = deps.machine.files.clone();
        let session = match id {
            Some(_) => StyleSession::resume_with_opening(&pi(), runtime, files, &discovery, &opening).await?,
            None => StyleSession::start_with_opening(&pi(), runtime, files, &discovery, &opening).await?,
        };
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
