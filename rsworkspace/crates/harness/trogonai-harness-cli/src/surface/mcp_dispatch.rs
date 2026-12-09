//! Top-level `trogonai-agent mcp` dispatch and the runtime loader its list/auth arms share.
//!
//! Profile `add`, `remove`, `path` and help land here first; `list`, `auth`, and `logout` use the runtime listing and authentication helpers in `trogonai-harness-mcp`; `trust` still waits on project-trust mutation reaching the CLI dispatch path.
#![expect(
    dead_code,
    reason = "top-level MCP authentication and runtime decomposition are not fully wired into dispatch yet"
)]

mod constants;

use std::collections::HashSet;
use std::io;
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;

use trogonai_harness_agent::startup_state::StartupState;
use trogonai_harness_commands::{TopLevelKind, render_top_level_command_help};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::HttpTransport;
use trogonai_harness_host::fs::FileSystem;
use trogonai_harness_host::secrets::UrlOpener;
use trogonai_harness_host_native::loopback::NativeLoopback;
use trogonai_harness_mcp::auth::AuthenticationResult;
use trogonai_harness_mcp::command_provider::{
    AddIntent, AddIntentError, ProfileAddResult, ProfileRemoveResult, parse_add_request,
};
use trogonai_harness_mcp::config_store::{
    StoreError, add_profile_server_at_path as add_profile_server_to_store, remove_server_from_path,
};
use trogonai_harness_mcp::contract::McpTransport;
use trogonai_harness_mcp::legacy_url_registry::{RuntimeStatus, Waiters};
use trogonai_harness_mcp::operation_control::monotonic_millis;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::catalog::DiscoveryState;
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::connect::ProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::discovery_pass::DiscoveryRun;
use trogonai_harness_mcp::server_runtime::health_credentials::{
    HealthCredentialError, load_stored_credentials_for_health_snapshot,
};
use trogonai_harness_mcp::server_runtime::health_snapshot::list_servers_and_tools;
use trogonai_harness_mcp::server_runtime::interactive_authentication::{
    AuthenticateError, InteractiveAuthentication, authenticate_server_controlled,
};
use trogonai_harness_mcp::server_runtime::legacy_completion_routing::LegacyUrlTracking;
use trogonai_harness_mcp::server_runtime::logout::{
    AuthenticationServerError, LogoutError, authentication_server, logout_server,
};
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_text::TerminalSafe;

use crate::ask::mcp_runtime_adapter::{
    NO_READER_FINISH, auth_effect_access, connection_control, credential_lifecycle, server_connect,
};

use super::mcp_writers::{
    parse_top_level_project_mcp_action, write_mcp_add_usage, write_mcp_operation_failure,
    write_mcp_profile_mutation_success, write_mcp_profile_warning, write_mcp_profile_warning_if_present,
    write_mcp_trust_success,
};
use super::parse::{Config, LoadMcpRuntimeError, RunDeps, RunResult};
use super::run::{write_config_diagnostics, write_stderr, write_stdout};
use super::support::write_top_level_usage;
use constants::MCP_COMMAND_ELICITATION;

struct CommandProtocolDiagnostic;

impl ProtocolDiagnostic for CommandProtocolDiagnostic {
    fn describe(&self, refusal: &trogonai_harness_mcp::protocol_negotiation::ProtocolError<'_>) -> String {
        format!("MCP protocol error {}", refusal.code)
    }
}

/// Loaded startup state plus the MCP runtime the top-level command needs.
pub(crate) struct McpCommandRuntime {
    /// Startup state without credentials, for config diagnostics and workspace root.
    pub(crate) startup: StartupState,
    /// The profile-backed runtime, when any servers are configured.
    pub(crate) runtime: Option<McpRuntime>,
}

impl McpCommandRuntime {
    /// Drops the optional runtime; startup state is owned and dropped normally.
    pub(crate) fn into_parts(self) -> (StartupState, Option<McpRuntime>) {
        (self.startup, self.runtime)
    }
}

