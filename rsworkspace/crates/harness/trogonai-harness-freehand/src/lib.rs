#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! FreeHand: an agent with one `bash` tool and its own conversation on disk.
//!
//! The model works through Bash and can edit its transcript. Fallback
//! compaction counts the last input and estimates the new reply before
//! comparing with the window less [`FREEHAND_SUMMARY_RESERVE`]. The first
//! prompt includes workspace guidance, skills and the working directory.
//!
//! [`freehand`] states the style. [`launch`], [`open`] and [`run`] run it on
//! the person's existing profile, provider and model; [`reopen`] loads a
//! session it ran before.

mod constants;
#[cfg(test)]
mod tests;
mod wording;

use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::builtin_prompt::AgentDefinition;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::model_call_hook::ModelCallHook;
use trogonai_harness_agent::runtime_config::ResponsesSummary;
use trogonai_harness_agent::runtime_config::{HistoryStrategy, ReplyPolicy, StepLimitPolicy, StepPacing, TurnPolicy};
use trogonai_harness_cli::entry::EntryDeps;
use trogonai_harness_cli::entry::embedded::{EmbeddedSessionError, Transport};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_contracts::provider::{
    ResponsesCacheFormat, ResponsesInstructions, ResponsesMessages, ResponsesOutputLimit, ResponsesPresentation,
};
use trogonai_harness_contracts::{PermissionMode, Tool};
use trogonai_harness_host::FileSystem;
use trogonai_harness_style::{
    BashPresentation, BashTool, ComposeError, ComposeInputs, FREEHAND_INSTRUCTION_FILES, InstructionDiscovery,
    InstructionOrigin, InstructionPlacement, InstructionWalk, Opening, OpeningFacts, OpeningHost, OpeningKind,
    OutputShape, Reply, SessionFiles, SkillCollision, SkillRoot, Style, StyleSession, StyleSessionError, ToolWording,
    TranscriptFile, compose_with_tools, named_reasoning,
};
use trogonai_harness_types::local_time::LocalReading;
use trogonai_harness_types::{SessionId, UnixMillis};

pub use constants::{
    FREEHAND_KEEP_RECENT, FREEHAND_REASONING, FREEHAND_STEP_LIMIT, FREEHAND_SUMMARY_RESERVE, STYLE_NAME,
};

/// FreeHand guidance with workspace-only access until the host supplies trust,
/// the repository root and any grants for parent or user files.
#[must_use]
pub fn freehand_instructions(workspace: &std::path::Path) -> InstructionDiscovery<'_> {
    InstructionDiscovery {
        walk: InstructionWalk::ProjectRootToCwd,
        cwd: Some(workspace),
        project_root: Some(workspace),
        ..InstructionDiscovery::workspace_root(workspace, &FREEHAND_INSTRUCTION_FILES)
    }
}

/// Workspace skill directories FreeHand can list with the workspace grant.
#[must_use]
pub fn freehand_skill_roots(workspace: &std::path::Path) -> Vec<SkillRoot> {
    vec![
        SkillRoot {
            directory: workspace.join(".agents").join("skills"),
            origin: InstructionOrigin::Project,
        },
        SkillRoot {
            directory: workspace.join(".freehand").join("skills"),
            origin: InstructionOrigin::Project,
        },
    ]
}

