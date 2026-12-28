//! One ACP connection: what it knows between frames, and what it does with
//! each one.
//!
//! The session handlers `dispatch` routes to live behind
//! [`SessionBackend`](crate::session_backend::SessionBackend), one arm per
//! host, and `session/prompt` behind
//! [`PromptHandler`](crate::prompt_seam::PromptHandler) until `prompt.rs`
//! lands.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};

use thiserror::Error;
use trogonai_harness_agent::context_contract::GatheredContextSnapshot;
use trogonai_harness_agent::launch_config::LaunchConfig;
use trogonai_harness_agent::startup_skills::load_skills;
use trogonai_harness_agent::startup_state::{
    RunRoute, StartupState, StartupStateError, load_embedded_startup_state, load_startup_state_for_run,
    load_startup_state_without_credentials,
};
use trogonai_harness_agent::worker_runtime::WorkerRuntime;
use trogonai_harness_auth::{
    AuthMode, CredentialResolver, LoadMode, NoOAuthTransport, SelectedCredential, SessionStore as AuthSessionStore,
    catalog_access_for_credential, catalog_access_for_credential_and_account, missing_credential_message,
};
use trogonai_harness_config::MaxAgentSteps;
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_config::{ConfigPaths, ConfigSource, OpenMode, PathsError, Store, StoreError, StoreHost};
use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_contracts::provider::{StreamProvider, ToolChoice};
use trogonai_harness_contracts::{
    ExecutionAdmission, ExecutionPolicy, ExecutionPolicyDisposition, ExecutionTerminal, OperationId,
};
use trogonai_harness_gateway::model_catalog::{CatalogEntry, CatalogOutcome};
use trogonai_harness_gateway::{
    CatalogCapabilities, CatalogLoader, CatalogRequest, CatalogView, FailureCategory, capabilities::Cancelled,
    capabilities::CapabilityResolver,
};
use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Clock, Entropy, Environment, FileSystem, Host, Timer, Tracer, trace_log};
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::legacy_url_registry::Waiters;
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_session::log::Options;
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_skills::{ROOT_POLICY, SkillHost, SkillRuntime, trace_diagnostics};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::{
    CacheLimits, HookRuntime, HookRuntimeView, Modes, SearchProvider, WebFetchCache, WebSearchRuntime,
};
use trogonai_harness_types::{
    Credential, CredentialSource, ModeId, ModelId, ProviderId, ReasoningEffort, TurnOperation, UnixMillis,
};
use trogonai_harness_workspace::access::{DirectoryIdentities, WorkspaceAccess};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::active_session::ActiveSessionState;
use crate::jsonrpc::{
    AsyncByteSource, ByteSource, CapabilityRejection, ErrorData, FrameSink, LineRead, Message, ModelCapability, Reader,
    RequestId, RpcError, Writer, error_code, parse_message,
};
use crate::kernel_checkpoint::{self, KernelCheckpointError};
use crate::legacy_url::PendingLegacyUrls;
use crate::native_sessions::{
    config_options, default_mode, internal, invalid_params, not_initialized, unsupported_capability, write_error,
    write_response,
};
use crate::outbound::OutboundRequests;
use crate::prompt::no_active_session_rpc_error;
use crate::prompt::operation::{prompt_operation, prompt_operation_id};
use crate::prompt_seam::{PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::resolved_credential::ResolvedCredential;
use crate::session_backend::{ModelCommitError, SessionBackend, SessionBackendError};
use crate::stdio::{StandardOutput, standard_reader};
use crate::steering::SteerAdmission;
use crate::wire::trogonai::{carries_operation_id, parse_libtrogonai_params};
use crate::wire::v1::requests::{
    SetConfigOptionRequest, SetModeRequest, cancelled_request_id, config_option_id, parse_set_mode, session_id,
};
use crate::wire::{
    self, AcpMethod, CONTEXT_PENDING_METHOD, InitializeRefusal, ProtocolVersion, SessionMethods, initialize_response,
    parse_initialize_request,
};

/// How a request's `sessionId` relates to the connection's active session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionTargetDecision {
    /// The id names the session that is open.
    Exact,
    /// No `sessionId` was supplied, or it was empty.
    Missing,
    /// The connection has no session open.
    Inactive,
    /// A session is open, but it is not the one named.
    Mismatch,
}

/// Decides whether `supplied` names the active session.
#[must_use]
pub fn decide_session_target(
    active_session_id: Option<&str>,
    supplied: Option<&serde_json::Value>,
) -> SessionTargetDecision {
    let Some(active) = active_session_id else {
        return SessionTargetDecision::Inactive;
    };
    let Some(value) = supplied else {
        return SessionTargetDecision::Missing;
    };
    let Some(text) = value.as_str().filter(|text| !text.is_empty()) else {
        return SessionTargetDecision::Missing;
    };
    if active == text {
        SessionTargetDecision::Exact
    } else {
        SessionTargetDecision::Mismatch
    }
}

/// Whether two request ids name the same outstanding ask.
#[must_use]
pub fn request_ids_equal(lhs: &RequestId, rhs: &RequestId) -> bool {
    match (lhs, rhs) {
        (RequestId::Integer(left), RequestId::Integer(right)) => left == right,
        (RequestId::Text(left), RequestId::Text(right)) => left == right,
        (RequestId::Null, RequestId::Null) => true,
        _ => false,
    }
}

/// Reads a request id out of a JSON value.
#[must_use]
pub fn request_id_from_value(value: &serde_json::Value) -> Option<RequestId> {
    match value {
        serde_json::Value::Number(number) => number.as_i64().map(RequestId::Integer),
        serde_json::Value::String(text) => Some(RequestId::Text(text.clone())),
        serde_json::Value::Null => Some(RequestId::Null),
        _ => None,
    }
}

/// Whether `source` authorizes model calls on `provider`.
#[must_use]
pub fn credential_matches_provider(
    source: Option<CredentialSource>,
    provider: trogonai_harness_types::ProviderId,
) -> bool {
    provider.authorizes_credential(source)
}

/// Whether a credential can still be used at `now_ms`.
///
/// A refreshable source whose refresh deadline has passed is not ready: the
/// token must be renewed before it is offered to a provider again.
#[must_use]
pub fn credential_ready_at(
    source: Option<CredentialSource>,
    token: &str,
    refresh_after_ms: Option<i64>,
    now_ms: i64,
) -> bool {
    let Some(source) = source else {
        return false;
    };
    if token.is_empty() {
        return false;
    }
    if trogonai_harness_auth::source_refreshable(source)
        && let Some(refresh_after_ms) = refresh_after_ms
        && refresh_after_ms <= now_ms
    {
        return false;
    }
    true
}

/// Moves a resolved credential onto the connection and the active session.
pub(crate) fn adopt_server_credential<Transport>(
    state: &mut ServerState<Transport>,
    mut credential: SelectedCredential,
) {
    let refresh_after_ms = credential.refresh_after.map(UnixMillis::as_millis);
    let account_id = credential.account_id.take();
    let gateway_team = credential.team_id.take().or(credential.team_slug.take());
    let api_key = credential.token.clone();
    let credential_source = credential.source;

    {
        let mut connection = state.connection.borrow_mut();
        connection
            .resolved_credential
            .resolve(api_key.clone(), gateway_team.clone());
        connection.api_key = Some(api_key.clone());
        connection.credential_source = Some(credential_source);
        connection.credential_refresh_after_ms = refresh_after_ms;
        connection.account_id = account_id.clone();
        connection.gateway_team = gateway_team;
    }

    if let Some(active) = &state.active_session {
        let mut settings = active.settings_mut();
        settings.authorization = api_key.clone().into();
        settings.api_key = Some(api_key);
        settings.credential_source = Some(credential_source);
        settings.credential_refresh_after_ms = refresh_after_ms;
        settings.account_id = account_id;
    }
}

/// Ensures the connection and active session carry a credential authorized for
/// `provider`.
///
/// Answers `false` when no credential could be resolved for that route.
pub(crate) async fn select_credential_for_provider<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    provider: ProviderId,
) -> bool {
    let now_ms = UnixMillis::from_system_time(state.host.clock.now()).map_or(0, UnixMillis::as_millis);
    // Every configured provider's key carries the same source, so the source
    // alone cannot say whose key is held. One is reused only by the provider
    // the session is already on.
    let held_key_is_for_provider = match provider {
        ProviderId::Configured(_) => state
            .active_session
            .as_ref()
            .is_some_and(|active| active.settings().provider == provider),
        _ => true,
    };

    if let Some(active) = &state.active_session {
        let settings = active.settings();
        if settings.authorization.is_host_managed()
            && state.cfg.stream_provider.is_some()
            && settings.provider == provider
        {
            return true;
        }
        if held_key_is_for_provider
            && credential_matches_provider(settings.credential_source, provider)
            && settings.api_key.as_ref().is_some_and(|api_key| {
                credential_ready_at(
                    settings.credential_source,
                    api_key.expose(),
                    settings.credential_refresh_after_ms,
                    now_ms,
                )
            })
        {
            return true;
        }
    }

    {
        let connection = state.connection.borrow();
        if held_key_is_for_provider
            && credential_matches_provider(connection.credential_source, provider)
            && connection.api_key.as_ref().is_some_and(|api_key| {
                credential_ready_at(
                    connection.credential_source,
                    api_key.expose(),
                    connection.credential_refresh_after_ms,
                    now_ms,
                )
            })
        {
            return true;
        }
    }

    let credential = if provider == ProviderId::Gateway
        && let Some(override_token) = &state.cfg.credential_override
        && let Ok(token) = Credential::new(override_token.as_str())
    {
        Some(SelectedCredential {
            token,
            source: CredentialSource::AiGatewayApiKey,
            account_id: None,
            team_id: None,
            team_slug: None,
            refresh_after: None,
        })
    } else {
        let Some(home) = state.host.home.as_ref() else {
            return false;
        };
        let sessions = AuthSessionStore::new(
            home.store.clone(),
            Arc::clone(&state.host.clock),
            Arc::clone(&state.host.timer),
        );
        let oauth_transport = NoOAuthTransport;
        let configured_providers = state.connection.borrow().configured_providers.clone();
        let resolver = CredentialResolver::new(
            &sessions,
            state.cfg.secret_store.as_ref(),
            &oauth_transport,
            state.host.environment.as_ref(),
            state.host.clock.as_ref(),
        )
        .with_configured_providers(&configured_providers);
        let preferred = if provider == ProviderId::Gateway {
            state.connection.borrow().credential_source
        } else {
            None
        };
        resolver
            .resolve_for_provider(LoadMode::RefreshIfNeeded, provider, preferred, &state.host.cancel)
            .await
            .credential
    };

    let Some(credential) = credential else {
        return false;
    };
    adopt_server_credential(state, credential);
    true
}

/// A refreshed credential no longer matches the authority the connection holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("credential authority changed")]
pub struct CredentialAuthorityChangedError;

/// The name this error went by before it gained the `Error` suffix.
pub type CredentialAuthorityChanged = CredentialAuthorityChangedError;

/// A subscription refresh returned a different ChatGPT account than expected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("chatgpt account changed")]
pub struct ChatGptAccountChangedError;

/// The name this error went by before it gained the `Error` suffix.
pub type ChatGptAccountChanged = ChatGptAccountChangedError;

/// Why a refreshed credential was not published onto the connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialPublicationError {
    /// The credential source or team no longer matches.
    #[error("credential authority changed")]
    AuthorityChanged,
    /// The subscription account no longer matches.
    #[error("chatgpt account changed")]
    ChatGptAccountChanged,
}

/// Why a model credential could not be refreshed for publication.
#[derive(Debug, Error)]
pub enum CredentialRefreshError {
    /// Auth storage or refresh failed.
    #[error(transparent)]
    Auth(#[from] trogonai_harness_auth::CredentialError),
    /// Publication was refused after refresh.
    #[error(transparent)]
    Publication(#[from] CredentialPublicationError),
    /// The subscription account changed during refresh.
    #[error("chatgpt account changed")]
    ChatGptAccountChanged,
}

/// Asks a configured provider what it serves, and to describe `model` when
/// neither its definition nor that answer does, and records what it says on
/// the connection's registry. With no `model`, only the list is asked for.
///
/// Both readers of a model's limits, the capability resolver and the wire
/// encoder, are built from that registry, so they keep agreeing. Nothing is
/// asked when a host supplies the stream itself or the session holds no key.
pub async fn describe_configured_model<Transport: HttpTransport>(
    state: &ServerState<Transport>,
    provider: ProviderId,
    model: Option<&ModelId>,
) {
    if cfg!(target_arch = "wasm32") || state.cfg.stream_provider.is_some() {
        return;
    }
    if !matches!(provider, ProviderId::Configured(_)) {
        return;
    }
    // The registry leaves the connection for the wait: a borrow must not be
    // held across it.
    let (mut registry, descriptions, key) = {
        let connection = state.connection.borrow();
        (
            connection.configured_providers.clone(),
            connection.model_descriptions.clone(),
            connection.api_key.clone(),
        )
    };
    let timing = trogonai_harness_gateway::ConfiguredStreamTiming::new(
        Arc::clone(&state.host.clock),
        Arc::clone(&state.host.timer),
    );
    let key = key
        .as_ref()
        .map(trogonai_harness_types::Credential::expose)
        .filter(|key| !key.is_empty());
    let cancel = trogonai_harness_host::CancelToken::new();
    // The whole list first, so the model option can offer it. The selected
    // model is then asked about on its own only if the list left it out.
    trogonai_harness_agent::configured_route::describe_served_models(
        &mut registry,
        &descriptions,
        provider,
        state.cfg.gateway_provider.transport(),
        &timing,
        key,
        &cancel,
    )
    .await;
    if let Some(model) = model {
        trogonai_harness_agent::configured_route::describe_selected_model(
            &mut registry,
            &descriptions,
            provider,
            model,
            state.cfg.gateway_provider.transport(),
            &timing,
            key,
            &cancel,
        )
        .await;
    }
    state.connection.borrow_mut().configured_providers = registry;
}

/// How [`refresh_model_catalog_for_options`] selects a model catalog source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CatalogRefreshPolicy {
    /// Native builds may describe configured routes and fall back to the
    /// session credential's gateway catalog when no host catalog is configured.
    Native,
    /// WASM builds may refresh only an explicitly configured host-managed
    /// catalog using [`trogonai_harness_auth::CatalogAccess::HostManaged`].
    WasmHostOnly,
}

impl CatalogRefreshPolicy {
    const fn current() -> Self {
        if cfg!(target_arch = "wasm32") {
            Self::WasmHostOnly
        } else {
            Self::Native
        }
    }
}

/// Refreshes the model catalog when a session is open and the cache is due.
///
/// In `wasm32` builds, only an explicitly configured host-managed model catalog
/// (`cfg.model_catalog`) may refresh, always using
/// [`trogonai_harness_auth::CatalogAccess::HostManaged`] and never touching a
/// local credential or configured HTTP route. Hosted pinned routes are never
/// altered.
///
/// # Errors
///
/// Returns [`Cancelled`] when the caller stopped waiting.
pub async fn refresh_model_catalog_for_options<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
) -> Result<(), Cancelled> {
    refresh_model_catalog_for_options_with_policy(state, CatalogRefreshPolicy::current()).await
}

async fn refresh_model_catalog_for_options_with_policy<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    policy: CatalogRefreshPolicy,
) -> Result<(), Cancelled> {
    if state.hosted_route.is_some() || state.connection.borrow().hosted.is_some() {
        return Ok(());
    }
    let Some(active) = state.active_session.as_ref() else {
        return Ok(());
    };
    debug_assert!(state.active_prompt.is_none());
    let provider = active.settings().provider;
    let model = active.settings().model.clone();
    if policy == CatalogRefreshPolicy::Native {
        describe_configured_model(state, provider, Some(&model)).await;
    }
    let Some(active) = state.active_session.as_ref() else {
        return Ok(());
    };
    let endpoint = state.cfg.gateway_models_path.clone();
    let (credential_source, api_key, gateway_team) =
        if policy == CatalogRefreshPolicy::Native && state.cfg.model_catalog.is_none() {
            let settings = active.settings();
            let connection = state.connection.borrow();
            (
                settings.credential_source,
                settings.api_key.clone(),
                connection.gateway_team.clone(),
            )
        } else {
            (None, None, None)
        };
    // A host-managed catalog owns its authentication. It can describe the
    // model before the first turn even when there is no local credential,
    // including in WASM when explicitly granted by the host.
    let (loader, access) = match &state.cfg.model_catalog {
        Some(source) => {
            if provider != ProviderId::Gateway || source.provider_id() != provider {
                return Ok(());
            }
            (
                CatalogLoader::new(source.as_ref()),
                trogonai_harness_auth::CatalogAccess::HostManaged,
            )
        }
        None => {
            if policy == CatalogRefreshPolicy::WasmHostOnly {
                return Ok(());
            }
            let Some(loader) = catalog_provider_for(&state.cfg, provider) else {
                return Ok(());
            };
            let Some(api_key) = api_key.as_ref() else {
                return Ok(());
            };
            (
                loader,
                catalog_access_for_credential(credential_source, api_key, gateway_team.as_deref()),
            )
        }
    };
    let request = CatalogRequest {
        access,
        endpoint: endpoint.as_str(),
        view: CatalogView::Full,
    };
    let mut capability_resolver = std::mem::take(&mut state.connection.borrow_mut().capability_resolver);
    let result = capability_resolver
        .refresh_if_due(&loader, &request, state.host.clock.as_ref())
        .await;
    state.connection.borrow_mut().capability_resolver = capability_resolver;
    result
}

