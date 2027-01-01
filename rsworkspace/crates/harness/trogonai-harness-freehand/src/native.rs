use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_cli::entry::EntryDeps;
use trogonai_harness_cli::entry::embedded::{EmbeddedSessionError, Transport};
use trogonai_harness_contracts::Tool;
use trogonai_harness_host::FileSystem;
use trogonai_harness_style::{
    BashTool, ComposeError, ComposeInputs, InstructionDiscovery, InstructionOrigin, OpeningHost, OutputShape, Reply,
    SkillRoot, Style, StyleSession, StyleSessionError, compose_with_tools,
};
use trogonai_harness_types::local_time::LocalReading;
use trogonai_harness_types::{SessionId, UnixMillis};

use super::{freehand, freehand_instructions, freehand_opening, freehand_skill_roots, tools_with_account};

// A display label only. Never use this to authorize an operation or change
// the account that executes a command.
pub(super) fn account_label(environment: &dyn trogonai_harness_host::Environment) -> Option<String> {
    ["LOGNAME", "USER", "LNAME", "USERNAME"]
        .into_iter()
        .filter_map(|name| environment.var(name))
        .find(|label| !label.is_empty())
        .filter(|label| label.len() <= 64 && label.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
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
    launch_with_tools(deps, |shape| {
        tools_with_account(shape, user.as_deref().unwrap_or("the current user"), configure)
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

pub(super) fn shell_name(shell: &str) -> &str {
    std::path::Path::new(shell)
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| name.len() <= 64 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b)))
        .unwrap_or("sh")
}

pub(super) async fn workspace_is_repository(files: &dyn FileSystem, workspace: &std::path::Path) -> bool {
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