/// Loads startup state and the MCP runtime for a top-level MCP command.
pub(crate) fn load_mcp_command_runtime<T>(
    cfg: &Config<'_, T>,
    deps: &RunDeps,
) -> Result<McpCommandRuntime, LoadMcpRuntimeError> {
    let startup = (deps.load_startup_state_without_credentials)(
        cfg.launch.default_model.as_str(),
        cfg.launch.default_agent_step_limit,
    )
    .map_err(|error| LoadMcpRuntimeError {
        message: error.to_string(),
    })?;
    let runtime = (cfg.load_mcp_runtime)(MCP_COMMAND_ELICITATION)?;
    Ok(McpCommandRuntime { startup, runtime })
}

/// URL opener state for top-level MCP authentication.
pub(crate) struct McpCliAuthorization<'deps> {
    pub(crate) opener: &'deps dyn UrlOpener,
    pub(crate) deps: &'deps RunDeps,
}

/// Writes the authentication URL and optionally opens a browser.
///
/// # Errors
///
/// Returns whatever stdout writing or URL opening failed with.
pub(crate) fn open_top_level_mcp_url(
    presentation: &McpCliAuthorization<'_>,
    url: &str,
    open_browser: bool,
) -> io::Result<()> {
    let encoded_url = TerminalSafe::encode(url.as_bytes(), usize::MAX).into_string();
    write_stdout(presentation.deps, "Open this URL to authenticate the MCP server:\n")?;
    write_stdout(presentation.deps, &encoded_url)?;
    write_stdout(presentation.deps, "\n\nWaiting for browser authorization...\n")?;
    if open_browser {
        futures_executor::block_on(presentation.opener.open(url));
    }
    Ok(())
}

// RunDeps writers stay on the command thread while UrlOpener remains Send + Sync.
struct AuthorizationPresentation {
    printed: std::sync::Mutex<Option<bool>>,
    waker: futures_util::task::AtomicWaker,
}

impl AuthorizationPresentation {
    fn printed(&self) -> std::sync::MutexGuard<'_, Option<bool>> {
        self.printed.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

struct CommandAuthorization<'a> {
    opener: &'a dyn UrlOpener,
    open_browser: bool,
    pending: std::sync::Mutex<Option<(String, std::sync::Arc<AuthorizationPresentation>)>>,
}

impl CommandAuthorization<'_> {
    fn pending(&self) -> std::sync::MutexGuard<'_, Option<(String, std::sync::Arc<AuthorizationPresentation>)>> {
        self.pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[async_trait::async_trait]
impl UrlOpener for CommandAuthorization<'_> {
    async fn launch(&self, url: &str) -> trogonai_harness_host::LaunchOutcome {
        let presentation = std::sync::Arc::new(AuthorizationPresentation {
            printed: std::sync::Mutex::new(None),
            waker: futures_util::task::AtomicWaker::new(),
        });
        *self.pending() = Some((url.to_owned(), presentation.clone()));
        let printed = std::future::poll_fn(|cx| {
            presentation.waker.register(cx.waker());
            match *presentation.printed() {
                Some(printed) => std::task::Poll::Ready(printed),
                None => std::task::Poll::Pending,
            }
        })
        .await;
        if !printed {
            return trogonai_harness_host::LaunchOutcome::NotLaunched;
        }
        if self.open_browser {
            let _ = self.opener.open(url).await;
        }
        trogonai_harness_host::LaunchOutcome::Opened
    }
}

/// Adds or replaces one profile MCP server at `path`.
pub(crate) async fn add_profile_server_at_path(
    files: &dyn FileSystem,
    path: &Path,
    intent: AddIntent,
) -> Result<ProfileAddResult, StoreError> {
    let warning = add_profile_server_to_store(files, path, intent).await?;
    Ok(ProfileAddResult {
        profile_path: path.display().to_string(),
        warning,
    })
}

/// Removes one profile MCP server from `path`.
pub async fn remove_profile_server_at_path(
    files: &dyn FileSystem,
    path: &Path,
    name: &str,
) -> Result<ProfileRemoveResult, StoreError> {
    let removed = remove_server_from_path(files, path, name).await?;
    Ok(ProfileRemoveResult {
        profile_path: path.display().to_string(),
        removed,
        warning: None,
    })
}