/// `handleKernelCheckpoint`.
pub(crate) fn handle_kernel_checkpoint<Transport: HttpTransport + Clone + 'static>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let params = match parse_libtrogonai_params(msg.params.as_ref()) {
        Ok(params) => params,
        Err(_) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "Invalid libtrogonai checkpoint params",
            );
        }
    };
    let Some(active) = state
        .active_session
        .as_ref()
        .filter(|active| active_libtrogonai_session(Some(active.session_id.as_str()), params).is_some())
    else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Unknown libtrogonai session");
    };
    let history = active.runtime.borrow().snapshot_history();
    let usage = *active.kernel_turn_usage.borrow();
    let context = checkpoint_context(state);
    let encoded = match kernel_checkpoint::encode_with_context(&history, usage, Some(&context))
        .map(|bytes| trogonai_harness_text::base64::encode(&bytes))
    {
        Ok(encoded) => encoded,
        Err(KernelCheckpointError::TooLarge) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "libtrogonai checkpoint is too large",
            );
        }
        Err(_) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_REQUEST,
                "libtrogonai checkpoint is unavailable",
            );
        }
    };
    write_response(state, msg, &responses::checkpoint(&encoded))
}

/// `handleKernelRestore`.
pub(crate) fn handle_kernel_restore<Transport: HttpTransport + Clone + 'static>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let params = match parse_libtrogonai_params(msg.params.as_ref()) {
        Ok(params) => params,
        Err(_) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "Invalid libtrogonai restore params",
            );
        }
    };
    let active_id = state.active_session.as_ref().map(|active| active.session_id.as_str());
    let Some(active) = state
        .active_session
        .as_ref()
        .filter(|active| active_libtrogonai_session(active_id, params) == Some(active.session_id.as_str()))
    else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Unknown libtrogonai session");
    };
    let Some(checkpoint) = params.get("checkpoint").and_then(serde_json::Value::as_str) else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Missing libtrogonai checkpoint");
    };
    let decoded = match kernel_checkpoint::decode_base64_with_context(checkpoint) {
        Ok(decoded) => decoded,
        Err(KernelCheckpointError::TooLarge) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "libtrogonai checkpoint is too large",
            );
        }
        Err(KernelCheckpointError::UnsupportedVersion) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "libtrogonai checkpoint was written by a newer trogonai",
            );
        }
        Err(_) => {
            return write_error(state, msg, error_code::INVALID_PARAMS, "Invalid libtrogonai checkpoint");
        }
    };
    let current = checkpoint_context(state);
    let comparison = decoded
        .context
        .as_ref()
        .map_or(crate::checkpoint_context::ContextComparison::Unavailable, |saved| {
            saved.compare(&current)
        });
    if active
        .restore_kernel_checkpoint(decoded.history, decoded.usage)
        .is_err()
    {
        return write_error(
            state,
            msg,
            error_code::INVALID_PARAMS,
            "Invalid or non-fresh libtrogonai checkpoint",
        );
    }
    write_response(
        state,
        msg,
        &responses::context_result(&comparison.to_json(decoded.context.as_ref(), &current)),
    )
}

fn checkpoint_context<Transport: HttpTransport + Clone + 'static>(
    state: &ServerState<Transport>,
) -> crate::checkpoint_context::CheckpointContext {
    let tool_schema_digest = state.prompt_handles().and_then(|handles| {
        crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, Some(&state.subagent_provider))
            .ok()
            .and_then(|tools| {
                ToolSchemaDigest::of_specs(tools.registry.tools().map(|tool| tool.spec().clone()).collect()).ok()
            })
    });
    CheckpointContext {
        producer: CheckpointProducer::new(concat!("trogonai-acp/", env!("CARGO_PKG_VERSION"))).ok(),
        tool_schema_digest,
        model: state
            .active_session
            .as_ref()
            .and_then(|active| CheckpointModel::new(active.settings().model.as_str()).ok()),
    }
}

/// `_libtrogonai/wake`: the client saw something arrive for an idle session.
///
/// Runs the session's `wake` prompt hooks and holds what they return for the
/// session's next turn. ACP lets only the client start a turn, so the answer
/// tells it whether to: `pending` means context is waiting and a
/// `session/prompt` will deliver it; `empty` means there was nothing new;
/// `running` means a turn is under way and its own boundaries pull context.
pub(crate) async fn handle_prompt_hook_wake<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let Some(active) = state
        .active_session
        .as_ref()
        .filter(|active| msg.params.as_ref().and_then(session_id) == Some(active.session_id.as_str()))
    else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Unknown libtrogonai session");
    };
    let hooks = active.prompt_hooks.borrow().clone();
    let Some(hooks) = hooks.filter(|hooks| hooks.runs_at(crate::prompt_hooks::HookPoint::Wake)) else {
        return write_error(
            state,
            msg,
            error_code::INVALID_REQUEST,
            "This session has no prompt hook at the wake point",
        );
    };
    let outcome = if state.active_prompt.is_some() {
        crate::prompt_hook_runner::WakeOutcome::Running
    } else if let Some(caller) = wake_caller(state, active) {
        crate::prompt_hook_runner::wake(&wake_run(state, active, hooks, &caller)).await
    } else {
        crate::prompt_hook_runner::WakeOutcome::Empty
    };
    write_response(state, msg, &responses::outcome(outcome.name()))
}

/// Who carries an idle session's wake hook calls to its MCP servers; `None`
/// when the session has no prompt handles to call them with.
fn wake_caller<Transport>(
    state: &ServerState<Transport>,
    active: &crate::active_session::ActiveSessionState,
) -> Option<crate::prompt::context::AcpContext<Transport>> {
    let handles = state.prompt_handles()?;
    let policy = crate::prompt::context::CapturedTurnPolicy::from_settings(&active.settings());
    Some(crate::prompt::context::AcpContext::new(handles, policy))
}

/// One round of an idle session's wake hooks.
fn wake_run<'run, Transport>(
    state: &'run ServerState<Transport>,
    active: &'run crate::active_session::ActiveSessionState,
    hooks: Rc<crate::prompt_hooks::PromptHooks>,
    caller: &'run crate::prompt::context::AcpContext<Transport>,
) -> crate::prompt_hook_runner::HookRun<'run> {
    crate::prompt_hook_runner::HookRun {
        hooks,
        caller,
        timer: state.host.timer.as_ref(),
        clock: state.host.clock.as_ref(),
        tracer: state.host.tracer.as_ref(),
        session_id: active.session_id.as_str(),
    }
}

/// The idle session's hooks and how often to run their `wake` hooks, when
/// it asked the host to with `wakeEveryMs`.
fn idle_wake_hooks<Transport>(
    state: &ServerState<Transport>,
) -> Option<(Rc<crate::prompt_hooks::PromptHooks>, std::time::Duration)> {
    let hooks = state.active_session.as_ref()?.prompt_hooks.borrow().clone()?;
    let every = hooks.config().wake_every?;
    Some((hooks, every))
}

/// Runs the idle session's `wake` hooks and, when they found something new,
/// tells the client with one `_libtrogonai/context_pending` notification:
/// ACP lets only the client start the turn that delivers it.
async fn idle_wake<Transport>(state: &ServerState<Transport>, hooks: Rc<crate::prompt_hooks::PromptHooks>) {
    let Some(active) = state.active_session.as_ref() else {
        return;
    };
    let Some(caller) = wake_caller(state, active) else {
        return;
    };
    if !crate::prompt_hook_runner::hold_wake_context(&wake_run(state, active, hooks, &caller)).await {
        return;
    }
    let params = responses::context_pending(active.session_id.as_str());
    if let Err(error) = state.writer.lock().write_notification(CONTEXT_PENDING_METHOD, &params) {
        trace_log!(state.host.tracer, "acp", "context_pending not delivered: {error}");
    }
}

/// Accepts idempotent textual guidance for the active libtrogonai turn.
pub(crate) async fn handle_kernel_steer<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let Some(params) = msg.params.as_ref().and_then(serde_json::Value::as_object) else {
        return write_error(
            state,
            msg,
            error_code::INVALID_PARAMS,
            "Invalid libtrogonai steer params",
        );
    };
    let Some(active) = state
        .active_session
        .as_ref()
        .filter(|active| msg.params.as_ref().and_then(session_id) == Some(active.session_id.as_str()))
    else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Unknown libtrogonai session");
    };
    let parse_id = |name: &str| {
        params
            .get(name)
            .and_then(serde_json::Value::as_str)
            .ok_or(())
            .and_then(|raw| OperationId::new(raw).map_err(|_| ()))
    };
    let (Ok(operation_id), Ok(message_id), Some(text)) = (
        parse_id("operationId"),
        parse_id("messageId"),
        params.get("prompt").and_then(serde_json::Value::as_str),
    ) else {
        return write_error(
            state,
            msg,
            error_code::INVALID_PARAMS,
            "libtrogonai steer requires operationId, messageId, and prompt",
        );
    };
    if active.journal.is_attached() {
        if !active.steering.can_admit(&operation_id, &message_id, text) {
            return write_error(state, msg, -32020, "No active turn accepts this steering input");
        }
        let input = trogonai_harness_agent::portable_journal::JournalInput {
            id: match trogonai_harness_agent::portable_journal::JournalInputId::new(format!(
                "steer/{}",
                message_id.as_str()
            )) {
                Ok(id) => id,
                Err(error) => {
                    return write_error(state, msg, error_code::INVALID_PARAMS, error.to_string());
                }
            },
            operation: Some(trogonai_harness_agent::portable_journal::JournalOperationId::from(
                &operation_id,
            )),
            kind: trogonai_harness_agent::portable_journal::InputKind::Steer,
            text: text.to_owned(),
        };
        if let Err(error) = active.journal.accept(input).await {
            active.cancel_token.cancel();
            return write_error(
                state,
                msg,
                journal_error_code(&error),
                format!("portable journal: {error}"),
            );
        }
    } else if active.steering.would_queue(&message_id)
        && let Err(error) = crate::prompt::recovery_checkpoint::keep_steer(active, &state.host, text).await
    {
        return write_error(
            state,
            msg,
            error_code::REOPEN_REQUIRED,
            format!("steer not saved: {error}"),
        );
    }
    match active.steering.admit(operation_id, message_id, text.to_owned()) {
        SteerAdmission::Queued { index } => write_response(state, msg, &responses::queued(index)),
        SteerAdmission::Replayed {
            index,
            model_call_index,
        } => write_response(state, msg, &responses::replayed(index, model_call_index)),
        SteerAdmission::Conflict => {
            write_error(state, msg, -32022, "Steering message id was reused for different input")
        }
        SteerAdmission::NoActiveTurn => write_error(state, msg, -32020, "No active turn accepts steering"),
        SteerAdmission::Capacity => write_error(state, msg, -32020, "Steering queue is full"),
    }
}

/// Retains the latest replay-safe boundary behind a process-local capability.
pub(crate) fn handle_kernel_fork<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let params = match parse_libtrogonai_params(msg.params.as_ref()) {
        Ok(params) => params,
        Err(_) => {
            return write_error(
                state,
                msg,
                error_code::INVALID_PARAMS,
                "Invalid libtrogonai fork params",
            );
        }
    };
    let Some(active) = state
        .active_session
        .as_ref()
        .filter(|active| active_libtrogonai_session(Some(active.session_id.as_str()), params).is_some())
    else {
        return write_error(state, msg, error_code::INVALID_PARAMS, "Unknown libtrogonai session");
    };
    let snapshot = active.kernel_snapshot();
    let handle = crate::fork_registry::retain(Arc::clone(&snapshot), state.host.entropy.as_ref());
    write_response(
        state,
        msg,
        &responses::fork(
            &handle,
            snapshot.lineage.as_ref(),
            snapshot.revision,
            snapshot.in_flight.is_some(),
        ),
    )
}

/// The stream provider a turn on `provider` should call.
///
/// Explicit embedding streams remain authoritative; native configured streams
/// use the connection's validated profile binding and turn cancellation. The
/// default gateway route carries the same ten-minute stall watch as the other
/// agent routes, measured on this host's clock.
#[must_use]
pub fn stream_provider_for<Transport: HttpTransport + Clone + 'static>(
    cfg: &LaunchConfig<Transport>,
    provider: ProviderId,
    connection: &Connection,
    host: &ServerHost,
    cancel: trogonai_harness_host::CancelToken,
    session: Option<&trogonai_harness_types::SessionId>,
) -> Arc<dyn StreamProvider> {
    if let Some(provider) = &cfg.stream_provider {
        return Arc::clone(provider);
    }
    if matches!(provider, ProviderId::Configured(_)) {
        return trogonai_harness_agent::configured_route::stream_provider(
            provider,
            &connection.configured_providers,
            cfg.gateway_provider.transport().clone(),
            connection.api_key.clone(),
            trogonai_harness_gateway::ConfiguredStreamTiming::new(Arc::clone(&host.clock), Arc::clone(&host.timer)),
            cancel,
            session,
        );
    }
    let gateway = cfg.gateway_provider.clone();
    if provider == ProviderId::Gateway {
        return Arc::new(gateway.for_agent_stream(
            cfg.gateway_retry_count,
            Arc::clone(&host.clock),
            Arc::clone(&host.timer),
            cancel,
        ));
    }
    Arc::new(gateway)
}

pub(crate) async fn premium_latency_capability_for<Transport: HttpTransport>(
    state: &ServerState<Transport>,
    provider: ProviderId,
    model: &ModelId,
    routing: &trogonai_harness_types::ProviderRouting,
) -> trogonai_harness_types::service_tier::PremiumLatencyCapability {
    if provider != ProviderId::Gateway {
        return PremiumLatencyCapability::Unsupported;
    }
    if state
        .connection
        .borrow()
        .capability_resolver
        .available(model)
        .features()
        .premium_latency
        != PremiumLatencyCapability::Ultrafast
    {
        return PremiumLatencyCapability::Unknown;
    }
    let result = if let Some(host) = state.cfg.stream_provider.as_ref() {
        host.premium_latency_capability(model, routing).await
    } else {
        state
            .cfg
            .gateway_provider
            .premium_latency_capability(model, routing)
            .await
    };
    result.unwrap_or(PremiumLatencyCapability::Unknown)
}

/// The catalog loader for `provider`, when this build exposes one.
#[must_use]
pub fn catalog_provider_for<Transport: HttpTransport>(
    cfg: &LaunchConfig<Transport>,
    provider: ProviderId,
) -> Option<CatalogLoader<'_>> {
    if provider == ProviderId::Gateway {
        Some(CatalogLoader::new(&cfg.gateway_provider))
    } else {
        None
    }
}

/// Whether `params` names the session that is currently active.
#[must_use]
pub fn active_libtrogonai_session<'a>(
    active_session_id: Option<&'a str>,
    params: &serde_json::Value,
) -> Option<&'a str> {
    let requested = session_id(params)?;
    let active = active_session_id?;
    if active == requested { Some(active) } else { None }
}

/// Whether the dispatch loop owes `msg` a reply.
///
/// A request carries an id and wants one back; a notification does not, and
/// neither does a message that is itself a reply to something the runtime sent.
#[must_use]
pub fn should_respond_to_message(msg: &Message) -> bool {
    !msg.is_response() && msg.id.is_some()
}

/// Why a session mode selection could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionModeError {
    /// The supplied value cannot identify a mode.
    #[error("Invalid modeId")]
    InvalidId,
    /// The registry has no policy for this mode.
    #[error("Unknown mode")]
    UnknownMode(ModeId),
    /// No registered mode enforces the startup permission policy.
    #[error("No registered mode matches startup permission {0:?}")]
    UnrepresentedPermission(PermissionMode),
}

#[derive(Debug, Clone)]
pub(crate) struct SessionModeSelection {
    pub(crate) id: ModeId,
    pub(crate) permission: PermissionMode,
}

impl SessionModeSelection {
    fn resolve(registry: &Modes, id: &str) -> Result<Self, SessionModeError> {
        let id = ModeId::new(id).map_err(|_| SessionModeError::InvalidId)?;
        let mode = registry.lookup(&id).ok_or(SessionModeError::UnknownMode(id))?;
        Ok(Self {
            id: mode.id().clone(),
            permission: mode.permission_mode(),
        })
    }