/// First-user opening FreeHand composes from the workspace and host cwd.
///
/// The caller can supply more facts before composition. [`open`] provides a
/// local date, platform, shell name and any workspace-local Git root.
#[must_use]
pub fn freehand_opening<'a>(workspace: &'a std::path::Path, skill_roots: &'a [SkillRoot]) -> Opening<'a> {
    Opening {
        kind: OpeningKind::TaskFile(wording::first_user),
        collision: SkillCollision::LaterWins,
        max_instruction_chars: Some(40_000),
        facts: OpeningFacts {
            cwd: workspace,
            date: None,
            os: None,
            arch: None,
            shell: None,
            git_root: None,
            model: None,
            tools: &["bash"],
            docs: None,
            integrations: &[],
            include_environment: true,
        },
        skill_roots,
        replace_candidates: &[],
        append_candidates: &[],
    }
}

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
        history: HistoryStrategy::Fallback {
            reserve: FREEHAND_SUMMARY_RESERVE,
            keep_recent: FREEHAND_KEEP_RECENT,
        },
        pacing: StepPacing::Silent,
        turn_policy: TurnPolicy {
            responses: ResponsesPresentation {
                omit_tool_strict: true,
                implicit_auto_choice: true,
                instructions: ResponsesInstructions::TopLevel,
                messages: ResponsesMessages::Explicit,
                omit_reasoning_summary: true,
                output_limit: ResponsesOutputLimit::ProviderWindow,
                session_cache: Some(ResponsesCacheFormat::Compact),
                parallel_tool_calls: Some(true),
                include_empty_tools: true,
                replay_item_ids: false,
                developer_status: true,
            },
            responses_summary: Some(ResponsesSummary {
                prompt: Some(&constants::SUMMARY),
                active_prompt: Some(&constants::ACTIVE_SUMMARY),
                ceiling: std::num::NonZeroU32::new(16_384),
                share_cache: true,
            }),
            tool_errors: trogonai_harness_contracts::provider::ToolErrorPresentation::Verbatim,
            replies: ReplyPolicy {
                empty_retries: 2,
                retry_delay: std::time::Duration::from_millis(200),
                continue_cutoff: true,
            },
            stall_until_limit: true,
            on_limit: StepLimitPolicy::ReturnNotice("max_turns"),
        },
        steps: MaxAgentSteps::from_count(FREEHAND_STEP_LIMIT),
        effort: named_reasoning(FREEHAND_REASONING),
        permission: PermissionMode::Yolo,
        notes_review: false,
        call_hook: Some(transcript_hook),
        title_call: false,
    }
}

/// What FreeHand tells the model, naming where this session keeps its files.
#[must_use]
pub fn system_prompt(paths: &SessionFiles) -> String {
    wording::system(paths.transcript())
}

fn definition(paths: &SessionFiles) -> AgentDefinition {
    AgentDefinition::verbatim_system_prompt(system_prompt(paths))
}

fn bash_only(shape: OutputShape) -> Vec<Arc<dyn Tool>> {
    bash_for_user(shape, "the current user")
}

fn bash_for_user(shape: OutputShape, user: &str) -> Vec<Arc<dyn Tool>> {
    tools_with_wording(shape, wording::bash(&wording::description(user)))
}