/// Dispatches `trogonai-agent mcp …`.
///
/// Only the operations whose dependencies are wired in this crate land here; the rest still
/// report usage until their runtime or settings seams arrive.
pub(crate) fn run_top_level_mcp<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult
where
    T: HttpTransport,
{
    if rest.is_empty() {
        if let Some(help) = render_top_level_command_help(cfg.command_catalog, TopLevelKind::Mcp) {
            let _ = write_stdout(deps, &help);
        }
        return RunResult::HandledSuccess;
    }

    match rest[0].as_str() {
        "add" => dispatch_mcp_add(&rest[1..], cfg, deps),
        "remove" => dispatch_mcp_remove(&rest[1..], cfg, deps),
        "path" => dispatch_mcp_path(&rest[1..], cfg, deps),
        "list" => dispatch_mcp_list(&rest[1..], cfg, deps),
        "auth" => dispatch_mcp_auth(&rest[1..], cfg, deps),
        "logout" => dispatch_mcp_logout(&rest[1..], cfg, deps),
        "trust" => dispatch_mcp_trust(&rest[1..], cfg, deps),
        _ => {
            let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
            RunResult::HandledFailure
        }
    }
}

fn dispatch_mcp_list<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult
where
    T: HttpTransport,
{
    let connect = rest.len() == 1 && rest[0] == "--connect";
    if !rest.is_empty() && !connect {
        let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
        return RunResult::HandledFailure;
    }

    let _ = write_mcp_profile_warning_if_present(cfg, deps);
    let loaded = match load_mcp_command_runtime(cfg, deps) {
        Ok(loaded) => loaded,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "list", &error.message);
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &loaded.startup.config_diagnostics);

    let Some(mut runtime) = loaded.runtime else {
        let _ = write_stdout(deps, "No MCP servers configured.\n");
        return RunResult::HandledSuccess;
    };

    let cancel = CancelToken::new();
    let lifecycle = credential_lifecycle(&cfg.mcp_seams, &cancel);
    let subscriptions = if connect {
        let run = cli_discovery_run(cfg, &lifecycle, runtime.generation().get());
        futures_executor::block_on(runtime.connect_all(run))
    } else if let Err(error) = {
        let discovery_cancelled = runtime.discovery_cancelled();
        let retiring = runtime.retiring();
        let control = connection_control(&discovery_cancelled, &retiring);
        futures_executor::block_on(load_stored_credentials_for_health_snapshot(
            &mut runtime.servers,
            runtime.discovery,
            &control,
            cfg.mcp_seams.clock.as_ref(),
            &lifecycle,
        ))
    } {
        let _ = write_mcp_operation_failure(deps, "list", health_credential_error_name(error));
        return RunResult::HandledFailure;
    } else {
        Vec::new()
    };

    let watched = WatchedServer::pair(std::mem::take(&mut runtime.servers), subscriptions);
    let listing = list_servers_and_tools(
        &watched,
        runtime.discovery,
        runtime.generation().get(),
        monotonic_millis(cfg.mcp_seams.clock.as_ref()),
    );
    let _ = write_stdout(deps, &listing);
    RunResult::HandledSuccess
}

fn dispatch_mcp_auth<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult
where
    T: HttpTransport,
{
    dispatch_mcp_auth_checked(rest, cfg, deps, None)
}