    /// Startup permission is authoritative, including its existing fallback when
    /// no preference is configured. Prefer a matching registry default, then the
    /// first registered match. Refuse an unrepresented policy rather than change
    /// authority or report an identifier whose policy is not enforced.
    pub(crate) fn initial(registry: &Modes, permission: PermissionMode) -> Result<Self, SessionModeError> {
        let mode = registry
            .initial_mode(permission)
            .map_err(|error| SessionModeError::UnrepresentedPermission(error.0))?;
        Ok(Self {
            id: mode.id().clone(),
            permission: mode.permission_mode(),
        })
    }

    pub(crate) fn apply(self, session: &ActiveSessionState) {
        let mut settings = session.settings_mut();
        settings.mode = self.id;
        settings.permission_mode = self.permission;
    }
}

pub(crate) fn initial_session_mode<Transport>(
    state: &ServerState<Transport>,
) -> Result<SessionModeSelection, SessionModeError> {
    SessionModeSelection::initial(&state.cfg.mode_registry, state.connection.borrow().permission_mode)
}

/// Selects a registered mode for this session only.
///
/// Preference storage belongs to the host. Selection does not write profile
/// settings or change the policy captured by an active turn.
///
/// # Errors
///
/// Invalid or unregistered identifiers leave all session settings untouched.
pub fn apply_session_mode(registry: &Modes, session: &ActiveSessionState, id: &str) -> Result<(), SessionModeError> {
    SessionModeSelection::resolve(registry, id)?.apply(session);
    Ok(())
}

/// Where the profile lives, for a host that has one.
///
/// The session directory's store hands neither its home path nor its handle
/// back once opened, so the connection keeps both.
pub struct ProfileHome {
    /// The profile directory, opened.
    pub store: PrivateStore,
    /// The same directory, as a path the session directory is placed under.
    pub path: PathBuf,
    /// The user home used for tool paths, independently of profile storage.
    pub actual_home: Option<PathBuf>,
}

impl ProfileHome {
    /// The explicitly composed storage profile, preserving default embedded roots.
    #[must_use]
    pub fn profile(&self) -> trogonai_harness_types::Profile {
        self.store
            .profile()
            .cloned()
            .unwrap_or_else(|| trogonai_harness_types::Profile::in_home(&self.path))
    }
}

/// Language servers one session opened, and how long a step waits for them.
#[derive(Clone)]
pub struct OpenedLanguage {
    /// The servers.
    pub services: Arc<dyn trogonai_harness_host::LanguageServices>,
    /// How long a step waits for diagnostics.
    pub deadline: std::time::Duration,
}

impl std::fmt::Debug for OpenedLanguage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenedLanguage")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

/// Builds the automatic reviewer for a provider, given the registry that
/// defines it and the credential that reaches it.
pub type ReviewerBuilder = Rc<
    dyn Fn(
        ProviderId,
        &trogonai_harness_config::Registry,
        Option<&SelectedCredential>,
    ) -> Option<Arc<dyn trogonai_harness_permissions::AutomaticReviewer>>,
>;

/// Opens language servers for a session whose workspace has these roots, or
/// answers `None` when none are configured for this host.
pub type LanguageOpener = Rc<dyn Fn(&[std::path::PathBuf]) -> Option<OpenedLanguage>>;

/// Finds the checker that judges task contracts for a workspace root.
pub type ContractCheckerOpener =
    Rc<dyn Fn(std::path::PathBuf) -> Option<std::sync::Arc<dyn trogonai_harness_host::ContractChecker>>>;

/// What the connection borrows from the host it runs on.
pub struct ServerHost {
    /// What every timestamp the connection writes is read from.
    pub clock: Arc<dyn Clock>,
    /// What a wait for a session lock is spent on.
    pub timer: Arc<dyn Timer>,
    /// Where the names sessions are written under come from.
    pub entropy: Arc<dyn Entropy>,
    /// The files the connection's own state is filed into.
    pub files: Arc<dyn FileSystem>,
    /// The process environment, for what a command is started with.
    pub environment: Arc<dyn Environment>,
    /// How the connection's own lock waits are interrupted.
    pub cancel: CancelToken,
    /// Where the connection's trace goes.
    pub tracer: Arc<Tracer>,
    /// The profile, when the host has one; the web core has none.
    pub home: Option<ProfileHome>,
    /// Who answers a web search.
    pub search: Arc<dyn SearchProvider>,
    /// How the session log is written.
    pub log_options: Options,
    /// What a tool call runs against: the filesystem, process spawning, and
    /// the rest of the platform capabilities a [`ToolContext`](trogonai_harness_contracts::tool::ToolContext)
    /// carries. Assembled once, alongside everything else above; a call
    /// borrows a fresh [`ToolContext`](trogonai_harness_contracts::tool::ToolContext) but never a fresh host.
    pub platform: Host,
    /// Admission and process authority for every `shell` call a session on this connection
    /// makes, captured or TTY.
    pub managed_executions: Arc<trogonai_harness_tooling::managed_execution::Runtime>,
    /// The login shell `shell` starts a `tty: true` run under, when this
    /// host has one configured. Resolved once at connection start, matching
    /// headless ask's and the TUI's own `command_shell` resolution.
    pub login_shell: Option<std::path::PathBuf>,
    /// Where answers are recorded for a sign-in whose provider reports no
    /// usage of its own, when the host keeps such a record.
    pub usage_ledger: Option<Arc<dyn trogonai_harness_usage::local::Ledger>>,
    /// Opens a session's language servers, when the host has any configured.
    /// Each session gets its own, because each session may have its own workspace.
    pub language: Option<LanguageOpener>,
    /// Judges the task contracts sessions are held to, when this host can run
    /// the contract-checker component. Without one, a contract is refused.
    pub contract_checker: Option<ContractCheckerOpener>,
    /// Where each turn's spans are reported, when the application installed
    /// an exporter. Without one, turns report nothing.
    pub telemetry: Option<Arc<dyn trogonai_harness_telemetry::TelemetrySink>>,
}

impl ServerHost {
    /// The session directory's view of this host.
    #[must_use]
    pub fn session_host(&self) -> SessionHost<'_> {
        SessionHost {
            clock: &self.clock,
            timer: self.timer.as_ref(),
            entropy: self.entropy.as_ref(),
            cancel: &self.cancel,
            tracer: &self.tracer,
        }
    }

    /// The platform a tool call runs against.
    ///
    /// Cheap to call: every field behind [`Host`] is an `Arc`, a `Copy` value,
    /// or a `String`/`PathBuf`, so cloning it is cloning handles, not state.
    #[must_use]
    pub fn tool_host(&self) -> Host {
        self.platform.clone()
    }

    pub(crate) fn tool_path_resolver(&self) -> trogonai_harness_workspace::PathResolver {
        let mut resolver = trogonai_harness_workspace::PathResolver::new(Arc::clone(&self.files));
        if let Some(home) = self.home.as_ref().and_then(|home| home.actual_home.as_ref()) {
            resolver = resolver.with_home(home.clone());
        }
        resolver
    }
}

/// The connection's writer, shared with the turn in flight.
///
/// Locked for one frame at a time: a write never awaits, so the guard
/// never outlives the statement that took it.
#[derive(Clone)]
pub struct SharedWriter(Arc<Mutex<Writer<Box<dyn FrameSink>>>>);

mod constants;
mod responses;
use crate::checkpoint_context::{CheckpointContext, CheckpointModel, CheckpointProducer, ToolSchemaDigest};
use constants::{APP_VERSION, WRITER_LOCK_POISONED};
use trogonai_harness_types::service_tier::PremiumLatencyCapability;

impl SharedWriter {
    /// A writer sending every frame to `sink`.
    #[must_use]
    pub fn new(sink: Box<dyn FrameSink>) -> Self {
        Self(Arc::new(Mutex::new(Writer::new(sink))))
    }

    /// Takes the writer for one frame.
    ///
    /// # Panics
    ///
    /// Panics when the lock is poisoned or a frame is already being written.
    #[expect(
        clippy::expect_used,
        reason = "a poisoned lock means another thread already panicked mid-update"
    )]
    pub fn lock(&self) -> MutexGuard<'_, Writer<Box<dyn FrameSink>>> {
        self.0.lock().expect(WRITER_LOCK_POISONED)
    }
}

impl std::fmt::Debug for SharedWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedWriter").finish_non_exhaustive()
    }
}

/// The `session/prompt` in flight.
pub struct ActivePrompt {
    /// The request the turn answers when it ends.
    pub id: Option<RequestId>,
    /// The turn itself, run to its end by whoever holds it.
    pub future: Pin<Box<dyn Future<Output = TerminalOutcome>>>,
    /// How far the turn's prompt has got, which decides how its end is
    /// reported.
    pub lifecycle: crate::prompt_lifecycle::PromptLifecycle,
    /// The operation the prompt named, which a retry of it names too.
    pub operation: Option<OperationId>,
}

/// What `initialize` resolved and the runtimes the connection keeps, shared
/// between the dispatch loop and the turn in flight.
pub struct Connection {
    /// Whether `initialize` has been answered.
    pub initialized: bool,
    /// The protocol revision `initialize` settled on for this connection.
    pub protocol_version: ProtocolVersion,
    /// Whether the client reads files for the agent.
    pub client_fs_read: bool,
    /// Whether the client writes files for the agent.
    pub client_fs_write: bool,
    /// Whether the client runs terminals for the agent.
    pub client_terminal: bool,
    /// Whether the client shows ACP v1 Session Notices.
    pub client_notices: bool,
    /// What the client can ask a person.
    pub client_elicitation: Capabilities,
    /// The workspace `initialize` resolved, once it has.
    pub workspace_root: Option<WorkspaceRoot>,
    /// What the workspace lets the agent reach.
    pub workspace_access: WorkspaceAccess,
    /// The credential the gateway is called with, once resolved.
    pub api_key: Option<Credential>,
    /// Where that credential came from.
    pub credential_source: Option<CredentialSource>,
    /// The moment after which the credential has to be refreshed.
    pub credential_refresh_after_ms: Option<i64>,
    /// The account a subscription credential speaks for, when it named one.
    pub account_id: Option<String>,
    /// The team the credential bills to, when it does.
    pub gateway_team: Option<String>,
    /// The cell a connection's `GatewayProvider` asks for a credential on
    /// every request. `handle_initialize` writes the resolved credential
    /// here so the very next gateway call carries it, without reconstructing
    /// the provider around it.
    pub resolved_credential: ResolvedCredential,
    /// The provider route this connection runs on.
    pub provider: ProviderId,
    /// Validated configured routes retained from initialize for every session.
    pub configured_providers: trogonai_harness_config::Registry,
    /// What configured providers have said about models their definitions do
    /// not describe, so each is asked once for the life of the connection.
    pub model_descriptions: trogonai_harness_agent::configured_route::ModelDescriptions,
    /// The model a new session opens with.
    pub selected_model: Option<ModelId>,
    /// The model the configuration named, before any override.
    pub configured_model: Option<ModelId>,
    /// Whether the process itself overrode the model.
    pub process_model_override: bool,
    /// How tool use is confirmed until a session says otherwise.
    pub permission_mode: PermissionMode,
    /// The rules a session starts with.
    pub permission_rules: PermissionRuleSet,
    /// Gateway reviewer resolved from this connection's profile and credential.
    pub permission_reviewer: Option<Arc<dyn trogonai_harness_permissions::AutomaticReviewer>>,
    /// Builds the automatic reviewer for a provider and the credential that
    /// reaches it.
    ///
    /// Kept so the reviewer can be built again when the session moves to
    /// another provider: a review must travel the route the session's turns
    /// travel, under that route's credential.
    pub reviewer_builder: Option<ReviewerBuilder>,
    /// The model the settings save for each provider, so a session switched
    /// to a provider takes the model chosen for it there.
    pub saved_models: trogonai_harness_config::ModelPreferences,
    /// How many steps a turn may take.
    pub agent_step_limit: MaxAgentSteps,
    /// The cap on one turn of a child session, beside the connection's own.
    pub subagent_step_limit: MaxAgentSteps,
    /// How many tokens the replies of one turn may use.
    pub turn_tokens: trogonai_harness_config::MaxTurnTokens,
    /// How many children of one root session may run a turn at once.
    pub running_subagent_limit: trogonai_harness_config::MaxRunningSubagents,
    /// How many tokens one session may spend across all its turns.
    pub session_tokens: trogonai_harness_config::MaxSessionTokens,
    /// Whether a child may ask for a git worktree of its own.
    pub subagent_worktrees: bool,
    /// Whether the agent keeps notes for its later sessions in the project.
    pub project_notes: bool,
    /// Whether the agent searches the transcripts of the project's earlier sessions.
    pub session_history: bool,
    /// Whether the notes are checked against earlier sessions before a new session's first turn.
    pub notes_review: bool,
    /// Whether an idle session keeps an Anthropic provider's five-minute
    /// prompt cache warm.
    pub prompt_cache_keepalive: bool,
    /// How much of a tool's result the model is shown.
    pub max_tool_result_bytes: OutputLimit,
    /// How much context the model is given.
    pub context_limits: Limits,
    /// Whether turns run in fast mode.
    pub fast_mode: bool,
    /// Durable premium preference and process-only override.
    pub service_tier: trogonai_harness_types::service_tier::ServiceTierSelection,
    /// Which gateway providers may serve this connection's turns.
    pub provider_routing: trogonai_harness_types::ProviderRouting,
    /// How hard the model reasons.
    pub effort: ReasoningEffort,
    /// What the model's first call may choose.
    pub first_call_tool_choice: ToolChoice,
    /// Whether project context is gathered at all.
    pub context_enabled: bool,
    /// The skills loaded for the workspace.
    pub skills: SkillRuntime,
    /// The project context last gathered.
    pub context_snapshot: GatheredContextSnapshot,
    /// The worker a turn runs its tools through.
    pub worker: WorkerRuntime,
    /// The store the subagent host files children into, while one is enabled.
    pub subagent_store: Option<SessionStore>,
    /// Embedder issuance for authorized subagent sessions.
    pub subagent_backend_factory: Option<Rc<dyn crate::subagent_backend::SubagentBackendFactory>>,
    /// What the catalog said about models asked about so far.
    pub capability_resolver: CatalogCapabilities,
    /// Pages fetched for the model this connection.
    pub web_fetch_runtime: WebFetchCache,
    /// Searches run for the model this connection.
    pub web_search_runtime: WebSearchRuntime,
    /// The lifecycle hooks a turn observes.
    pub lifecycle_view: HookRuntimeView,
    /// Host tools the client advertised under libtrogonai capabilities, when any.
    pub host_tools_manifest: Option<serde_json::Value>,
    pub(crate) hosted: Option<Arc<crate::hosted::HostedTurn>>,
    /// Instructions the client sent beside those tools.
    pub host_instructions: String,
    /// Whether the first prompt may spawn model-written session titles.
    pub session_titles: bool,
}

impl Connection {
    /// What is known about `model` on `provider`, going only by what has
    /// already been fetched.
    ///
    /// A configured provider answers from its own definition, including any
    /// description the provider gave of a model the settings do not mention.
    /// Every other route answers from the gateway catalog. Options offered
    /// to a client and the limits a turn runs under read the same answer.
    #[must_use]
    pub fn available_capabilities(
        &self,
        provider: ProviderId,
        model: &ModelId,
    ) -> trogonai_harness_gateway::capabilities::Capabilities {
        match trogonai_harness_agent::configured_route::bundle(provider, &self.configured_providers) {
            Some(bundle) => bundle.lookup_capabilities(model.as_str()),
            None => self.capability_resolver.available(model),
        }
    }

    fn new(host: &ServerHost) -> Self {
        Self {
            service_tier: trogonai_harness_types::service_tier::ServiceTierSelection::default(),
            initialized: false,
            // Nothing is negotiated before `initialize`, so a frame that
            // arrives first is read the way it always has been.
            protocol_version: ProtocolVersion::V1,
            client_fs_read: false,
            client_fs_write: false,
            client_terminal: false,
            client_notices: false,
            client_elicitation: Capabilities::default(),
            workspace_root: None,
            workspace_access: WorkspaceAccess::empty(false),
            api_key: None,
            credential_source: None,
            credential_refresh_after_ms: None,
            account_id: None,
            gateway_team: None,
            resolved_credential: ResolvedCredential::unresolved(),
            provider: ProviderId::Gateway,
            configured_providers: trogonai_harness_config::Registry::default(),
            model_descriptions: Default::default(),
            selected_model: None,
            configured_model: None,
            process_model_override: false,
            permission_mode: PermissionMode::Ask,
            permission_rules: PermissionRuleSet::new(Vec::new()),
            permission_reviewer: None,
            reviewer_builder: None,
            saved_models: trogonai_harness_config::ModelPreferences::new(),
            agent_step_limit: MaxAgentSteps::Unbounded,
            subagent_step_limit: trogonai_harness_config::DEFAULT_SUBAGENT_STEPS,
            turn_tokens: trogonai_harness_config::MaxTurnTokens::Unbounded,
            running_subagent_limit: trogonai_harness_config::DEFAULT_RUNNING_SUBAGENTS,
            session_tokens: trogonai_harness_config::MaxSessionTokens::Unbounded,
            subagent_worktrees: true,
            project_notes: false,
            session_history: false,
            notes_review: false,
            prompt_cache_keepalive: false,
            max_tool_result_bytes: OutputLimit::DEFAULT,
            context_limits: Limits::default(),
            fast_mode: false,
            provider_routing: trogonai_harness_types::ProviderRouting::gateway_default(),
            effort: ReasoningEffort::Auto,
            first_call_tool_choice: ToolChoice::Auto,
            context_enabled: true,
            skills: SkillRuntime::new(),
            context_snapshot: GatheredContextSnapshot::default(),
            worker: WorkerRuntime::new(),
            subagent_store: None,
            subagent_backend_factory: None,
            capability_resolver: CatalogCapabilities::new(),
            web_fetch_runtime: WebFetchCache::new(host.clock.clone(), CacheLimits::default()),
            web_search_runtime: WebSearchRuntime::new(host.search.clone(), host.tracer.clone()),
            lifecycle_view: HookRuntime::new(host.tracer.clone()).freeze(),
            host_tools_manifest: None,
            hosted: None,
            host_instructions: String::new(),
            session_titles: true,
        }
    }
}

