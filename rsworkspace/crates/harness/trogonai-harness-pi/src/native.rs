use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_acp::resolved_credential::ResolvedCredential;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_cli::entry::EntryDeps;
use trogonai_harness_cli::entry::embedded::{EmbeddedSessionError, Transport};
use trogonai_harness_contracts::Tool;
use trogonai_harness_style::{
    BashTool, ComposeError, ComposeInputs, InstructionDiscovery, InstructionOrigin, OpeningDocs, OpeningHost,
    OpeningModel, OutputShape, Reply, SessionId, SkillRoot, Style, StyleSession, StyleSessionError, compose_with_tools,
};

use super::{
    pi, pi_append_candidates, pi_instructions, pi_opening, pi_replace_candidates, pi_skill_roots, tools_with_bash,
};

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
    launch_with_bash(deps, std::convert::identity)
}

/// Configure the stock shell tool without replacing its wording or sibling tools.
///
/// # Errors
/// Fails if the configured tools or run settings cannot be composed.
pub fn launch_with_bash(deps: &EntryDeps, configure: impl FnOnce(BashTool) -> BashTool) -> Result<Launch, PiError> {
    launch_with_tools(deps, |shape| tools_with_bash(shape, configure))
}

/// Launch with a replacement tool factory, preserving the style's other choices.
///
/// # Errors
/// Fails when the tools or launch settings cannot be composed.
pub fn launch_with_tools(
    deps: &EntryDeps,
    tools: impl FnOnce(OutputShape) -> Vec<Arc<dyn Tool>>,
) -> Result<Launch, PiError> {
    let embedded = deps.embedded_launch();
    let workspace = embedded.workspace.clone();
    let cfg = compose_with_tools(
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
        tools,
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
    let host = OpeningHost::workspace_only(&launch.workspace);
    open_with_host(deps, launch, None, &host, &pi())
}

/// Loads the named Pi session and rebuilds its system sections for this run.
/// Call outside an executor, as for [`open`].
///
/// # Errors
/// Fails if the session cannot be loaded or guidance cannot be read.
pub fn reopen(deps: &EntryDeps, launch: Launch, id: &SessionId) -> Result<StyleSession<Transport>, PiError> {
    let host = OpeningHost::workspace_only(&launch.workspace);
    open_with_host(deps, launch, Some(id), &host, &pi())
}

/// Open or resume with explicit guidance grants and installation paths.
/// Documentation paths only name locations and grant no extra file access.
///
/// # Errors
/// Fails if the session or granted guidance cannot be loaded.
pub fn open_with_host(
    deps: &EntryDeps,
    launch: Launch,
    id: Option<&SessionId>,
    host: &OpeningHost,
    style: &Style,
) -> Result<StyleSession<Transport>, PiError> {
    let tools: Vec<_> = launch.cfg.active_tools().names().cloned().collect();
    let runtime = match id {
        Some(id) => block_on(deps.reopen_embedded_session(launch.cfg, launch.credential, id)?)?,
        None => block_on(deps.open_embedded_session(launch.cfg, launch.credential)?)?,
    };
    block_on(async {
        let discovery = InstructionDiscovery {
            workspace: host.repository(&launch.workspace).unwrap_or(&launch.workspace),
            grant: host.grant.clone(),
            trust: host.trust,
            agent_dir: host.agent_dir.as_deref(),
            ..pi_instructions(&launch.workspace)
        };
        let mut skills = pi_skill_roots(&launch.workspace);
        let mut replace = pi_replace_candidates(&launch.workspace);
        let mut append = pi_append_candidates(&launch.workspace);
        if let Some(agent) = &host.agent_dir {
            skills.push(SkillRoot {
                directory: agent.join("skills"),
                origin: InstructionOrigin::Agent,
            });
            replace.push(agent.join("SYSTEM.md"));
            append.push(agent.join("APPEND_SYSTEM.md"));
        }
        let names: Vec<_> = tools.iter().map(|name| name.as_str()).collect();
        let model = runtime.opening_model();
        let mut opening = pi_opening(&launch.workspace, &skills, &replace, &append);
        let docs = host
            .package_root
            .as_ref()
            .map(|root| (root.join("README.md"), root.join("docs"), root.join("examples")));
        opening.facts.docs = docs
            .as_ref()
            .map(|(readme, docs, examples)| OpeningDocs { readme, docs, examples });
        opening.facts.tools = &names;
        opening.facts.model = model
            .as_ref()
            .map(|(id, provider)| OpeningModel { id, name: id, provider });
        let files = deps.machine.files.clone();
        let session = match id {
            Some(_) => StyleSession::resume_with_opening(style, runtime, files, &discovery, &opening).await?,
            None => StyleSession::start_with_opening(style, runtime, files, &discovery, &opening).await?,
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