fn dispatch_mcp_auth_checked<T>(
    rest: &[String],
    cfg: &Config<'_, T>,
    deps: &RunDeps,
    expected: Option<&trogonai_harness_mcp::contract::ServerConfig>,
) -> RunResult
where
    T: HttpTransport,
{
    if !(rest.len() == 1 || (rest.len() == 2 && rest[1] == "--open")) || rest[0].is_empty() {
        let _ = write_stderr(deps, "usage: trogonai-agent mcp auth <name> [--open]\n");
        return RunResult::HandledFailure;
    }
    let name = rest[0].as_str();

    let loaded = match load_mcp_command_runtime(cfg, deps) {
        Ok(loaded) => loaded,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "auth", &error.message);
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &loaded.startup.config_diagnostics);

    let Some(mut runtime) = loaded.runtime else {
        let _ = write_mcp_operation_failure(deps, "auth", "McpServerNotFound");
        return RunResult::HandledFailure;
    };

    let discovering = runtime.discovery == DiscoveryState::Loading;
    let server_index = match authentication_server_index(&runtime.servers, name, discovering) {
        Ok(index) => index,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "auth", authentication_server_error_name(error));
            return RunResult::HandledFailure;
        }
    };
    if expected.is_some_and(|expected| &runtime.servers[server_index].config != expected) {
        let _ = write_mcp_operation_failure(deps, "auth", "McpServerChanged");
        return RunResult::HandledFailure;
    }

    let cancel = CancelToken::new();
    let lifecycle = credential_lifecycle(&cfg.mcp_seams, &cancel);
    let post = cli_post_seams(cfg);
    let publication = cli_tool_publication(cfg);
    let discovery_cancelled = runtime.discovery_cancelled();
    let retiring = runtime.retiring();
    let control = connection_control(&discovery_cancelled, &retiring);
    let access = auth_effect_access(Access::Unrestricted, runtime.generation().get());
    let connect = server_connect(
        &cfg.mcp_seams,
        &publication,
        &lifecycle,
        control,
        access,
        cfg.environment.as_ref(),
        runtime.elicitation(),
        post,
    );
    let loopback = NativeLoopback;
    let presentation = McpCliAuthorization {
        opener: cfg.url_opener.as_ref(),
        deps,
    };
    let opener = CommandAuthorization {
        opener: cfg.url_opener.as_ref(),
        open_browser: rest.len() == 2 && (deps.getenv)("TROGONAI_AGENT_NO_OPEN_BROWSER").is_none(),
        pending: std::sync::Mutex::new(None),
    };
    let asking = InteractiveAuthentication {
        opener: &opener,
        loopback: &loopback,
        retiring: runtime.retiring().load(std::sync::atomic::Ordering::Acquire),
    };

    let mut held = None;
    let mut claimed = HashSet::new();
    if runtime.servers[server_index].pending_auth_challenge.is_none() {
        // A fresh process has never been refused, so the challenge that says
        // where the server publishes its metadata has to be asked for.
        let server = &mut runtime.servers[server_index];
        let mut probed = HashSet::new();
        let _ = futures_executor::block_on(trogonai_harness_mcp::server_runtime::connect::connect_server(
            server,
            &mut probed,
            connect,
            &NO_READER_FINISH,
        ));
        futures_executor::block_on(server.disconnect(post));
    }
    let authentication = authenticate_server_controlled(
        &mut runtime.servers[server_index],
        &mut held,
        &mut claimed,
        connect,
        asking,
        &NO_READER_FINISH,
    );
    let mut authentication = std::pin::pin!(authentication);
    let result = futures_executor::block_on(std::future::poll_fn(|cx| {
        let result = std::future::Future::poll(authentication.as_mut(), cx);
        if let Some((url, presentation_result)) = opener.pending().take() {
            let printed = open_top_level_mcp_url(&presentation, &url, false).is_ok();
            *presentation_result.printed() = Some(printed);
            presentation_result.waker.wake();
        }
        result
    }));

    match result {
        Ok(AuthenticationResult::Authenticated) => {
            let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
            let _ = write_stdout(deps, &format!("Authenticated MCP server '{encoded_name}'.\n"));
            RunResult::HandledSuccess
        }
        Ok(AuthenticationResult::IssuerMismatch(_)) => {
            let _ = write_mcp_operation_failure(deps, "auth", "McpAuthorizationIssuerMismatch");
            RunResult::HandledFailure
        }
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "auth", authenticate_error_name(error));
            RunResult::HandledFailure
        }
    }
}