/// Everything one connection carries between frames.
pub struct ServerState<Transport> {
    /// Host-owned MCP access for component sessions.
    pub mcp_broker: Option<Arc<dyn crate::mcp_broker::AcpMcpBroker>>,
    /// Executes subagent tool calls for parent turns on this connection.
    pub subagent_provider: Arc<crate::prompt::subagent_provider::AcpSubagentProvider>,
    /// What the process was launched with.
    pub cfg: Rc<LaunchConfig<Transport>>,
    /// Where every frame to the client goes.
    pub writer: SharedWriter,
    /// What the connection borrows from the host.
    pub host: Rc<ServerHost>,
    /// What `initialize` resolved and the runtimes the connection keeps.
    pub connection: Rc<RefCell<Connection>>,
    /// The session that is open.
    pub active_session: Option<ActiveSessionState>,
    /// The turn in flight.
    pub active_prompt: Option<ActivePrompt>,
    /// Version 2 prompts that arrived while a turn was running, oldest first.
    ///
    /// Version 2 forbids refusing a prompt only because work is active, so
    /// each one waits here, unanswered, until the turn before it has ended,
    /// and is answered when its own message is accepted.
    pub held_prompts: VecDeque<Message>,
    /// Requests sent to the client and not yet answered.
    pub outbound: Arc<OutboundRequests>,
    /// Legacy URL interactions the client has not completed.
    pub legacy_urls: Rc<PendingLegacyUrls>,
    /// When true, `initialize` may read libtrogonai host tools and instructions.
    /// Set with [`ServerState::with_libtrogonai_capabilities`].
    allow_libtrogonai_capabilities: bool,
    pub(crate) hosted_route: Option<crate::hosted::HostedConnection>,
    /// Optional consumer of the same observations projected onto ACP.
    pub observation: Option<Rc<dyn trogonai_harness_output::session_event::SessionObserver>>,
    /// Which `_libtrogonai/hook` notifications the active session's host asked for.
    pub hooks: crate::hooks::HookSubscription,
    /// The contract the session request in flight named, until a session takes it.
    pub staged_contract: Option<trogonai_harness_types::contract::TaskContract>,
    /// The prompt hooks a pending `session/new`, `session/load` or
    /// `session/resume` asked for, installed only if it succeeds.
    pub staged_prompt_hooks: Option<crate::prompt_hooks::PromptHookConfig>,
}

impl<Transport> ServerState<Transport> {
    /// A connection that has not yet been initialized, writing to `sink`.
    #[must_use]
    pub fn new(cfg: LaunchConfig<Transport>, sink: Box<dyn FrameSink>, host: ServerHost) -> Self {
        Self::new_with_resolved_credential(cfg, sink, host, ResolvedCredential::unresolved())
    }

    /// A connection sharing `resolved_credential` with whatever built `cfg`'s
    /// `GatewayProvider` around a clone of the same cell, so a credential
    /// `handle_initialize` writes here reaches that provider's very next
    /// request.
    #[must_use]
    pub fn new_with_resolved_credential(
        cfg: LaunchConfig<Transport>,
        sink: Box<dyn FrameSink>,
        host: ServerHost,
        resolved_credential: ResolvedCredential,
    ) -> Self {
        let mut connection = Connection::new(&host);
        connection.resolved_credential = resolved_credential;
        let legacy_urls = Rc::new(PendingLegacyUrls::new(Arc::clone(&host.clock)));
        Self {
            mcp_broker: None,
            subagent_provider: crate::prompt::subagent_provider::AcpSubagentProvider::new(),
            cfg: Rc::new(cfg),
            writer: SharedWriter::new(sink),
            host: Rc::new(host),
            connection: Rc::new(RefCell::new(connection)),
            active_session: None,
            active_prompt: None,
            held_prompts: VecDeque::new(),
            outbound: Arc::new(OutboundRequests::new()),
            legacy_urls,
            allow_libtrogonai_capabilities: false,
            hosted_route: None,
            observation: None,
            hooks: crate::hooks::HookSubscription::default(),
            staged_contract: None,
            staged_prompt_hooks: None,
        }
    }

    /// Whether `initialize` has been answered.
    #[must_use]
    pub fn initialized(&self) -> bool {
        self.connection.borrow().initialized
    }

    /// Installs the host-owned MCP product boundary for component sessions.
    #[must_use]
    pub fn with_mcp_broker(mut self, broker: Arc<dyn crate::mcp_broker::AcpMcpBroker>) -> Self {
        self.mcp_broker = Some(broker);
        self
    }

    /// Lets `initialize` read the host tools and instructions a client
    /// declares under `libtrogonai`.
    ///
    /// Off by default because those tools replace the native set and the
    /// instructions join the system prompt, so the embedder decides whether
    /// its ACP peer may define either. A peer that spawned this agent over
    /// standard I/O already drives every prompt and approval and gains
    /// nothing from it, so the standard I/O entries turn it on.
    #[must_use]
    pub fn with_libtrogonai_capabilities(mut self) -> Self {
        self.allow_libtrogonai_capabilities = true;
        self
    }

    /// The id of the connection's active session, when it has one.
    #[must_use]
    pub fn active_session_id(&self) -> Option<&str> {
        self.active_session.as_ref().map(|session| session.session_id.as_str())
    }

    /// What a turn is handed of this connection: `None` without a session
    /// to run it in.
    #[must_use]
    pub fn prompt_handles(&self) -> Option<PromptHandles<Transport>> {
        let session = self.active_session.clone()?;
        let connection = self.connection.borrow();
        Some(PromptHandles {
            mcp_broker: self.mcp_broker.clone(),
            cfg: Rc::clone(&self.cfg),
            host: Rc::clone(&self.host),
            writer: self.writer.clone(),
            outbound: Arc::clone(&self.outbound),
            legacy_urls: Rc::clone(&self.legacy_urls),
            connection: Rc::clone(&self.connection),
            workspace_root: connection.workspace_root.clone(),
            workspace_access: connection.workspace_access.clone(),
            context_limits: connection.context_limits,
            session,
            subagent_provider: Arc::clone(&self.subagent_provider),
            observation: self.hooks.observer(&self.writer, self.observation.clone()),
            hooks: self.hooks.publisher(&self.writer),
            lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        })
    }

    /// `handleCancel`: interrupts the turn and releases everything parked on
    /// the client.
    ///
    /// On version 2 the client is told as well: each question still waiting
    /// on it is cancelled with `$/cancel_request`, and every prompt held
    /// behind the turn is answered `-32800`, since none of them will now be
    /// accepted.
    pub fn handle_cancel(&mut self) {
        if self.connection.borrow().protocol_version == ProtocolVersion::V2 {
            for id in self.outbound.pending_ids() {
                self.publish_request_cancellation(id);
            }
            self.answer_held_prompts_cancelled();
        }
        if let Some(session) = &self.active_session {
            trace_log!(
                self.host.tracer,
                "interrupt",
                "cancel_requested source=acp active_tool_known=false"
            );
            session.cancel_token.cancel();
        }
        self.outbound.cancel_all();
        self.legacy_urls.clear();
    }

    /// Answers every held prompt as cancelled.
    fn answer_held_prompts_cancelled(&mut self) {
        for held in std::mem::take(&mut self.held_prompts) {
            self.answer_cancelled(&held);
        }
    }

    /// Answers `msg` as a request cancelled before it was carried out.
    fn answer_cancelled(&self, msg: &Message) {
        let error = RpcError::new(error_code::REQUEST_CANCELLED, "Request cancelled");
        if let Err(failure) = self.writer.lock().write_error(msg.id.as_ref(), &error) {
            trace_log!(
                self.host.tracer,
                "acp",
                "held prompt cancellation not delivered err={failure}"
            );
        }
    }

    /// `$/cancel_request`: interrupts the in-flight prompt when the client
    /// names its request id, or drops a held one it names, answering it
    /// `-32800`.
    pub fn handle_request_cancellation(&mut self, params: Option<&serde_json::Value>) {
        let Some(requested) = cancelled_request_id(params).and_then(request_id_from_value) else {
            return;
        };
        let position = self
            .held_prompts
            .iter()
            .position(|held| held.id.as_ref().is_some_and(|id| request_ids_equal(id, &requested)));
        if let Some(held) = position.and_then(|position| self.held_prompts.remove(position)) {
            self.answer_cancelled(&held);
            return;
        }
        let Some(active) = &self.active_prompt else {
            return;
        };
        let Some(active_id) = &active.id else {
            return;
        };
        if !request_ids_equal(active_id, &requested) {
            return;
        }
        self.handle_cancel();
    }

    /// Publishes `$/cancel_request` for an outbound ask the server is dropping.
    pub fn publish_request_cancellation(&self, id: u64) {
        let params = responses::cancel_request(id);
        if let Err(error) = self.writer.lock().write_notification("$/cancel_request", &params) {
            trace_log!(
                self.host.tracer,
                "acp",
                "request cancellation publication failed id={id} err={error}"
            );
        }
    }

    /// `cancelAndReapActivePrompt`: interrupts the turn, runs it to the end it
    /// reaches, and answers its request.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the answer could not be delivered.
    pub async fn cancel_and_reap_active_prompt(&mut self) -> Result<(), String> {
        self.handle_cancel();
        self.reap_active_prompt().await
    }

    /// `reapActivePrompt(wait = true)`: runs the turn in flight to its end and
    /// answers its request.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the answer could not be delivered.
    pub async fn reap_active_prompt(&mut self) -> Result<(), String> {
        let Some(prompt) = self.active_prompt.take() else {
            return Ok(());
        };
        let outcome = prompt.future.await;
        self.publish_prompt_outcome(prompt.id.as_ref(), &outcome, &prompt.lifecycle)
    }

    /// `reapActivePrompt(wait = false)`: publishes the turn in flight only if
    /// it has already run to its end, without waiting for it.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when a now-finished turn's answer could not
    /// be delivered.
    pub fn reap_active_prompt_if_ready(&mut self) -> Result<(), String> {
        let waker = futures_util::task::noop_waker_ref();
        let mut cx = std::task::Context::from_waker(waker);
        let Some(mut prompt) = self.active_prompt.take() else {
            return Ok(());
        };
        let std::task::Poll::Ready(outcome) = prompt.future.as_mut().poll(&mut cx) else {
            self.active_prompt = Some(prompt);
            return Ok(());
        };
        self.publish_prompt_outcome(prompt.id.as_ref(), &outcome, &prompt.lifecycle)
    }

    /// `publishPromptOutcome`: answers a `session/prompt` with how it ended,
    /// or, for a prompt `lifecycle` says was already answered when its
    /// message was accepted, reports the end as the turn's idle state.
    ///
    /// # Errors
    ///
    /// Returns what the sink said when the answer could not be delivered.
    pub fn publish_prompt_outcome(
        &mut self,
        id: Option<&RequestId>,
        outcome: &TerminalOutcome,
        lifecycle: &crate::prompt_lifecycle::PromptLifecycle,
    ) -> Result<(), String> {
        let connection = self.connection.borrow();
        let metadata = connection.hosted.as_ref().and_then(|hosted| {
            hosted
                .terminal_metadata
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
        });
        lifecycle
            .answer(connection.protocol_version, outcome)
            .publish_with_hosted(&self.writer, id, metadata)
    }

    /// `releaseActiveSession`: lets the session go for another to open.
    pub async fn release_active_session(&mut self) {
        self.legacy_urls.clear();
        if self.active_session.is_none() {
            return;
        }
        self.disable_subagent_host();
        self.destroy_active_session().await;
    }

    /// `closeActiveSession`: settles the cache keepalive and ends the session.
    pub async fn close_active_session(&mut self) {
        if self.active_session.is_none() {
            return;
        }
        self.disable_subagent_host();
        if let Some(active) = self.active_session.clone() {
            crate::prompt::cache_keepalive::settle(&active, &self.host).await;
        }
        self.destroy_active_session().await;
    }

    /// `disableSubagentHost`: stops filing children for the session.
    pub fn disable_subagent_host(&mut self) {
        self.connection.borrow_mut().subagent_store = None;
    }

    /// `ServerState.deinit`'s behavior: finishes the turn in flight and
    /// closes the session before the connection's state is dropped.
    ///
    /// The connection's managed executions are stopped alongside that turn
    /// rather than after it, so a turn parked on a command it started cannot
    /// hold the server open once its client has gone. A TTY run's owning
    /// process ends once the process this connection runs in exits, the same
    /// way `trogonai-agent ask` and the TUI end theirs.
    ///
    /// The turn is cancelled first: its client is gone, so nothing is left to
    /// wait for its answer, and a tool still running is given the cancel
    /// deadline to stop rather than as long as it likes.
    ///
    /// A turn whose prompt named an operation is not: losing the client is
    /// not a cancel, and the client may send that operation again from
    /// another connection. The turn is dropped where it stands instead, its
    /// tools stopped, as a crash would leave it, so the retry continues it.
    pub async fn shutdown(mut self) {
        let retryable = self
            .active_prompt
            .as_ref()
            .is_some_and(|prompt| prompt.operation.is_some());
        if retryable {
            self.active_prompt = None;
        } else if let Some(session) = &self.active_session {
            session.cancel_token.cancel();
        }
        let executions = Arc::clone(&self.host.managed_executions);
        let ((), _) = futures_util::future::join(executions.shutdown(), self.reap_active_prompt()).await;
        self.close_active_session().await;
    }

    /// `destroyActiveSession`: what closing the session does beyond dropping
    /// it, which is retiring its MCP servers.
    ///
    /// Runs only once the turn has been reaped.
    async fn destroy_active_session(&mut self) {
        let Some(active) = self.active_session.take() else {
            return;
        };
        active.mcp.signal_retiring();
        let mut guard = active.mcp.lock().await;
        if let Some(mut live) = guard.take() {
            live.runtime.retire(&Waiters::new(), &self.host.tracer);
            live.runtime
                .close(
                    &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
                    trogonai_harness_mcp::streamable_http::PostSeams {
                        http: self.host.platform.http(),
                        clock: self.host.clock.as_ref(),
                        timer: self.host.timer.as_ref(),
                    },
                )
                .await;
        }
        drop(guard);
        if let Some(language) = &active.language {
            language.services.shutdown().await;
        }
    }

    /// The language servers for a session about to become active, opened
    /// against the connection's current workspace.
    ///
    /// Each session opens its own, because the next one may name another
    /// working directory; `None` when the host configures none or the
    /// connection has no workspace yet.
    pub(crate) fn open_session_language(&self) -> Option<OpenedLanguage> {
        let open = self.host.language.as_ref()?;
        let connection = self.connection.borrow();
        let root = connection.workspace_root.clone()?;
        let roots: Vec<std::path::PathBuf> = connection
            .workspace_access
            .scope(root)
            .roots()
            .iter()
            .map(|root| root.as_path().to_path_buf())
            .collect();
        drop(connection);
        open(&roots)
    }
}
/// This binary's operating system, as the permission planner names it.
#[must_use]
pub fn current_target_os() -> TargetOs {
    TargetOs::current()
}