// A display label only. Never use this to authorize an operation or change
// the account that executes a command.
fn account_label(environment: &dyn trogonai_harness_host::Environment) -> Option<String> {
    ["LOGNAME", "USER", "LNAME", "USERNAME"]
        .into_iter()
        .filter_map(|name| environment.var(name))
        .find(|label| !label.is_empty())
        .filter(|label| label.len() <= 64 && label.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
}

/// Compose the same ordered tools with caller-supplied descriptions.
/// Input checking, approval, execution and output shaping stay with each tool.
#[must_use]
pub fn tools_with_wording(shape: OutputShape, bash: ToolWording<'_>) -> Vec<Arc<dyn Tool>> {
    configured_tools(shape, bash, std::convert::identity)
}

fn configured_tools(
    shape: OutputShape,
    bash: ToolWording<'_>,
    configure: impl FnOnce(BashTool) -> BashTool,
) -> Vec<Arc<dyn Tool>> {
    vec![Arc::new(configure(
        BashTool::presented(BashPresentation::FreeHand, shape)
            .with_wording(&bash)
            .with_shell_session(),
    ))]
}

fn transcript_hook(files: Arc<dyn FileSystem>, paths: SessionFiles) -> Arc<dyn ModelCallHook> {
    Arc::new(TranscriptFile::new(files, paths).with_response_notes())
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
    launch_with_bash(deps, std::convert::identity)
}

/// Configure the stock shell tool without replacing its wording or sibling tools.
///
/// # Errors
/// Fails if the configured tools or run settings cannot be composed.
pub fn launch_with_bash(
    deps: &EntryDeps,
    configure: impl FnOnce(BashTool) -> BashTool,
) -> Result<Launch, FreeHandError> {
    let user = account_label(deps.machine.environment.as_ref());
    let description = wording::description(user.as_deref().unwrap_or("the current user"));
    launch_with_tools(deps, |shape| {
        configured_tools(shape, wording::bash(&description), configure)
    })
}

/// Launch with a replacement tool factory, preserving the style's other choices.
///
/// # Errors
/// Fails when the tools or launch settings cannot be composed.
pub fn launch_with_tools(
    deps: &EntryDeps,
    tools: impl FnOnce(OutputShape) -> Vec<Arc<dyn Tool>>,
) -> Result<Launch, FreeHandError> {
    let embedded = deps.embedded_launch();
    let workspace = embedded.workspace.clone();
    let cfg = compose_with_tools(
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
        tools,
    )?;
    Ok(Launch {
        cfg,
        credential: embedded.credential,
        workspace,
    })
}

fn shell_name(shell: &str) -> &str {
    std::path::Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        .unwrap_or("sh")
}

async fn workspace_is_repository(files: &dyn FileSystem, workspace: &std::path::Path) -> bool {
    let marker = workspace.join(".git");
    matches!(files.read_link(&marker).await, Ok(None))
        && files
            .metadata(&marker)
            .await
            .is_ok_and(|info| info.is_dir || info.is_file)
}

/// Opens one FreeHand session for `launch` in the profile's session store.
///
/// It blocks until the session is ready, so call it outside any executor.
///
/// # Errors
/// Fails when the session does not open, keeps no files on disk, or finds a
/// guidance file it cannot read.
pub fn open(deps: &EntryDeps, launch: Launch) -> Result<StyleSession<Transport>, FreeHandError> {
    let host = OpeningHost::workspace_only(&launch.workspace);
    open_with_host(deps, launch, None, &host, &freehand())
}

/// Open or resume with explicit guidance grants and platform facts.
/// A resumed session keeps the original task without another prefix.
///
/// # Errors
/// Fails if the session or granted guidance cannot be loaded.
pub fn open_with_host(
    deps: &EntryDeps,
    launch: Launch,
    id: Option<&SessionId>,
    host: &OpeningHost,
    style: &Style,
) -> Result<StyleSession<Transport>, FreeHandError> {
    let runtime = match id {
        Some(id) => block_on(deps.reopen_embedded_session(launch.cfg, launch.credential, id)?)?,
        None => block_on(deps.open_embedded_session(launch.cfg, launch.credential)?)?,
    };
    block_on(async {
        let workspace = &launch.workspace;
        let root = host.repository(workspace);
        let user = host.agent_dir.as_ref().map(|dir| dir.join("AGENTS.md"));
        let discovery = InstructionDiscovery {
            workspace: root.unwrap_or(workspace),
            project_root: Some(root.unwrap_or(workspace)),
            user_file: user.as_deref(),
            grant: host.grant.clone(),
            trust: host.trust,
            ..freehand_instructions(workspace)
        };
        let mut skills = Vec::new();
        if let Some(agent) = &host.agent_dir {
            skills.push(SkillRoot {
                directory: agent.join("skills"),
                origin: InstructionOrigin::User,
            });
        }
        if let Some(root) = root.filter(|root| *root != workspace) {
            skills.extend(freehand_skill_roots(root));
        }
        skills.extend(freehand_skill_roots(workspace));
        let shell = deps.machine.environment.var("SHELL").unwrap_or_default();
        let date = UnixMillis::from_system_time(deps.machine.clock.now())
            .and_then(|now| LocalReading::at(now.as_millis()))
            .map(|time| time.date().to_string());
        let mut opening = freehand_opening(workspace, &skills);
        opening.facts.shell = Some(shell_name(&shell));
        opening.facts.date = host.date.as_deref().or(date.as_deref());
        opening.facts.os = Some(host.os.as_deref().unwrap_or(match std::env::consts::OS {
            "macos" => "macOS",
            "linux" => "Linux",
            "windows" => "Windows",
            other => other,
        }));
        opening.facts.arch = Some(host.arch.as_deref().unwrap_or(
            match (std::env::consts::OS, std::env::consts::ARCH) {
                ("macos", "aarch64") => "arm64",
                (_, arch) => arch,
            },
        ));
        let files = deps.machine.files.clone();
        opening.facts.git_root = match root {
            Some(root) => Some(root),
            None if workspace_is_repository(files.as_ref(), workspace).await => Some(workspace),
            None => None,
        };
        let session = match id {
            Some(_) => StyleSession::resume_with_opening(style, runtime, files, &discovery, &opening).await?,
            None => StyleSession::start_with_opening(style, runtime, files, &discovery, &opening).await?,
        };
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
    let host = OpeningHost::workspace_only(&launch.workspace);
    open_with_host(deps, launch, Some(id), &host, &freehand())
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