fn dispatch_mcp_logout<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult
where
    T: HttpTransport,
{
    if rest.len() != 1 || rest[0].is_empty() {
        let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
        return RunResult::HandledFailure;
    }
    let name = rest[0].as_str();

    let loaded = match load_mcp_command_runtime(cfg, deps) {
        Ok(loaded) => loaded,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "logout", &error.message);
            return RunResult::HandledFailure;
        }
    };
    let _ = write_config_diagnostics(deps, &loaded.startup.config_diagnostics);

    let Some(mut runtime) = loaded.runtime else {
        let _ = write_mcp_operation_failure(deps, "logout", "McpServerNotFound");
        return RunResult::HandledFailure;
    };

    let discovering = runtime.discovery == DiscoveryState::Loading;
    let server_index = match authentication_server_index(&runtime.servers, name, discovering) {
        Ok(index) => index,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "logout", authentication_server_error_name(error));
            return RunResult::HandledFailure;
        }
    };

    let status = RuntimeStatus {
        discovering: runtime.discovery == DiscoveryState::Loading,
        retiring: runtime.retiring().load(std::sync::atomic::Ordering::Acquire),
        legacy_url_generation: runtime.legacy_url_generation().map_or(0, std::num::NonZeroU64::get),
    };
    let now_ms = i64::try_from(monotonic_millis(cfg.mcp_seams.clock.as_ref())).unwrap_or(i64::MAX);

    let cancel = CancelToken::new();
    let lifecycle = credential_lifecycle(&cfg.mcp_seams, &cancel);
    let post = cli_post_seams(cfg);
    let mut held = None;
    let mut waiters = Waiters::new();
    let mut server = runtime.servers.remove(server_index);
    let mut tracking = LegacyUrlTracking {
        registry: &mut runtime.legacy_urls,
        waiters: &mut waiters,
        sink: None,
    };
    let result = futures_executor::block_on(logout_server(
        &mut server,
        &mut held,
        &mut tracking,
        &lifecycle,
        post,
        status,
        now_ms,
    ));
    runtime.servers.insert(server_index, server);

    let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
    match result {
        Ok(result) if !result.removed => {
            let _ = write_stdout(
                deps,
                &format!("No stored MCP credentials found for '{encoded_name}'.\n"),
            );
            RunResult::HandledSuccess
        }
        Ok(result) if result.revocation_failed => {
            let _ = write_stdout(
                deps,
                &format!("Logged out of MCP server '{encoded_name}' locally; remote revocation failed.\n"),
            );
            RunResult::HandledSuccess
        }
        Ok(_) => {
            let _ = write_stdout(deps, &format!("Logged out of MCP server '{encoded_name}'.\n"));
            RunResult::HandledSuccess
        }
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "logout", logout_error_name(error));
            RunResult::HandledFailure
        }
    }
}

fn dispatch_mcp_trust<T>(rest: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult {
    let action = match parse_top_level_project_mcp_action(rest) {
        Ok(action) => action,
        Err(_) => {
            let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
            return RunResult::HandledFailure;
        }
    };
    let workspace_root = match std::env::current_dir() {
        Ok(path) => path,
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "trust", &error.to_string());
            return RunResult::HandledFailure;
        }
    };
    if let Err(error) = (cfg.attempt_project_mcp_mutation)(&workspace_root, action.clone()) {
        let _ = write_mcp_operation_failure(deps, "trust", &error);
        return RunResult::HandledFailure;
    }
    let _ = write_mcp_trust_success(deps, workspace_root.to_string_lossy().as_ref(), action);
    RunResult::HandledSuccess
}

fn cli_discovery_run<'run, T>(
    cfg: &'run Config<'run, T>,
    lifecycle: &'run trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle<'run>,
    runtime_generation: u64,
) -> DiscoveryRun<'run, 'static>
where
    T: HttpTransport,
{
    DiscoveryRun {
        attach: cfg.mcp_seams.attach.as_ref(),
        seams: cli_post_seams(cfg),
        lifecycle,
        access: Access::Unrestricted,
        runtime_generation,
        waiters: &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
        environment: cfg.environment.as_ref(),
        app_version: &cfg.mcp_seams.app_version,
        limits: &cfg.mcp_seams.limits,
        reserved: &NoReservedToolNames,
        diagnostic: &CommandProtocolDiagnostic,
        reader: &NO_READER_FINISH,
        tracer: &cfg.mcp_tracer,
    }
}

fn cli_post_seams<'cfg, T>(cfg: &'cfg Config<'cfg, T>) -> PostSeams<'cfg> {
    PostSeams {
        http: cfg.mcp_seams.http.as_ref(),
        clock: cfg.mcp_seams.clock.as_ref(),
        timer: cfg.mcp_seams.timer.as_ref(),
    }
}

fn cli_tool_publication<'cfg, T>(cfg: &'cfg Config<'cfg, T>) -> ToolPublication<'cfg> {
    ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &NoReservedToolNames,
        tracer: &cfg.mcp_tracer,
    }
}

fn health_credential_error_name(error: HealthCredentialError) -> &'static str {
    match error {
        HealthCredentialError::DiscoveryInProgress => "McpDiscoveryInProgress",
        HealthCredentialError::Stored(_) => "CredentialError",
    }
}