/// Why `loadConfiguredStartupState` could not produce a [`StartupState`].
#[derive(Debug, Error)]
pub enum ConfiguredStartupStateError {
    /// The workspace root could not be turned into paths to read.
    #[error(transparent)]
    Paths(#[from] PathsError),
    /// The profile's settings store could not be opened.
    #[error(transparent)]
    Profile(#[from] StoreError),
    /// The configured credential bindings could not be loaded from the profile.
    #[error(transparent)]
    ConfiguredProviders(#[from] trogonai_harness_config::loader::LoadError),
    /// Loading the settings, directory scope or credential failed.
    #[error(transparent)]
    Startup(#[from] StartupStateError),
}

/// `loadConfiguredStartupState`: the state a fresh connection starts from,
/// as this process was launched to read it.
///
/// A launch with both `home_override` and `workspace_root_override` reads an
/// embedded home instead of the platform one, which is how a hosted embedding
/// runs the runtime without touching the calling process's own profile.
async fn load_configured_startup_state<Transport: HttpTransport>(
    state: &ServerState<Transport>,
) -> Result<StartupState, ConfiguredStartupStateError> {
    if let (Some(home), Some(workspace_root)) = (&state.cfg.home_override, &state.cfg.workspace_root_override) {
        return load_embedded_startup_state(
            Arc::clone(&state.host.files),
            home,
            workspace_root,
            state.host.environment.as_ref(),
            state.cfg.default_model.as_str(),
            state.cfg.default_agent_step_limit,
            &run_route(state),
        )
        .await
        .map_err(Into::into);
    }

    let workspace_root = state
        .cfg
        .workspace_root_override
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    let paths = ConfigPaths::discover(state.host.environment.as_ref(), &workspace_root)?;

    let Some(home) = &state.host.home else {
        return load_startup_state_without_credentials(
            &paths,
            None,
            Arc::clone(&state.host.files),
            state.host.environment.as_ref(),
            state.cfg.default_model.as_str(),
            state.cfg.default_agent_step_limit,
        )
        .await
        .map_err(Into::into);
    };

    let profile = Store::from_profile(
        home.store.handle().as_ref(),
        &home.profile(),
        OpenMode::ReadOnly,
        StoreHost::new(
            Arc::clone(&state.host.clock),
            Arc::clone(&state.host.timer),
            Arc::clone(&state.host.entropy),
        ),
    )
    .await?;

    let sessions = AuthSessionStore::new(
        home.store.clone(),
        Arc::clone(&state.host.clock),
        Arc::clone(&state.host.timer),
    );
    let oauth_transport = NoOAuthTransport;
    let configured_providers = trogonai_harness_config::loader::load_configured_providers(&profile).await?;
    let resolver = CredentialResolver::new(
        &sessions,
        state.cfg.secret_store.as_ref(),
        &oauth_transport,
        state.host.environment.as_ref(),
        state.host.clock.as_ref(),
    )
    .with_configured_providers(&configured_providers);

    load_startup_state_for_run(
        &paths,
        Some(&profile),
        Arc::clone(&state.host.files),
        state.host.environment.as_ref(),
        state.cfg.default_model.as_str(),
        state.cfg.default_agent_step_limit,
        AuthMode::Local,
        Some(&resolver),
        &run_route(state),
    )
    .await
    .map_err(Into::into)
}

fn run_route<Transport: HttpTransport>(state: &ServerState<Transport>) -> RunRoute {
    let mut route = RunRoute::saved();
    if let Some(provider) = state.cfg.provider_override {
        route = route.on_provider(provider);
    }
    if let Some(model) = state.cfg.model_override.as_ref() {
        route = route.with_model(model.clone());
    }
    route
}

/// `handleInitialize`: the first request any connection answers, resolving
/// the workspace, the credential and the model catalog before anything else
/// runs.
///
/// # Errors
///
/// Returns what the sink said when an answer could not be delivered.
pub(crate) async fn handle_initialize<Transport: HttpTransport + Clone + 'static>(
    methods: SessionMethods,
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    if state.initialized() {
        return write_error(state, msg, error_code::INVALID_REQUEST, "Already initialized");
    }

    let request = match parse_initialize_request(msg.params.as_ref(), state.allow_libtrogonai_capabilities, methods) {
        Ok(request) => request,
        Err(refusal @ InitializeRefusal::InvalidParams) => {
            if state.hosted_route.is_some()
                && let Some(params) = msg.params.as_ref()
                && let Err(reason) = crate::hosted::preflight::check(params)
            {
                return invalid_params(state, msg, reason);
            }
            return invalid_params(state, msg, refusal.to_string());
        }
        Err(InitializeRefusal::UnsupportedVersion(refusal)) => {
            return state
                .writer
                .lock()
                .write_error(msg.id.as_ref(), &RpcError::unsupported_protocol_version(refusal))
                .map_err(SessionBackendError::Write);
        }
    };

    if let Some(hosted) = &state.hosted_route {
        return hosted.route.initialize(state, msg, request, APP_VERSION);
    }
    let mut startup = match load_configured_startup_state(state).await {
        Ok(startup) => startup,
        Err(ConfiguredStartupStateError::Startup(StartupStateError::ProviderSelection(missing))) => {
            return write_error(state, msg, error_code::INVALID_REQUEST, missing.to_string());
        }
        Err(error) => return internal(state, msg, error.to_string()),
    };

    let preferences = match state.cfg.run_settings.settings() {
        Ok(preferences) => preferences,
        Err(error) => return internal(state, msg, error.to_string()),
    };
    trogonai_harness_agent::startup_state::apply_run_settings(
        &mut startup,
        &preferences,
        state.host.environment.as_ref(),
    );
    if let Some(mode) = state.cfg.permission_override {
        startup.permission_mode = mode;
    }
    if let Some(rules) = &state.cfg.permission_rules_override {
        startup.permission_rules = rules.clone();
    }
    if let Some(run) = &state.cfg.run_permission_rules {
        // An override replaces the settings' rules, so only rules that still
        // come from settings can be the refusal standing in for unreadable ones.
        let unreadable = startup.permission_rules_unreadable && state.cfg.permission_rules_override.is_none();
        startup.permission_rules =
            match startup
                .permission_rules
                .followed_by_run(run.rules(), unreadable, startup.permission_mode)
            {
                Ok(rules) => rules,
                Err(refused) => {
                    return write_error(state, msg, error_code::INVALID_REQUEST, refused.to_string());
                }
            };
    }
    if let Some(effort) = state.cfg.effort_override.clone() {
        startup.effort = effort;
    }
    if let Some(fast) = state.cfg.fast_override {
        startup.fast_mode = fast;
    }
    let identities = DirectoryIdentities::new(Arc::clone(&state.host.files));
    if let Err(error) = startup
        .apply_workspace_launch(
            &identities,
            &state.cfg.additional_directories,
            state.cfg.saved_directories_suppressed,
        )
        .await
    {
        return internal(state, msg, error.to_string());
    }

    for diagnostic in &startup.config_diagnostics {
        trace_log!(
            state.host.tracer,
            "config",
            "acp startup diagnostic layer={} cause={}",
            diagnostic.layer(),
            diagnostic.cause()
        );
    }

    let selected = if let Some(override_token) = &state.cfg.credential_override {
        Credential::new(override_token.as_str())
            .ok()
            .map(|token| SelectedCredential {
                token,
                source: CredentialSource::AiGatewayApiKey,
                account_id: None,
                team_id: None,
                team_slug: None,
                refresh_after: None,
            })
    } else {
        startup.credential.take()
    };
    if selected.is_none() && state.cfg.stream_provider.is_none() {
        let message = trogonai_harness_auth::configured_credentials::missing_credential_help(
            startup.active_provider,
            &startup.configured_providers,
        );
        return write_error(state, msg, error_code::INVALID_REQUEST, message);
    }
    let selected_for_review = selected.clone();
    let credential_source = selected.as_ref().map(|selected| selected.source);
    let credential_refresh_after_ms = selected
        .as_ref()
        .and_then(|selected| selected.refresh_after.map(UnixMillis::as_millis));
    let account_id = selected.as_ref().and_then(|selected| selected.account_id.clone());
    let api_key = selected.as_ref().map(|selected| selected.token.clone());
    let gateway_team = selected
        .as_ref()
        .and_then(|selected| selected.team_id.clone().or_else(|| selected.team_slug.clone()));
    let review_provider = trogonai_harness_agent::permission_review::AutomaticReviewProvider::bound(
        startup.active_provider,
        &startup.configured_providers,
    );
    let review_timing = trogonai_harness_permissions::auto_review::ReviewTiming::new(
        Arc::clone(&state.host.clock),
        Arc::clone(&state.host.timer),
    );
    // Only what a reviewer needs is kept, not the startup state around it.
    let reviewer_builder: Option<ReviewerBuilder> = state.cfg.stream_provider.is_none().then(|| {
        let transport = state.cfg.gateway_provider.transport().clone();
        let endpoint = state.cfg.gateway_provider.endpoint().clone();
        let backend = startup.review_backend.clone();
        let tracer = Arc::clone(&state.host.tracer);
        let timing = review_timing.clone();
        Rc::new(
            move |provider: ProviderId,
                  registry: &trogonai_harness_config::Registry,
                  credential: Option<&SelectedCredential>| {
                trogonai_harness_agent::permission_review::automatic_reviewer_for(
                    trogonai_harness_agent::permission_review::AutomaticReviewProvider::bound(provider, registry),
                    credential,
                    transport.clone(),
                    &endpoint,
                    &backend,
                    Arc::clone(&tracer),
                    timing.clone(),
                )
                .map(Arc::from)
            },
        ) as ReviewerBuilder
    });
    // An embedder's provider serves every turn, so it serves the reviews too.
    let permission_reviewer: Option<Arc<dyn trogonai_harness_permissions::AutomaticReviewer>> =
        match state.cfg.stream_provider.as_ref() {
            Some(serving) => trogonai_harness_agent::permission_review::reviewer_through(
                review_provider,
                Arc::clone(serving),
                &startup.review_backend,
                Arc::clone(&state.host.tracer),
                review_timing,
            )
            .map(|reviewer| Arc::new(reviewer) as Arc<_>),
            None => trogonai_harness_agent::permission_review::automatic_reviewer_for(
                review_provider,
                selected_for_review.as_ref(),
                state.cfg.gateway_provider.transport().clone(),
                state.cfg.gateway_provider.endpoint(),
                &startup.review_backend,
                Arc::clone(&state.host.tracer),
                review_timing,
            )
            .map(Arc::from),
        };

    let (selected_model, process_model_override) = if let Some(model_override) = &state.cfg.model_override {
        (model_override.clone(), true)
    } else {
        let Ok(model) = ModelId::new(startup.selected_model.as_str()) else {
            return internal(state, msg, "Failed to load startup state");
        };
        (model, startup.model_source == ConfigSource::ProcessOverride)
    };
    let Ok(configured_model) = ModelId::new(startup.configured_model.as_str()) else {
        return internal(state, msg, "Failed to load startup state");
    };

    state
        .cfg
        .skill_symlink_authorities()
        .replace(startup.skill_symlink_authorities.clone());
    let loaded_skills = load_skills(
        state.host.environment.as_ref(),
        SkillHost::new(state.host.files.as_ref(), state.host.platform.directories()),
        startup.workspace_root.as_path(),
        &ROOT_POLICY,
        &startup.skill_symlink_authorities,
    )
    .await;
    trace_diagnostics(&state.host.tracer, "acp_startup", &loaded_skills.diagnostics);
    state.connection.borrow_mut().skills.replace_loaded(
        Some(loaded_skills.dir),
        loaded_skills.skills,
        loaded_skills.diagnostics,
    );

    if startup.active_provider == ProviderId::Gateway
        && let Some(api_key) = api_key.as_ref()
    {
        let catalog_request = CatalogRequest {
            access: catalog_access_for_credential(credential_source, api_key, gateway_team.as_deref()),
            endpoint: state.cfg.gateway_models_path.as_str(),
            view: CatalogView::Full,
        };
        let mut capability_resolver = std::mem::take(&mut state.connection.borrow_mut().capability_resolver);
        let lookup = capability_resolver
            .lookup(
                &CatalogLoader::new(&state.cfg.gateway_provider),
                &catalog_request,
                state.host.clock.as_ref(),
                &selected_model,
            )
            .await;
        state.connection.borrow_mut().capability_resolver = capability_resolver;
        if let Err(error) = lookup {
            return internal(state, msg, error.to_string());
        }
    }

    {
        let mut connection = state.connection.borrow_mut();
        connection.workspace_root = Some(startup.workspace_root);
        connection.workspace_access = startup.workspace_access;
        connection.provider = startup.active_provider;
        connection.configured_providers = startup.configured_providers;
        if let Some(api_key) = api_key.as_ref() {
            connection
                .resolved_credential
                .resolve(api_key.clone(), gateway_team.clone());
        } else {
            connection.resolved_credential.resolve_host_managed();
        }
        connection.api_key = api_key;
        connection.credential_source = credential_source;
        connection.credential_refresh_after_ms = credential_refresh_after_ms;
        connection.account_id = account_id;
        connection.gateway_team = gateway_team;
        connection.selected_model = Some(selected_model);
        connection.configured_model = Some(configured_model);
        connection.process_model_override = process_model_override;
        connection.permission_mode = startup.permission_mode;
        connection.permission_rules = startup.permission_rules;
        connection.permission_reviewer = permission_reviewer;
        connection.reviewer_builder = reviewer_builder;
        connection.saved_models = startup.saved_models.clone();
        connection.agent_step_limit = startup.agent_step_limit;
        connection.subagent_step_limit = startup.subagent_step_limit;
        connection.turn_tokens = startup.turn_tokens;
        connection.running_subagent_limit = startup.running_subagent_limit;
        connection.session_tokens = startup.session_tokens;
        connection.subagent_worktrees = startup.subagent_worktrees;
        connection.project_notes = startup.project_notes;
        connection.session_history = startup.session_history;
        connection.notes_review = startup.notes_review;
        connection.prompt_cache_keepalive = startup.prompt_cache_keepalive;
        connection.max_tool_result_bytes = startup.max_tool_result_bytes;
        connection.context_limits = startup.context_limits;
        connection
            .context_limits
            .apply_command_line(&state.cfg.context_limit_overrides);
        connection.fast_mode = startup.fast_mode;
        connection.service_tier = startup.service_tier;
        connection.service_tier.process_override = state
            .cfg
            .service_tier_override
            .or(connection.service_tier.process_override);
        connection.provider_routing = startup.provider_routing.clone();
        connection.effort = startup.effort;
        connection.first_call_tool_choice = startup.first_call_tool_choice;
        connection.context_enabled = startup.context_enabled;
        connection.session_titles = startup.session_titles;
        connection.protocol_version = request.protocol_version;
        connection.client_fs_read = request.client_fs_read;
        connection.client_fs_write = request.client_fs_write;
        connection.client_terminal = request.client_terminal;
        connection.client_notices = request.client_notices;
        connection.client_elicitation = request.client_elicitation;
        connection.host_tools_manifest = request.host_tools_manifest;
        connection.host_instructions = request.host_instructions;
        connection.initialized = true;
    }

    let response: serde_json::Value = serde_json::from_str(&initialize_response(
        request.protocol_version,
        APP_VERSION,
        true,
        methods,
    ))
    .map_err(|error| SessionBackendError::Write(error.to_string()))?;
    write_response(state, msg, &response)
}

fn pick_model_for_provider(catalog: &[CatalogEntry], preferred: &str) -> Option<ModelId> {
    if catalog.iter().any(|entry| entry.id.as_str() == preferred) {
        return ModelId::new(preferred).ok();
    }
    catalog.first().map(|entry| entry.id.clone())
}

struct ProviderCredentialRollback {
    connection: Rc<RefCell<Connection>>,
    session: ActiveSessionState,
    settings: crate::active_session::SessionSettings,
    api_key: Option<Credential>,
    source: Option<CredentialSource>,
    refresh_after: Option<i64>,
    account: Option<String>,
    team: Option<String>,
    committed: bool,
}

impl ProviderCredentialRollback {
    fn capture<Transport>(state: &ServerState<Transport>, session: &ActiveSessionState) -> Self {
        let connection = state.connection.borrow();
        Self {
            connection: Rc::clone(&state.connection),
            session: session.clone(),
            settings: session.settings().clone(),
            api_key: connection.api_key.clone(),
            source: connection.credential_source,
            refresh_after: connection.credential_refresh_after_ms,
            account: connection.account_id.clone(),
            team: connection.gateway_team.clone(),
            committed: false,
        }
    }
}

impl Drop for ProviderCredentialRollback {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        *self.session.settings_mut() = self.settings.clone();
        let mut connection = self.connection.borrow_mut();
        if let Some(key) = self.api_key.clone() {
            connection.resolved_credential.resolve(key, self.team.clone());
        } else {
            connection.resolved_credential.resolve_host_managed();
        }
        connection.api_key = self.api_key.clone();
        connection.credential_source = self.source;
        connection.credential_refresh_after_ms = self.refresh_after;
        connection.account_id = self.account.clone();
        connection.gateway_team = self.team.clone();
    }
}

/// Moves the active session onto a provider declared in settings, or built
/// in.
///
/// Answers `false` once it has told the client why the session stays where
/// it is: the caller has nothing left to say.
///
/// The provider's own key is resolved, it is asked what it serves, and the
/// session takes the model the settings save for it, else its default model.
/// A provider with neither is refused rather than given whichever model it
/// lists first: that could be one it bills for, or one that refuses this
/// client. Nothing changes unless every step succeeds.
async fn switch_to_configured_provider<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    backend: &dyn SessionBackend<Transport>,
    session: &ActiveSessionState,
    target: ProviderId,
) -> Result<bool, SessionBackendError> {
    // An embedder's stream serves every turn: there is no route to change.
    if state.cfg.stream_provider.is_some() {
        write_error(
            state,
            msg,
            error_code::INVALID_REQUEST,
            "Selected provider is unavailable in this host",
        )?;
        return Ok(false);
    }
    // The binding ties saved turns to this definition of the provider.
    let bound = target.bind(&state.connection.borrow().configured_providers);
    let Ok(target) = bound else {
        invalid_params(state, msg, "Unknown provider")?;
        return Ok(false);
    };
    let mut credential_switch = ProviderCredentialRollback::capture(state, session);
    if !select_credential_for_provider(state, target).await {
        let message = trogonai_harness_auth::configured_credentials::missing_credential_help(
            target,
            &state.connection.borrow().configured_providers,
        );
        write_error(state, msg, error_code::INVALID_REQUEST, message)?;
        return Ok(false);
    }
    let saved_model = state
        .connection
        .borrow()
        .saved_models
        .get(target)
        .and_then(|model| ModelId::new(model.as_str()).ok());
    // The saved model is described like any other, so the turn knows its
    // limits even when the provider's definition does not.
    describe_configured_model(state, target, saved_model.as_ref()).await;
    // The order startup follows: the model saved for this provider, then the
    // one its definition names.
    let selected_model = saved_model.or_else(|| {
        state
            .connection
            .borrow()
            .configured_providers
            .default_model(target.label())
            .and_then(|model| ModelId::new(model).ok())
    });
    let Some(selected_model) = selected_model else {
        let id = target.label();
        write_error(
            state,
            msg,
            error_code::INVALID_REQUEST,
            format!("{id} has no model chosen; choose one with `trogonai-agent provider {id} <model>`"),
        )?;
        return Ok(false);
    };
    let capabilities = state
        .connection
        .borrow()
        .available_capabilities(target, &selected_model);
    let settings = session.settings().clone();
    // Premium latency is a gateway capability.
    let premium = trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported;
    let speed = crate::sessions::SessionSpeedSelection::current(&settings)
        .supported(&capabilities, target)
        .admitted(premium);
    if !commit_provider_switch(state, msg, backend, session, target, &selected_model, speed).await? {
        return Ok(false);
    }
    credential_switch.committed = true;
    Ok(true)
}

/// Puts a restored session back on the provider it was moved to.
///
/// The process's own provider stays in force when
/// [`provider_to_resume`](trogonai_harness_agent::configured_route::provider_to_resume)
/// says so, or when no credential for the saved one can be found: a session
/// that cannot go back still opens.
///
/// A session that stays on another provider takes the model this run starts
/// on, not the one it records.
///
/// Under an embedder that serves the stream itself, nothing here applies: the
/// host owns both the route and the model.
pub(crate) async fn restore_saved_provider<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    saved: Option<ProviderId>,
) {
    let Some(recorded) = saved else {
        return;
    };
    // An embedder serves every turn itself: the route and the model are the
    // host's. Replacing the model the session records would put it out of
    // step with what the host claimed it with.
    if state.hosted_route.is_some() || state.cfg.stream_provider.is_some() {
        return;
    }
    let Some(session) = state.active_session.clone() else {
        return;
    };
    move_to_saved_provider(state, &session, recorded).await;
    // A session left on another provider than the one it records cannot use
    // the model it records: that names a model of the provider it left. It
    // takes the model this run starts on, the model the provider it is on
    // was chosen with.
    let stayed_elsewhere = !session.settings().provider.eql(recorded);
    if stayed_elsewhere {
        let startup_model = state.connection.borrow().selected_model.clone();
        if let Some(model) = startup_model {
            session.settings_mut().model = model;
        }
    }
}

/// Moves `session` to `recorded`, when the rules allow it and a credential
/// for it is found.
async fn move_to_saved_provider<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    session: &ActiveSessionState,
    recorded: ProviderId,
) {
    if cfg!(target_arch = "wasm32") {
        return;
    }
    let named_for_run = state.cfg.provider_override.is_some()
        || trogonai_harness_config::settings::provider_env_override(state.host.environment.as_ref()).is_some();
    let target = trogonai_harness_agent::configured_route::provider_to_resume(
        Some(recorded),
        session.settings().provider,
        named_for_run,
        &state.connection.borrow().configured_providers,
    );
    let Some(target) = target else {
        return;
    };
    let mut credential_switch = ProviderCredentialRollback::capture(state, session);
    if !select_credential_for_provider(state, target).await {
        trace_log!(
            state.host.tracer,
            "acp",
            "saved session provider has no credential provider={}",
            target.label()
        );
        return;
    }
    session.settings_mut().provider = target;
    state.connection.borrow_mut().provider = target;
    credential_switch.committed = true;
    rebind_permission_reviewer(state);
    let model = session.settings().model.clone();
    describe_configured_model(state, target, Some(&model)).await;
}

/// Builds the automatic reviewer again for the provider and credential the
/// connection now holds.
///
/// A switch or a restore moves the session's turns to another provider. The
/// reviewer is bound to a provider and its credential, so one left behind
/// would keep sending reviews, and the commands they describe, to the
/// provider the session left. A route with no reviewer of its own clears it:
/// that is the same answer the connection would have opened with.
pub(crate) fn rebind_permission_reviewer<Transport>(state: &ServerState<Transport>) {
    let reviewer = {
        let connection = state.connection.borrow();
        // An embedder's provider serves every turn and every review, so
        // there is no builder and nothing moves.
        let Some(build) = connection.reviewer_builder.as_ref() else {
            return;
        };
        let credential = match (connection.api_key.clone(), connection.credential_source) {
            (Some(token), Some(source)) => Some(SelectedCredential {
                token,
                source,
                account_id: connection.account_id.clone(),
                team_id: connection.gateway_team.clone(),
                team_slug: None,
                refresh_after: connection.credential_refresh_after_ms.map(UnixMillis::new),
            }),
            _ => None,
        };
        build(
            connection.provider,
            &connection.configured_providers,
            credential.as_ref(),
        )
    };
    state.connection.borrow_mut().permission_reviewer = reviewer;
}

/// Persists a provider switch and the model chosen for it, then points the
/// connection at the new provider.
///
/// Answers `false` once it has told the client the switch could not be
/// saved: the caller has nothing left to say.
async fn commit_provider_switch<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    backend: &dyn SessionBackend<Transport>,
    session: &ActiveSessionState,
    provider: ProviderId,
    model: &ModelId,
    speed: crate::sessions::SessionSpeedSelection,
) -> Result<bool, SessionBackendError> {
    if backend
        .commit_provider(session, &state.host, provider, model, speed)
        .await
        .is_err()
    {
        internal(state, msg, "Failed to persist session provider")?;
        return Ok(false);
    }
    {
        let mut connection = state.connection.borrow_mut();
        connection.service_tier.process_override = speed.service_tier().process_override;
        connection.provider = provider;
    }
    rebind_permission_reviewer(state);
    Ok(true)
}

/// `handleSetConfigOption`: changes the session model or mode and answers
/// with the configuration options as they now stand.
///
/// # Errors
///
/// Returns what the sink said when an answer could not be delivered.
pub(crate) async fn handle_set_config_option<Transport: HttpTransport>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    backend: &dyn SessionBackend<Transport>,
) -> Result<(), SessionBackendError> {
    let SetConfigOptionRequest {
        config_id,
        value,
        params,
    } = match wire::parse_set_config_option(state.connection.borrow().protocol_version, msg.params.as_ref()) {
        Ok(request) => request,
        Err(error) => return invalid_params(state, msg, error.to_string()),
    };

    let mut premium_support = None;
    if config_id == "model" {
        let Some(session) = state.active_session.clone() else {
            return write_error(state, msg, error_code::INVALID_REQUEST, "No active session");
        };
        let (Ok(()), Ok(model)) = (trogonai_harness_session::validate_model(value), ModelId::new(value)) else {
            return invalid_params(state, msg, "Invalid session model");
        };
        refresh_model_catalog_for_options(state)
            .await
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        // The refresh above described the model being left. The one being
        // switched to is described before any turn can run on it.
        let provider = session.settings().provider;
        describe_configured_model(state, provider, Some(&model)).await;
        let capabilities = state.connection.borrow().available_capabilities(provider, &model);
        let settings = session.settings().clone();
        let premium =
            premium_latency_capability_for(state, settings.provider, &model, &settings.provider_routing).await;
        let speed = crate::sessions::SessionSpeedSelection::current(&settings)
            .supported(&capabilities, settings.provider)
            .admitted(premium);
        if let Err(error) = backend.commit_model(&session, &state.host, &model, speed).await {
            let (code, message) = if matches!(error, ModelCommitError::InvalidModel) {
                (error_code::INVALID_PARAMS, "Invalid session model")
            } else {
                (error_code::INTERNAL_ERROR, "Failed to persist session model")
            };
            return write_error(state, msg, code, message);
        }
        state.connection.borrow_mut().service_tier.process_override = speed.service_tier().process_override;
        premium_support = Some(premium);
    } else if config_id == "provider" {
        let Some(target) = ProviderId::parse(value) else {
            return invalid_params(state, msg, "Invalid provider");
        };
        let Some(session) = state.active_session.clone() else {
            return write_error(state, msg, error_code::INVALID_REQUEST, "No active session");
        };
        if target != session.settings().provider {
            if cfg!(target_arch = "wasm32") {
                return write_error(
                    state,
                    msg,
                    error_code::INVALID_REQUEST,
                    "Subscription provider switching is unavailable in this WASM runtime",
                );
            }
            if matches!(target, ProviderId::Configured(_)) {
                if !switch_to_configured_provider(state, msg, backend, &session, target).await? {
                    return Ok(());
                }
                // Premium latency is a gateway capability.
                premium_support = Some(trogonai_harness_types::service_tier::PremiumLatencyCapability::Unsupported);
            } else {
                let mut credential_switch = ProviderCredentialRollback::capture(state, &session);
                if !select_credential_for_provider(state, target).await {
                    return write_error(
                        state,
                        msg,
                        error_code::INVALID_REQUEST,
                        missing_credential_message(target),
                    );
                }
                let Some(catalog_loader) = catalog_provider_for(&state.cfg, target) else {
                    return write_error(
                        state,
                        msg,
                        error_code::INVALID_REQUEST,
                        "Selected provider is unavailable in this host",
                    );
                };
                let (credential_source, api_key, gateway_team, account_id) = {
                    let settings = session.settings();
                    (
                        settings.credential_source,
                        settings.api_key.clone(),
                        state.connection.borrow().gateway_team.clone(),
                        settings.account_id.clone(),
                    )
                };
                let Some(api_key) = api_key else {
                    return write_error(
                        state,
                        msg,
                        error_code::INVALID_REQUEST,
                        "Model catalog is unavailable for host-managed authorization",
                    );
                };
                let access = catalog_access_for_credential_and_account(
                    credential_source,
                    &api_key,
                    gateway_team.as_deref(),
                    account_id.as_deref(),
                );
                let request = CatalogRequest {
                    access,
                    endpoint: state.cfg.gateway_models_path.as_str(),
                    view: CatalogView::Picker,
                };
                let catalog = match catalog_loader.load(&request).await {
                    CatalogOutcome::Loaded { catalog, .. } => catalog,
                    CatalogOutcome::Failed(failed) => {
                        if failed.failure.category == FailureCategory::Cancellation {
                            return Err(SessionBackendError::Write("cancelled".to_owned()));
                        }
                        return write_error(
                            state,
                            msg,
                            error_code::INVALID_REQUEST,
                            "Failed to load provider model catalog",
                        );
                    }
                };
                if catalog.is_empty() {
                    return write_error(
                        state,
                        msg,
                        error_code::INVALID_REQUEST,
                        "Provider returned no supported models",
                    );
                }
                let preferred_model = state.connection.borrow().configured_model.clone();
                let preferred = preferred_model.as_ref().map(ModelId::as_str).unwrap_or("");
                let Some(selected_model) = pick_model_for_provider(&catalog, preferred) else {
                    return write_error(
                        state,
                        msg,
                        error_code::INVALID_REQUEST,
                        "Provider returned no supported models",
                    );
                };
                let capabilities = trogonai_harness_gateway::capabilities::Capabilities::resolve(
                    selected_model.as_str(),
                    catalog
                        .iter()
                        .find(|entry| entry.id == selected_model)
                        .map(|entry| entry.gateway_metadata())
                        .as_ref(),
                );
                let settings = session.settings().clone();
                let premium = if let Some(host) = state.cfg.stream_provider.as_ref() {
                    host.premium_latency_capability(&selected_model, &settings.provider_routing)
                        .await
                } else {
                    state
                        .cfg
                        .gateway_provider
                        .premium_latency_capability(&selected_model, &settings.provider_routing)
                        .await
                }
                .unwrap_or(trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown);
                let speed = crate::sessions::SessionSpeedSelection::current(&settings)
                    .supported(&capabilities, target)
                    .admitted(premium);
                if !commit_provider_switch(state, msg, backend, &session, target, &selected_model, speed).await? {
                    return Ok(());
                }
                premium_support = Some(premium);
                credential_switch.committed = true;
                state.connection.borrow_mut().capability_resolver.adopt(
                    catalog,
                    target,
                    access,
                    state.host.clock.as_ref(),
                );
            }
        }
    } else if config_id == "mode" {
        let Some(session) = require_parsed_active_session_target(state, msg, params)? else {
            return Ok(());
        };
        if let Err(error) = apply_session_mode(&state.cfg.mode_registry, session, value) {
            return invalid_params(state, msg, error.to_string());
        }
    } else if config_id == "fast" || config_id == "ultrafast" {
        let Some(session) = require_parsed_active_session_target(state, msg, params)?.cloned() else {
            return Ok(());
        };
        let Some(choice) = crate::sessions::SessionSpeedControl::parse(config_id, value) else {
            return invalid_params(state, msg, "Invalid speed value");
        };
        let settings = session.settings().clone();
        let model = settings.model.clone();
        refresh_model_catalog_for_options(state)
            .await
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        let capabilities = state
            .connection
            .borrow()
            .available_capabilities(settings.provider, &model);
        let premium =
            premium_latency_capability_for(state, settings.provider, &model, &settings.provider_routing).await;
        let supported = if config_id == "fast" {
            capabilities.features().fast_mode
        } else {
            premium == trogonai_harness_types::service_tier::PremiumLatencyCapability::Ultrafast
        };
        if choice.enabled() && !supported {
            return unsupported_capability(
                state,
                msg,
                "Speed is unavailable for the active model and route",
                CapabilityRejection {
                    model,
                    capability: if config_id == "fast" {
                        ModelCapability::Fast
                    } else {
                        ModelCapability::Ultrafast
                    },
                },
            );
        }
        let current = crate::sessions::SessionSpeedSelection::current(&settings);
        let selected = choice.select(current);
        let speed = selected.supported(&capabilities, settings.provider).admitted(premium);
        if backend.commit_speed(&session, &state.host, speed).await.is_err() {
            return internal(state, msg, "Failed to persist session speed");
        }
        state.connection.borrow_mut().service_tier.process_override = speed.service_tier().process_override;
        premium_support = Some(premium);
    } else if config_id == "effort" {
        let Some(session) = state.active_session.clone() else {
            return write_error(state, msg, error_code::INVALID_REQUEST, "No active session");
        };
        let Ok(effort) = value.parse::<ReasoningEffort>() else {
            return invalid_params(state, msg, "Invalid reasoning effort");
        };
        refresh_model_catalog_for_options(state)
            .await
            .map_err(|error| SessionBackendError::Write(error.to_string()))?;
        let capabilities = {
            let settings = session.settings();
            state
                .connection
                .borrow()
                .available_capabilities(settings.provider, &settings.model)
        };
        let rejection = || CapabilityRejection {
            model: session.settings().model.clone(),
            capability: ModelCapability::Effort,
        };
        let Some(config) = crate::sessions::effort_config_state(&capabilities, &session.settings().effort) else {
            return unsupported_capability(
                state,
                msg,
                "Reasoning effort is unavailable for the active model",
                rejection(),
            );
        };
        if !crate::sessions::effort_supported_by(&config.efforts, &effort) {
            return unsupported_capability(
                state,
                msg,
                "Reasoning effort is not available for the active model",
                rejection(),
            );
        }
        if let Err(_error) = backend.commit_effort(&session, &state.host, effort).await {
            return write_error(
                state,
                msg,
                error_code::INTERNAL_ERROR,
                "Failed to persist session effort",
            );
        }
    } else {
        return invalid_params(state, msg, "Unknown config option");
    }

    let current_model = state
        .active_session
        .as_ref()
        .map(|session| session.settings().model.clone())
        .or_else(|| state.connection.borrow().selected_model.clone())
        .unwrap_or_else(|| state.cfg.default_model.clone());
    let current_mode = state
        .active_session
        .as_ref()
        .map(|session| session.settings().mode.clone())
        .unwrap_or_else(|| default_mode(&state.cfg.mode_registry));

    let premium = if let Some(capability) = premium_support {
        capability
    } else if let Some(active) = state.active_session.as_ref() {
        let settings = active.settings().clone();
        premium_latency_capability_for(state, settings.provider, &settings.model, &settings.provider_routing).await
    } else {
        trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown
    };

    let options = config_options(
        state,
        current_model.as_str(),
        &current_mode,
        backend.includes_provider_config_option(),
        premium,
    );
    let version = state.connection.borrow().protocol_version;
    write_response(state, msg, &wire::config_options_response(version, &options))
}