/// Where `name` sits among `servers`, once it is a server that can authenticate.
///
/// The index travels with the check, so the server checked is the one used.
fn authentication_server_index(
    servers: &[trogonai_harness_mcp::server_runtime::server::McpServer],
    name: &str,
    discovering: bool,
) -> Result<usize, AuthenticationServerError> {
    let position = servers.iter().position(|candidate| candidate.config.name == name);
    authentication_server(position.and_then(|index| servers.get(index)), discovering)?;
    position.ok_or(AuthenticationServerError::ServerNotFound)
}

fn authentication_server_error_name(error: AuthenticationServerError) -> &'static str {
    match error {
        AuthenticationServerError::DiscoveryInProgress => "McpDiscoveryInProgress",
        AuthenticationServerError::ServerNotFound => "McpServerNotFound",
        AuthenticationServerError::NotRemote => "McpAuthenticationNotRemote",
    }
}

fn authenticate_error_name(error: AuthenticateError) -> &'static str {
    match error {
        AuthenticateError::NotRemote => "McpAuthenticationNotRemote",
        AuthenticateError::ClientSecretMissing(_) => "ClientSecretMissing",
        AuthenticateError::Publication(_) => "McpAuthorityChanged",
        AuthenticateError::Authorization(_) => "McpAuthorizationFailed",
        AuthenticateError::Stored(_) => "CredentialStoreError",
        AuthenticateError::Resumed(_) => "McpSubscriptionRecoveryFailed",
    }
}

fn logout_error_name(error: LogoutError) -> &'static str {
    match error {
        LogoutError::NotRemote => "McpAuthenticationNotRemote",
        LogoutError::AuthorityChanged => "McpAuthorityChanged",
        LogoutError::Stored(_) => "CredentialStoreError",
    }
}