/// Selects a registered mode for the explicitly targeted active session.
pub(crate) fn handle_set_mode<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<(), SessionBackendError> {
    let SetModeRequest { mode_id, params } = match parse_set_mode(msg.params.as_ref()) {
        Ok(request) => request,
        Err(error) => return invalid_params(state, msg, error.to_string()),
    };
    let Some(session) = require_parsed_active_session_target(state, msg, params)? else {
        return Ok(());
    };
    if let Err(error) = apply_session_mode(&state.cfg.mode_registry, session, mode_id) {
        return invalid_params(state, msg, error.to_string());
    }
    // The schema defines this result as an object with no required members;
    // `null` is not one, and a client that validates the reply refuses it.
    write_response(state, msg, &responses::empty())
}

/// `dispatchNotification`: routes a frame with no id, which owes the client
/// no reply.
pub(crate) fn dispatch_notification<Transport>(state: &mut ServerState<Transport>, msg: &Message) {
    if let Err(error) = state.reap_active_prompt_if_ready() {
        trace_log!(
            state.host.tracer,
            "acp",
            "prompt outcome not delivered on notification: {error}"
        );
    }
    if !state.initialized() {
        return;
    }
    let version = state.connection.borrow().protocol_version;
    match AcpMethod::parse(version, &msg.method) {
        AcpMethod::RequestCancel if version == ProtocolVersion::V2 => {
            state.handle_request_cancellation(msg.params.as_ref());
        }
        AcpMethod::SessionCancel
            if state.hosted_route.is_none() || crate::hosted::targets_active(state, msg.params.as_ref()) =>
        {
            state.handle_cancel();
        }
        _ => {}
    }
}

/// Starts the oldest held prompt once no turn is running, and keeps going
/// while each one is answered without starting a turn of its own.
///
/// It runs only after the turn before has been reaped, which is what reports
/// that turn idle, so a version 2 client never sees new work begin before the
/// old work ended.
///
/// # Errors
///
/// Returns what the sink said when an answer could not be delivered.
pub(crate) async fn start_held_prompts<Transport: 'static>(
    state: &mut ServerState<Transport>,
    handler: &Rc<dyn PromptHandler<Transport>>,
) -> Result<(), SessionBackendError> {
    while state.active_prompt.is_none() {
        let Some(held) = state.held_prompts.pop_front() else {
            break;
        };
        start_prompt(state, &held, handler).await?;
    }
    Ok(())
}

/// Refuses a `session/prompt` that names a session other than the active one,
/// answering it "Session is not active".
///
/// A connection runs turns in its one active session, so a prompt for any
/// other session would run there and be reported under an id it does not
/// belong to. Switching sessions is the client's call, through
/// `session/load` or `session/resume`; doing it on its behalf here would
/// drop the running turn's session. A prompt with no `sessionId`, or on a
/// connection with no session, is left to the paths that already answer it.
///
/// # Errors
///
/// Returns what the sink said when the refusal could not be delivered.
fn refuses_a_prompt_for_another_session<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
) -> Result<bool, SessionBackendError> {
    let decision = parsed_session_target_decision(
        state.active_session_id(),
        msg.params.as_ref().unwrap_or(&serde_json::Value::Null),
    );
    if decision != SessionTargetDecision::Mismatch {
        return Ok(false);
    }
    write_session_target_error(state, msg, decision)?;
    Ok(true)
}

/// Admits `operation`, or answers `msg` when the operation may not start a
/// turn now: it is running, finished, bound to other input, or another
/// operation is active.
async fn answer_unadmitted_prompt<Transport: 'static>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    handles: &PromptHandles<Transport>,
    version: ProtocolVersion,
    operation: &crate::prompt::operation::PromptOperation,
) -> Option<Result<(), SessionBackendError>> {
    match handles
        .session
        .execution_policy
        .admit(&operation.id, operation.fingerprint)
        .await
    {
        Ok(ExecutionAdmission::Execute | ExecutionAdmission::Resume) => {
            if state.active_prompt.is_some() {
                handles.session.execution_policy.release(&operation.id).await;
                return Some(write_error(
                    state,
                    msg,
                    -32020,
                    "Another operation is active; retry when it finishes",
                ));
            }
            None
        }
        Ok(ExecutionAdmission::Terminal(terminal)) => {
            // A retry is answered as the first attempt was, which on
            // version 2 is the accepted message's id, recorded as is.
            Some(
                state
                    .publish_prompt_outcome(
                        msg.id.as_ref(),
                        &terminal_outcome(terminal),
                        &crate::prompt_lifecycle::PromptLifecycle::default(),
                    )
                    .map_err(SessionBackendError::Write),
            )
        }
        Ok(ExecutionAdmission::Active) => {
            // Version 2 answers a retry of the running turn with the id
            // its message was accepted under, without a second turn.
            if let Some(message_id) = state
                .active_prompt
                .as_ref()
                .filter(|active| active.operation.as_ref() == Some(&operation.id))
                .and_then(|active| active.lifecycle.accepted_message_id())
            {
                return Some(write_response(state, msg, &wire::v2::prompt_response(&message_id)));
            }
            Some(write_error(
                state,
                msg,
                -32020,
                "Operation is active; retry after the current owner finishes",
            ))
        }
        Ok(ExecutionAdmission::Conflict) => {
            // Version 2 keeps -32022 for an unsupported protocol version
            // and names a reused key's different prompt invalid params.
            Some(match version {
                ProtocolVersion::V1 => {
                    write_error(state, msg, -32022, "Operation id was already used for different input")
                }
                ProtocolVersion::V2 => write_error(
                    state,
                    msg,
                    error_code::INVALID_PARAMS,
                    "idempotencyKey was already used for a different prompt",
                ),
            })
        }
        Err(error) => Some(write_error(
            state,
            msg,
            execution_policy_error_code(error.disposition),
            &error.message,
        )),
    }
}

/// `startPrompt`: begins a turn for `session/prompt`, capturing the mode,
/// permission mode and sandbox backend the turn runs under before anything
/// about them can change out from under it.
///
/// # Errors
///
/// Returns what the sink said when there is no session to run a turn in and
/// that answer could not be delivered.
pub(crate) async fn start_prompt<Transport: 'static>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    handler: &Rc<dyn PromptHandler<Transport>>,
) -> Result<(), SessionBackendError> {
    // Every prompt is checked here, a held one when it starts: the active
    // session may have changed while it waited.
    if refuses_a_prompt_for_another_session(state, msg)? {
        return Ok(());
    }
    let Some(handles) = state.prompt_handles() else {
        return state
            .writer
            .lock()
            .write_error(msg.id.as_ref(), &no_active_session_rpc_error())
            .map_err(SessionBackendError::Write);
    };

    let (mode, permission_mode) = {
        let settings = handles.session.settings();
        (settings.mode.clone(), settings.permission_mode)
    };
    let version = state.connection.borrow().protocol_version;
    // Read before the operation is admitted and the input journaled, so a
    // refused prompt leaves nothing behind that a retry or a resume could run.
    let mut input = match crate::prompt::image_capture::read_prompt_input(&handles, version, msg.params.as_ref()).await
    {
        Ok(input) => input,
        Err(failure) => return write_error(state, msg, error_code::INVALID_PARAMS, failure.to_string()),
    };
    let journal_input_id = if handles.session.journal.is_attached() {
        match &msg.id {
            Some(RequestId::Text(id)) => Some(id.clone()),
            Some(RequestId::Integer(id)) => Some(id.to_string()),
            None | Some(RequestId::Null) => {
                return write_error(
                    state,
                    msg,
                    error_code::INVALID_PARAMS,
                    "A journaled prompt requires an input identity",
                );
            }
        }
    } else {
        None
    };
    let operation = match prompt_operation(version, msg.params.as_ref(), &mode, permission_mode) {
        Ok(operation) => operation,
        Err(message) => return write_error(state, msg, error_code::INVALID_PARAMS, message),
    };
    // The images are snapshotted once, here, before the operation is admitted
    // and the input journaled: a refusal binds no operation and journals
    // nothing, so the same request id and operation can be sent again and run.
    // A prompt that will be answered without a turn snapshots none: one that
    // arrives while a turn runs could take the running turn's snapshot names,
    // and a retry of a finished, running or conflicting operation would write
    // its snapshots only to discard them (names a first attempt kept included).
    // `would_run` binds nothing, and `admit` follows with nothing awaited in
    // between, so a skip cannot go stale.
    let captures = state.active_prompt.is_none()
        && operation.as_ref().is_none_or(|operation| {
            handles
                .session
                .execution_policy
                .would_run(&operation.id, operation.fingerprint)
        });
    if captures && let Err(failure) = crate::prompt::image_capture::capture_prompt_images(&handles, &mut input).await {
        return write_error(state, msg, error_code::INVALID_PARAMS, failure.to_string());
    }
    if let Some(operation) = &operation
        && let Some(answered) = answer_unadmitted_prompt(state, msg, &handles, version, operation).await
    {
        input.discard_unretained_snapshots().await;
        return answered;
    }
    debug_assert!(
        captures || input.pending_images.is_empty(),
        "an admitted turn has its images captured"
    );
    if let Some(id) = journal_input_id {
        let params = msg.params.clone().unwrap_or(serde_json::Value::Null);
        if let Err(error) = handles.session.journal.begin(&id, &params).await {
            input.discard_unretained_snapshots().await;
            if let Some(operation) = &operation {
                handles.session.execution_policy.release(&operation.id).await;
            }
            return write_error(
                state,
                msg,
                journal_error_code(&error),
                format!("portable journal: {error}"),
            );
        }
    }
    handles.session.cancel_flag.store(false, Ordering::SeqCst);

    let request = PromptRequest {
        id: msg.id.clone(),
        params: msg.params.clone(),
        mode,
        permission_mode,
        input,
    };
    if let Some(operation) = &operation {
        handles.lifecycle.name(TurnOperation {
            id: operation.id.clone(),
            fingerprint: operation.fingerprint,
            answer: None,
        });
    }
    let policy = Rc::clone(&handles.session.execution_policy);
    let handler = Rc::clone(handler);
    let lifecycle = handles.lifecycle.clone();
    if let Some(hosted) = &state.connection.borrow().hosted {
        hosted.mark_started(operation.clone());
    }
    let operation_id = operation.as_ref().map(|operation| operation.id.clone());
    let turn_lifecycle = lifecycle.clone();
    let future: Pin<Box<dyn Future<Output = TerminalOutcome>>> = Box::pin(async move {
        let outcome = match handler.handle_prompt(handles, request).await {
            Ok(outcome) => outcome,
            Err(error) => TerminalOutcome::from_failure(&error),
        };
        // Version 2 records nothing for a prompt refused before its message
        // was accepted, so the same key can be sent again and run.
        if let Some(operation) = &operation
            && version == ProtocolVersion::V2
            && matches!(
                turn_lifecycle.answer(version, &outcome),
                crate::prompt_lifecycle::PromptAnswer::Respond(Err(_))
            )
        {
            policy.release(&operation.id).await;
            return outcome;
        }
        if let Some(operation) = operation
            && let Err(error) = policy
                .complete(
                    &operation.id,
                    operation.fingerprint,
                    execution_terminal(version, &outcome, &turn_lifecycle),
                )
                .await
        {
            return TerminalOutcome::RpcError(RpcError::new(
                execution_policy_error_code(error.disposition),
                error.message,
            ));
        }
        outcome
    });

    state.active_prompt = Some(ActivePrompt {
        id: msg.id.clone(),
        future,
        lifecycle,
        operation: operation_id,
    });
    Ok(())
}

/// The code for a journal write that failed: a write the store may have kept
/// is told apart from one it refused, because only a refused one is safe to
/// send again.
const fn journal_error_code(error: &trogonai_harness_agent::portable_journal::JournalError) -> i64 {
    if error.outcome_unknown() {
        error_code::OUTCOME_UNKNOWN
    } else {
        error_code::REOPEN_REQUIRED
    }
}

const fn execution_policy_error_code(disposition: ExecutionPolicyDisposition) -> i64 {
    match disposition {
        ExecutionPolicyDisposition::Retry => -32020,
        ExecutionPolicyDisposition::Reopen => error_code::REOPEN_REQUIRED,
        ExecutionPolicyDisposition::Fatal => error_code::INTERNAL_ERROR,
    }
}

/// What an execution policy records to replay `outcome` later, spelled in
/// `version` because a replay answers the same request it was recorded for.
fn execution_terminal(
    version: ProtocolVersion,
    outcome: &TerminalOutcome,
    lifecycle: &crate::prompt_lifecycle::PromptLifecycle,
) -> ExecutionTerminal {
    match lifecycle.answer(version, outcome).replayable() {
        Ok(response) => ExecutionTerminal::Result(response),
        Err(error) => ExecutionTerminal::Error {
            code: error.code,
            data: error.data.as_ref().map(ErrorData::to_value),
            message: error.message,
        },
    }
}

fn terminal_outcome(terminal: ExecutionTerminal) -> TerminalOutcome {
    match terminal {
        ExecutionTerminal::Result(response) => TerminalOutcome::Response(response),
        ExecutionTerminal::Error { code, message, data } => TerminalOutcome::RpcError(RpcError {
            code,
            message,
            data: data.map(ErrorData::Replayed),
        }),
    }
}

/// Whether a request is refused, as "Prompt already in progress", while a
/// turn is running.
///
/// An unknown method is not refused here: it is answered "Method not found"
/// whether or not a turn is running, since waiting for the turn would not
/// make it known, and calling it busy hides that the client named a method
/// this agent does not have.
///
/// Anything that interrupts, steers or replaces the running turn stays
/// responsive, because a running turn is exactly what it is for. That
/// includes a mode change, by either request that makes one; any other
/// config change waits, so the turn finishes under the settings it captured.
/// A second prompt is not decided here: whether it joins the running
/// operation or is refused depends on the operation it names.
fn waits_for_active_prompt(method: AcpMethod, params: Option<&serde_json::Value>) -> bool {
    match method {
        AcpMethod::SessionSetConfigOption => config_option_id(params) != Some("mode"),
        AcpMethod::SessionList | AcpMethod::SessionRemove | AcpMethod::LibtrogonaiRestore => true,
        AcpMethod::Unknown
        | AcpMethod::Initialize
        | AcpMethod::RequestCancel
        | AcpMethod::SessionCancel
        | AcpMethod::SessionSetMode
        | AcpMethod::SessionPrompt
        | AcpMethod::LibtrogonaiSteer
        | AcpMethod::LibtrogonaiFork
        | AcpMethod::LibtrogonaiCheckpoint
        | AcpMethod::SessionNew
        | AcpMethod::SessionLoad
        | AcpMethod::SessionResume
        | AcpMethod::SessionClose
        | AcpMethod::SessionStatus
        | AcpMethod::LibtrogonaiNew
        | AcpMethod::LibtrogonaiWake => false,
    }
}

async fn session_status<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    backend: &dyn SessionBackend<Transport>,
) -> Result<(), SessionBackendError> {
    if !backend.session_methods().status {
        return Err(SessionBackendError::Unsupported);
    }
    let Some(requested) = msg.params.as_ref().and_then(session_id).filter(|id| !id.is_empty()) else {
        return invalid_params(state, msg, "Expected a sessionId");
    };
    if state.active_session_id() == Some(requested) {
        let foreground = match state.connection.borrow().protocol_version {
            ProtocolVersion::V1 => None,
            ProtocolVersion::V2 => match &state.active_prompt {
                Some(prompt) => prompt.lifecycle.foreground_state(),
                None => Some(wire::v2::ForegroundState::Idle),
            },
        };
        return write_response(state, msg, &wire::SessionStatus::Open { state: foreground }.response());
    }
    if let Ok(id) = trogonai_harness_types::SessionId::new(requested)
        && backend.has_saved_session(state, &id).await
    {
        return write_response(state, msg, &wire::SessionStatus::Saved.response());
    }
    let error = RpcError {
        code: error_code::RESOURCE_NOT_FOUND,
        message: "Session not found".into(),
        data: Some(ErrorData::SessionNotFound(requested.to_owned())),
    };
    state
        .writer
        .lock()
        .write_error(msg.id.as_ref(), &error)
        .map_err(SessionBackendError::Write)
}

/// `dispatch`: answers one request that expects a reply, routing to
/// `backend` for the session method it names and to `handler` for
/// `session/prompt`.
///
/// # Errors
///
/// Returns what the sink said when an answer could not be delivered.
pub(crate) async fn dispatch<Transport: HttpTransport + Clone + 'static>(
    state: &mut ServerState<Transport>,
    msg: &Message,
    backend: &Rc<dyn SessionBackend<Transport>>,
    handler: &Rc<dyn PromptHandler<Transport>>,
) -> Result<(), SessionBackendError> {
    if let Err(error) = state.reap_active_prompt_if_ready() {
        trace_log!(
            state.host.tracer,
            "acp",
            "prompt outcome not delivered on dispatch: {error}"
        );
    }
    start_held_prompts(state, handler).await?;

    // Before `initialize` settles a revision this reads the default one,
    // which is enough: every revision defines `initialize`.
    let method = AcpMethod::parse(state.connection.borrow().protocol_version, &msg.method);

    // The caller's backend can contain other users' sessions. Never consult it in a hosted process.
    let scoped: Rc<dyn SessionBackend<Transport>>;
    let backend = if let Some(hosted) = &state.hosted_route {
        scoped = hosted.backend.clone();
        &scoped
    } else {
        backend
    };

    if method == AcpMethod::Initialize {
        return handle_initialize(backend.session_methods(), state, msg).await;
    }

    if !state.initialized() {
        return not_initialized(state, msg);
    }

    if state.hosted_route.is_some() && method == AcpMethod::SessionPrompt {
        let valid = match &msg.id {
            Some(RequestId::Integer(_)) => true,
            Some(RequestId::Text(id)) => serde_json::to_string(id).is_ok_and(|encoded| encoded.len() <= 512),
            Some(RequestId::Null) | None => state.connection.borrow().protocol_version == ProtocolVersion::V1,
        };
        if !valid {
            return invalid_params(state, msg, "use a hosted prompt ID of at most 512 encoded bytes");
        }
    }
    if state.hosted_route.is_some() {
        match crate::hosted::admit_request(state, method, msg.params.as_ref()) {
            Ok(Some(message_id)) => return write_response(state, msg, &wire::v2::prompt_response(&message_id)),
            Ok(None) => {}
            Err(reason) => return invalid_params(state, msg, reason),
        }
    }

    if method == AcpMethod::SessionCancel {
        state.handle_cancel();
        return write_response(state, msg, &serde_json::Value::Null);
    }

    if method == AcpMethod::RequestCancel {
        state.handle_request_cancellation(msg.params.as_ref());
        return Ok(());
    }

    let hosted_listing = state.hosted_route.is_some() && method == AcpMethod::SessionList;
    if state.active_prompt.is_some() && !hosted_listing && waits_for_active_prompt(method, msg.params.as_ref()) {
        return write_error(state, msg, error_code::INVALID_REQUEST, "Prompt already in progress");
    }

    if matches!(
        method,
        AcpMethod::SessionNew | AcpMethod::SessionLoad | AcpMethod::SessionResume
    ) {
        match crate::hooks::HookOptions::from_params(msg.params.as_ref()) {
            Ok(options) => state.hooks.stage(options),
            Err(error) => {
                return write_error(state, msg, error_code::INVALID_PARAMS, error.to_string());
            }
        }
        match crate::task_contract::contract_from_params(msg.params.as_ref()) {
            Ok(Some(_)) if state.host.contract_checker.is_none() => {
                return write_error(
                    state,
                    msg,
                    error_code::INVALID_PARAMS,
                    "ContractCheckerUnavailable: this host cannot judge task contracts",
                );
            }
            Ok(contract) => state.staged_contract = contract,
            Err(error) => return write_error(state, msg, error_code::INVALID_PARAMS, error),
        }
        match crate::prompt_hooks::PromptHookConfig::from_params(msg.params.as_ref()) {
            Ok(config) => state.staged_prompt_hooks = config,
            Err(error) => {
                return write_error(state, msg, error_code::INVALID_PARAMS, error.to_string());
            }
        }
    }

    let outcome = match method {
        AcpMethod::SessionNew => backend.new_session(state, msg).await,
        AcpMethod::SessionLoad => backend.load_session(state, msg).await,
        AcpMethod::SessionResume => backend.resume_session(state, msg).await,
        AcpMethod::SessionClose => backend.close_session(state, msg).await,
        AcpMethod::SessionList => backend.list_sessions(state, msg).await,
        AcpMethod::SessionStatus => session_status(state, msg, backend.as_ref()).await,
        AcpMethod::SessionRemove => backend.remove_session(state, msg).await,
        AcpMethod::SessionPrompt => {
            let version = state.connection.borrow().protocol_version;
            let retries_the_running_turn = match version {
                ProtocolVersion::V1 => carries_operation_id(msg.params.as_ref()),
                ProtocolVersion::V2 => prompt_operation_id(version, msg.params.as_ref())
                    .ok()
                    .flatten()
                    .is_some_and(|id| {
                        state
                            .active_prompt
                            .as_ref()
                            .is_some_and(|active| active.operation.as_ref() == Some(&id))
                    }),
            };
            if state.active_prompt.is_some() && !retries_the_running_turn {
                // `start_prompt` checks the rest; this one would otherwise
                // be held or refused as busy before it is checked.
                if refuses_a_prompt_for_another_session(state, msg)? {
                    Ok(())
                } else if version == ProtocolVersion::V2 {
                    state.held_prompts.push_back(msg.clone());
                    Ok(())
                } else {
                    write_error(state, msg, error_code::INVALID_REQUEST, "Prompt already in progress")
                }
            } else {
                start_prompt(state, msg, handler).await
            }
        }
        AcpMethod::SessionSetConfigOption => {
            let backend = Rc::clone(backend);
            handle_set_config_option(state, msg, backend.as_ref()).await
        }
        AcpMethod::SessionSetMode => handle_set_mode(state, msg),
        AcpMethod::LibtrogonaiCheckpoint => handle_kernel_checkpoint(state, msg),
        AcpMethod::LibtrogonaiRestore => handle_kernel_restore(state, msg),
        AcpMethod::LibtrogonaiSteer => handle_kernel_steer(state, msg).await,
        AcpMethod::LibtrogonaiWake => handle_prompt_hook_wake(state, msg).await,
        AcpMethod::LibtrogonaiFork => handle_kernel_fork(state, msg),
        AcpMethod::LibtrogonaiNew => {
            let backend = Rc::clone(backend);
            backend.new_libtrogonai_session(state, msg).await
        }
        AcpMethod::Initialize | AcpMethod::SessionCancel | AcpMethod::RequestCancel | AcpMethod::Unknown => {
            Err(SessionBackendError::Unsupported)
        }
    };

    state.hooks.discard_staged();
    state.staged_prompt_hooks = None;
    match outcome {
        Err(SessionBackendError::Unsupported) => {
            write_error(state, msg, error_code::METHOD_NOT_FOUND, backend.unsupported_message())
        }
        other => other,
    }
}

/// Decides how a JSON params object relates to the active session.
#[must_use]
pub fn parsed_session_target_decision(
    active_session_id: Option<&str>,
    root: &serde_json::Value,
) -> SessionTargetDecision {
    let supplied = root.as_object().and_then(|object| object.get("sessionId"));
    decide_session_target(active_session_id, supplied)
}

/// The error message [`SessionTargetDecision`] writes when it is not exact.
#[must_use]
pub const fn session_target_error_message(decision: SessionTargetDecision) -> Option<&'static str> {
    match decision {
        SessionTargetDecision::Exact => None,
        SessionTargetDecision::Inactive => Some("No active session"),
        SessionTargetDecision::Missing => Some("Missing sessionId"),
        SessionTargetDecision::Mismatch => Some("Session is not active"),
    }
}

/// Writes the error for a session-target decision that is not exact.
///
/// # Errors
///
/// Returns what the sink said when the error could not be delivered.
pub(crate) fn write_session_target_error<Transport>(
    state: &ServerState<Transport>,
    msg: &Message,
    decision: SessionTargetDecision,
) -> Result<(), SessionBackendError> {
    match session_target_error_message(decision) {
        None => Ok(()),
        Some(message) => write_error(state, msg, error_code::INVALID_PARAMS, message),
    }
}

/// The active session when `root` names it, writing an error and giving
/// `None` when it does not.
///
/// # Errors
///
/// Returns what the sink said when an error answer could not be delivered.
pub(crate) fn require_parsed_active_session_target<'state, Transport>(
    state: &'state ServerState<Transport>,
    msg: &Message,
    root: &serde_json::Value,
) -> Result<Option<&'state ActiveSessionState>, SessionBackendError> {
    let Some(active) = state.active_session.as_ref() else {
        write_session_target_error(state, msg, SessionTargetDecision::Inactive)?;
        return Ok(None);
    };
    let decision = parsed_session_target_decision(Some(active.session_id.as_str()), root);
    if decision == SessionTargetDecision::Exact {
        return Ok(Some(active));
    }
    write_session_target_error(state, msg, decision)?;
    Ok(None)
}

/// `run`: the process entry point, reading and writing over standard I/O.
///
/// [`Tracer`] has no such global; a [`ServerHost`] already carries the tracer it was built
/// with, configured by whoever assembled it, so there is nothing left for this function to do
/// with the path.
pub async fn run<Transport: HttpTransport + Clone + 'static>(
    cfg: LaunchConfig<Transport>,
    host: ServerHost,
    backend: Rc<dyn SessionBackend<Transport>>,
    handler: Rc<dyn PromptHandler<Transport>>,
) {
    ServerState::new(cfg, Box::new(StandardOutput::new()), host)
        .with_libtrogonai_capabilities()
        .serve(standard_reader(), backend, handler)
        .await;
}

impl<Transport> ServerState<Transport> {
    /// The connection's main loop: reads frames from `reader` and answers
    /// over this state's own writer until the connection ends.
    ///
    /// This is `runWithTransport`'s loop body, factored onto `ServerState` so
    /// a host that cannot hand this crate a synchronous `ByteSource` and
    /// `FrameSink` up front, such as a wasm entry point built over its own
    /// transport, can still drive the very same loop after building its own
    /// `ByteSource` and calling
    /// [`ServerState::new_with_resolved_credential`]. `run_with_transport`
    /// keeps using it, unchanged in behavior.
    ///
    /// Reaps the turn in flight before every blocking read, exactly where the
    /// reference reaps before it blocks; a client response frame is delivered
    /// straight into the waiting [`OutboundRequests`] slot and the loop
    /// immediately continues to the top, which reaps again before the next
    /// read. That is the whole of how the turn advances between frames: no
    /// thread, no second future driving it, just a poll at every point the
    /// reference reaps.
    pub async fn serve<S: ByteSource>(
        &mut self,
        mut reader: Reader<S>,
        backend: Rc<dyn SessionBackend<Transport>>,
        handler: Rc<dyn PromptHandler<Transport>>,
    ) where
        Transport: HttpTransport + Clone + 'static,
    {
        loop {
            self.reap_before_read();
            if let Err(error) = start_held_prompts(self, &handler).await {
                trace_log!(self.host.tracer, "acp", "held prompt not started: {error}");
            }

            let Some(line) = reader.read_line() else {
                break;
            };
            if !self.handle_line(line, &backend, &handler).await {
                break;
            }
        }

        self.finish_serving();
    }

    /// The connection's main loop over a natively asynchronous byte stream.
    ///
    /// WASI 0.3 Component Model streams use this path so suspension is visible
    /// to the component runtime instead of hidden inside a synchronous import.
    pub async fn serve_async<S: AsyncByteSource>(
        &mut self,
        mut reader: Reader<S>,
        backend: Rc<dyn SessionBackend<Transport>>,
        handler: Rc<dyn PromptHandler<Transport>>,
    ) where
        Transport: HttpTransport + Clone + 'static,
    {
        loop {
            let mut reading = Box::pin(reader.read_line_async());
            let line = loop {
                let Some(prompt) = self.active_prompt.as_mut() else {
                    let Some((hooks, every)) = idle_wake_hooks(self) else {
                        break reading.await;
                    };
                    match futures_util::future::select(reading.as_mut(), self.host.timer.sleep(every)).await {
                        futures_util::future::Either::Left((line, _)) => break line,
                        futures_util::future::Either::Right(((), _)) => {
                            idle_wake(self, hooks).await;
                            continue;
                        }
                    }
                };
                match futures_util::future::select(prompt.future.as_mut(), reading.as_mut()).await {
                    futures_util::future::Either::Right((line, _)) => break line,
                    futures_util::future::Either::Left((outcome, _)) => {
                        // The prompt stays in its slot while it runs, so a
                        // dropped connection loop leaves it there.
                        #[expect(
                            clippy::expect_used,
                            reason = "the prompt that just finished was borrowed from this slot and nothing took it since"
                        )]
                        let prompt = self.active_prompt.take().expect("the selected prompt is still active");
                        if let Err(error) = self.publish_prompt_outcome(prompt.id.as_ref(), &outcome, &prompt.lifecycle)
                        {
                            trace_log!(
                                self.host.tracer,
                                "acp",
                                "prompt outcome not delivered while reading: {error}"
                            );
                        }
                        if let Err(error) = start_held_prompts(self, &handler).await {
                            trace_log!(self.host.tracer, "acp", "held prompt not started: {error}");
                        }
                    }
                }
            };
            let Some(line) = line else {
                break;
            };
            if !self.handle_line(line, &backend, &handler).await {
                break;
            }
        }

        self.finish_serving();
    }

    fn reap_before_read(&mut self) {
        if let Err(error) = self.reap_active_prompt_if_ready() {
            trace_log!(
                self.host.tracer,
                "acp",
                "prompt outcome not delivered before read: {error}"
            );
        }
    }

    // An unbound response cannot settle any outstanding hosted dispatch safely.
    fn cancel_unanswered_hosted_tool(&mut self) {
        if self
            .connection
            .borrow()
            .hosted
            .as_ref()
            .and_then(|turn| turn.tool_state.as_ref())
            .is_some_and(|tools| tools.blocked())
        {
            self.handle_cancel();
        }
    }

    async fn handle_line(
        &mut self,
        line: LineRead,
        backend: &Rc<dyn SessionBackend<Transport>>,
        handler: &Rc<dyn PromptHandler<Transport>>,
    ) -> bool
    where
        Transport: HttpTransport + Clone + 'static,
    {
        let bytes = match line {
            LineRead::Overflow => {
                self.cancel_unanswered_hosted_tool();
                let error = RpcError::new(error_code::REQUEST_FRAME_TOO_LARGE, "Request frame too large");
                return self.writer.lock().write_error(None, &error).is_ok();
            }
            LineRead::Line(bytes) => bytes,
        };

        if self.hosted_route.is_some()
            && !std::str::from_utf8(&bytes).is_ok_and(trogonai_harness_types::json::is_strict_document)
        {
            self.cancel_unanswered_hosted_tool();
            let error = RpcError::new(error_code::PARSE_ERROR, "Expected one unambiguous hosted JSON frame");
            return self.writer.lock().write_error(None, &error).is_ok();
        }
        let msg = match parse_message(&bytes) {
            Ok(msg) => msg,
            Err(failure) => {
                self.cancel_unanswered_hosted_tool();
                let error = RpcError::new(failure.code(), "Parse error");
                return self.writer.lock().write_error(None, &error).is_ok();
            }
        };

        if msg.is_response() {
            if !self.outbound.deliver_client_response(&msg) {
                self.cancel_unanswered_hosted_tool();
            }
            return true;
        }

        if msg.id.is_none() {
            dispatch_notification(self, &msg);
            return true;
        }

        if let Err(error) = dispatch(self, &msg, backend, handler).await {
            let rpc_error = RpcError::new(error_code::INTERNAL_ERROR, error.to_string());
            if self.writer.lock().write_error(msg.id.as_ref(), &rpc_error).is_err() {
                return false;
            }
        }
        true
    }

    fn finish_serving(&mut self) {
        // There is no thread here to deadlock against, but the release itself is still owed.
        self.handle_cancel();
    }
}

/// `runWithTransport`: the connection's main loop, reading frames from
/// `reader` and answering over `sink` until the connection ends.
///
/// Builds the connection and hands it straight to [`ServerState::serve`],
/// which is the whole loop; kept as a free function because `run` and every
/// existing caller already name it this way.
pub async fn run_with_transport<Transport, S>(
    cfg: LaunchConfig<Transport>,
    host: ServerHost,
    reader: Reader<S>,
    sink: Box<dyn FrameSink>,
    backend: Rc<dyn SessionBackend<Transport>>,
    handler: Rc<dyn PromptHandler<Transport>>,
) where
    Transport: HttpTransport + Clone + 'static,
    S: ByteSource,
{
    ServerState::new(cfg, sink, host).serve(reader, backend, handler).await;
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;