fn dispatch_mcp_add<T: HttpTransport>(tokens: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult {
    let _ = write_mcp_profile_warning_if_present(cfg, deps);
    let token_refs: Vec<&str> = tokens.iter().map(String::as_str).collect();
    let request = match parse_add_request(&token_refs) {
        Ok(intent) => intent,
        Err(AddIntentError::Usage) => {
            let _ = write_mcp_add_usage(deps);
            return RunResult::HandledFailure;
        }
        Err(error) => {
            let _ = write_mcp_operation_failure(deps, "add", add_intent_error_name(error));
            return RunResult::HandledFailure;
        }
    };

    let saved_name = match &request.intent {
        AddIntent::Local { name, .. } | AddIntent::Http { name, .. } => name.clone(),
        AddIntent::Slack { .. } => "slack".to_owned(),
    };
    let automatic = match &request.intent {
        AddIntent::Http { name, url } if request.login_after => Some(
            trogonai_harness_mcp::command_provider::AddedHttpServer {
                name: name.clone(),
                url: url.clone(),
            }
            .configuration(),
        ),
        _ => None,
    };
    let result = match (cfg.add_mcp_profile_server)(request.intent) {
        Ok(result) => result,
        Err(error_name) => {
            let _ = write_mcp_operation_failure(deps, "add", &error_name);
            return RunResult::HandledFailure;
        }
    };

    if let Some(warning) = result.warning {
        let _ = write_mcp_profile_warning(deps, warning);
    }
    let name = saved_name;
    let _ = write_mcp_profile_mutation_success(deps, "Saved", "to", &name, &result.profile_path);
    if name == "slack" && tokens.first().is_some_and(|token| token == "--preset") {
        let _ = write_stdout(
            deps,
            "Run `trogonai-agent mcp auth slack` to authenticate the Slack app.\n",
        );
    }
    if let Some(expected) = automatic {
        authenticate_added_server(&expected, cfg, deps);
    }
    RunResult::HandledSuccess
}

fn authenticate_added_server<T: HttpTransport>(
    expected: &trogonai_harness_mcp::contract::ServerConfig,
    cfg: &Config<'_, T>,
    deps: &RunDeps,
) {
    let name = expected.name.as_str();
    let follow_up = |reason: &str| {
        let safe_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
        let _ = write_stdout(
            deps,
            &format!("{reason} Run `trogonai-agent mcp auth {safe_name}` to sign in.\n"),
        );
    };
    let loaded = match load_mcp_command_runtime(cfg, deps) {
        Ok(loaded) => loaded,
        Err(_) => {
            follow_up("The server is saved, but its login could not be checked.");
            return;
        }
    };
    let Some(mut runtime) = loaded.runtime else {
        follow_up("The server is saved.");
        return;
    };
    let Some(index) = runtime.servers.iter().position(|server| &server.config == expected) else {
        follow_up("The saved server configuration changed before sign-in.");
        return;
    };
    let cancel = CancelToken::new();
    let lifecycle = credential_lifecycle(&cfg.mcp_seams, &cancel);
    let publication = cli_tool_publication(cfg);
    let discovery_cancelled = runtime.discovery_cancelled();
    let retiring = runtime.retiring();
    let control = connection_control(&discovery_cancelled, &retiring);
    let connect = server_connect(
        &cfg.mcp_seams,
        &publication,
        &lifecycle,
        control,
        auth_effect_access(Access::Unrestricted, runtime.generation().get()),
        cfg.environment.as_ref(),
        runtime.elicitation(),
        cli_post_seams(cfg),
    );
    let mut claimed = HashSet::new();
    let server = &mut runtime.servers[index];
    let result = futures_executor::block_on(trogonai_harness_mcp::server_runtime::connect::connect_server(
        server,
        &mut claimed,
        connect,
        &NO_READER_FINISH,
    ));
    let needs_login = server.has_challenge();
    futures_executor::block_on(server.disconnect(cli_post_seams(cfg)));
    if !needs_login {
        if result.is_err() {
            follow_up("The server is saved, but its login could not be checked.");
        }
        return;
    }
    if !trogonai_harness_mcp::command_provider::automatic_browser_available(cfg.environment.as_ref()) {
        follow_up("This server needs authentication.");
        return;
    }
    if dispatch_mcp_auth_checked(&[name.to_owned(), "--open".to_owned()], cfg, deps, Some(expected))
        == RunResult::HandledFailure
    {
        follow_up("The server is saved, but sign-in did not complete.");
    }
}

fn dispatch_mcp_remove<T>(tokens: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult {
    let _ = write_mcp_profile_warning_if_present(cfg, deps);
    if tokens.len() != 1 || tokens[0].is_empty() {
        let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
        return RunResult::HandledFailure;
    }
    let name = tokens[0].clone();
    let result = match (cfg.remove_mcp_profile_server)(name.clone()) {
        Ok(result) => result,
        Err(error_name) => {
            let _ = write_mcp_operation_failure(deps, "remove", &error_name);
            return RunResult::HandledFailure;
        }
    };
    if let Some(warning) = result.warning {
        let _ = write_mcp_profile_warning(deps, warning);
    }
    if !result.removed {
        let encoded_name = TerminalSafe::encode(name.as_bytes(), 160).into_string();
        let _ = write_stderr(
            deps,
            &format!("MCP server '{encoded_name}' was not found in the profile.\n"),
        );
        return RunResult::HandledFailure;
    }
    let _ = write_mcp_profile_mutation_success(deps, "Removed", "from", &name, &result.profile_path);
    RunResult::HandledSuccess
}

fn dispatch_mcp_path<T>(tokens: &[String], cfg: &Config<'_, T>, deps: &RunDeps) -> RunResult {
    if !tokens.is_empty() {
        let _ = write_top_level_usage(&deps.write_stderr, cfg.command_catalog, TopLevelKind::Mcp);
        return RunResult::HandledFailure;
    }
    let Some(home) = deps.profile_home() else {
        let _ = write_mcp_operation_failure(deps, "path", "HomeNotSet");
        return RunResult::HandledFailure;
    };
    let path = trogonai_harness_types::Profile::in_home(&home).mcp_config();
    let encoded_path = TerminalSafe::encode(path.display().to_string().as_bytes(), 512).into_string();
    let _ = write_stdout(deps, &encoded_path);
    let _ = write_stdout(deps, "\n");
    RunResult::HandledSuccess
}

const fn add_intent_error_name(error: AddIntentError) -> &'static str {
    match error {
        AddIntentError::Usage => "McpAddUsage",
        AddIntentError::InvalidServerName => "InvalidServerName",
        AddIntentError::InvalidUrl => "InvalidUrl",
        AddIntentError::InvalidSlackOAuth => "InvalidSlackOAuth",
    }
}

#[cfg(test)]
pub(crate) mod tests;
