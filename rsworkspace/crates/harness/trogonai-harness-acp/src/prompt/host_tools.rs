//! Host-provided tools the editor advertises alongside native ones.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use futures_util::future::{Either, select};
use trogonai_harness_contracts::{ToolError, ToolOutcome};
use trogonai_harness_tooling::host_tool_runtime::{
    HostToolExecutor, HostToolInvocation, HostToolRuntime, ParseError, bind_result_to_call,
};
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_tooling::tool_content::{RichTextOverflow, parse_rich_result_with_policy};
use trogonai_harness_types::{Message, ToolCallId, ToolName, ToolResultMemory, ToolStatus};

use super::hosted_call::{Checkpoint, checkpoint};
use crate::jsonrpc::RequestId;
use crate::outbound::{OutboundKind, OutboundRequests};
use crate::prompt_seam::PromptHandles;
use crate::server::SharedWriter;

/// The tool registry one turn runs with.
#[derive(Debug, Clone)]
pub struct ActiveToolSet {
    /// What dispatch and advertisement reach for during the turn.
    pub registry: Registry,
    pub(super) native_mcp: Option<crate::session_mcp::SessionMcp>,
}

/// Why a turn's tool set could not be put together.
#[derive(Debug, thiserror::Error)]
pub enum ActiveToolsError {
    /// A stored host-tool manifest is malformed.
    #[error(transparent)]
    Manifest(#[from] ParseError),
    /// The launch's workspace tools cannot be rebuilt at the session's root.
    #[error(transparent)]
    WorkspaceTools(#[from] trogonai_harness_agent::workspace_tools::WorkspaceToolsUnavailableError),
}

impl ActiveToolSet {
    /// Host tools replace the built-in registry when the connection carries a
    /// manifest; otherwise the launch's native tool set is used, or none when
    /// native tools are forbidden.
    ///
    /// # Errors
    ///
    /// Returns [`ActiveToolsError`] when a stored host-tool manifest is
    /// malformed, or when the launch's workspace tools cannot be rebuilt at the
    /// session's root.
    pub fn for_turn<Transport>(
        handles: &PromptHandles<Transport>,
        subagent_provider: Option<&std::sync::Arc<crate::prompt::subagent_provider::AcpSubagentProvider>>,
    ) -> Result<Self, ActiveToolsError>
    where
        Transport: trogonai_harness_host::http::HttpTransport + Clone + 'static,
    {
        let connection = handles.connection.borrow();
        let Some(manifest) = connection.host_tools_manifest.as_ref() else {
            if connection.hosted.is_some() {
                return Err(ParseError::InvalidHostTool.into());
            }
            // The launch admitted its file tools to the directory it started
            // in; a session the client opened elsewhere gets them at its own root.
            let mut registry = match handles.workspace_root.as_ref() {
                Some(root) => handles.cfg.active_tools_at(root.as_path())?,
                None => handles.cfg.active_tools().clone(),
            };
            if handles.cfg.composed_tools_only {
                if handles.cfg.composed_subagents
                    && let Some(provider) = subagent_provider
                    && let Some(factory) = &connection.subagent_backend_factory
                    && factory.issue(&handles.session.session_id).is_some()
                {
                    super::subagent_registry::register_subagent_tool(&mut registry, provider.clone(), false)
                        .map_err(|_| ParseError::InvalidHostTool)?;
                }
                if handles.cfg.composed_scripts
                    && handles.host.platform.script_sandbox().is_some()
                    && let Some(script) = script_tool(&registry, handles)
                {
                    registry
                        .register(Arc::new(script))
                        .map_err(|_| ParseError::InvalidHostTool)?;
                }
                return Ok(Self {
                    registry,
                    native_mcp: None,
                });
            }
            let native_mcp =
                (handles.cfg.allow_native_tools && handles.mcp_broker.is_none() && handles.session.mcp.is_live())
                    .then(|| handles.session.mcp.clone());
            if native_mcp.is_some() {
                let settings = handles.session.settings();
                let catalog = Arc::new(super::mcp_catalog::SessionMcpCatalog::new(
                    handles.clone(),
                    super::context::CapturedTurnPolicy {
                        mode: settings.mode.clone(),
                        permission_mode: settings.permission_mode,
                    },
                ));
                let managed_skills = handles.host.home.as_ref().map_or_else(
                    || std::path::PathBuf::from(".trogonai-agent/skills"),
                    |home| home.profile().managed_skills_dir(),
                );
                #[expect(
                    clippy::arc_with_non_send_sync,
                    reason = "Registry tools share the ACP single-threaded SessionMcp catalog"
                )]
                let search = Arc::new(
                    trogonai_harness_tools::capability_search::CapabilitySearchTool::new(managed_skills)
                        .with_symlink_authorities(handles.cfg.skill_symlink_authorities().clone())
                        .with_catalog(catalog.clone())
                        .with_limits(handles.context_limits)
                        .with_max_tool_result_bytes(settings.max_tool_result_bytes.max_bytes),
                );
                #[expect(
                    clippy::arc_with_non_send_sync,
                    reason = "Registry tools share the ACP single-threaded SessionMcp catalog"
                )]
                let select = Arc::new(trogonai_harness_tools::mcp_meta::McpSelectToolTool::new().selecting(catalog));
                registry.register(search).map_err(|_| ParseError::InvalidHostTool)?;
                registry.register(select).map_err(|_| ParseError::InvalidHostTool)?;
            }
            if let Some(earlier) = crate::prompt::session_history::offered(handles) {
                registry
                    .register(Arc::new(trogonai_harness_tools::SessionHistoryTool::new(earlier)))
                    .map_err(|_| ParseError::InvalidHostTool)?;
            }
            let subagents_available = match &connection.subagent_backend_factory {
                Some(factory) => factory.issue(&handles.session.session_id).is_some(),
                None => connection.subagent_store.is_some(),
            };
            if subagents_available && let Some(provider) = subagent_provider {
                // Offered only where the runtime can make one: the setting is
                // on and this host can run git.
                crate::prompt::subagent_registry::register_subagent_tool(
                    &mut registry,
                    provider.clone(),
                    connection.subagent_worktrees && handles.host.platform.process().is_some(),
                )
                .map_err(|_| ParseError::InvalidHostTool)?;
            }
            if handles.cfg.allow_native_tools {
                register_shell_tool(&mut registry, handles);
            }
            // Language servers, when this session opened any.
            if handles.cfg.allow_native_tools
                && let Some(language) = handles.session.language.as_ref()
            {
                registry
                    .register(Arc::new(trogonai_harness_tools::lsp::LspTool::new(
                        Arc::clone(&language.services),
                        language.deadline,
                    )))
                    .map_err(|_| ParseError::InvalidHostTool)?;
            }
            if handles.cfg.allow_native_tools
                && let Some(script) = script_tool(&registry, handles)
            {
                registry
                    .register(Arc::new(script))
                    .map_err(|_| ParseError::InvalidHostTool)?;
            }
            return Ok(Self { registry, native_mcp });
        };
        let executor = Arc::new(OutboundHostToolExecutor::for_handles(handles));
        let runtime = if connection.hosted.is_some() {
            HostToolRuntime::parse_hosted(Some(manifest), executor)?
        } else {
            HostToolRuntime::parse(Some(manifest), executor)?
        };
        let mut registry = Registry::new();
        runtime
            .register_into(&mut registry)
            .map_err(|_| ParseError::InvalidHostTool)?;
        Ok(Self {
            registry,
            native_mcp: None,
        })
    }
}

/// Code mode over what this turn registered: the built-ins a program may call,
/// and MCP through the session's own runtime or its broker alike. `None` when
/// a program would have nothing to call.
///
/// Built once every other tool is registered, because its description names
/// them. Advertised only when the host has a script sandbox, because the tool
/// is unavailable without one.
fn script_tool<Transport>(
    registry: &Registry,
    handles: &PromptHandles<Transport>,
) -> Option<trogonai_harness_tools::run_script::RunScriptTool>
where
    Transport: trogonai_harness_host::http::HttpTransport + Clone + 'static,
{
    let mcp = handles.mcp_broker.is_some()
        || handles
            .session
            .mcp
            .facts()
            .catalog
            .as_ref()
            .is_some_and(|catalog| !catalog.servers().is_empty());
    let settings = handles.session.settings();
    let rules = trogonai_harness_permissions::RuleProjection::new(settings.permission_rules.clone());
    let reach = trogonai_harness_tools::run_script::ScriptReach::of(
        registry,
        |spec| {
            trogonai_harness_contracts::ToolAdvertisement::advertises(&rules, spec, settings.permission_mode)
                && registry
                    .get(&spec.name)
                    .is_some_and(|tool| tool.is_available(&handles.host.platform))
        },
        mcp,
    );
    trogonai_harness_tools::run_script::RunScriptTool::reaching(&reach)
}

/// A registration or terminal-wiring failure only logs; it never stops the
/// turn from running with every other native tool, the same way
/// `trogonai-agent ask`'s `register_shell_tool` treats both failures as warnings rather
/// than as reasons to refuse the whole registry.
fn register_shell_tool<Transport>(registry: &mut Registry, handles: &PromptHandles<Transport>)
where
    Transport: trogonai_harness_host::http::HttpTransport + Clone + 'static,
{
    let mut shell_tool =
        trogonai_harness_tools::shell::ShellTool::new().served_by(Arc::clone(&handles.host.managed_executions));
    if let Some(spool) = session_replay(handles) {
        shell_tool = shell_tool.spilling_replay_to(Arc::new(spool));
    }
    if let Some(login_shell) = &handles.host.login_shell {
        shell_tool = shell_tool.login_shell(login_shell);
    }
    #[cfg(all(unix, not(target_arch = "wasm32")))]
    {
        if let Some(sessions_root) = handles
            .session
            .store
            .as_ref()
            .map(|store| store.root().display_root().to_path_buf())
        {
            #[expect(
                clippy::arc_with_non_send_sync,
                reason = "shell is not Send/Sync, matching every other registry tool on this single-threaded host"
            )]
            let owner =
                Arc::new(handles.session.log.clone()) as Arc<dyn trogonai_harness_tools::shell::TerminalOwnerSession>;
            match trogonai_harness_tools::shell::ShellTerminalSource::new(
                owner,
                sessions_root,
                trogonai_harness_terminal::TransportRole::Acp,
                Arc::clone(&handles.host.tracer),
            ) {
                Ok(source) => {
                    #[expect(
                        clippy::arc_with_non_send_sync,
                        reason = "shell is not Send/Sync, matching every other registry tool on this single-threaded host"
                    )]
                    let source = Arc::new(source);
                    shell_tool = shell_tool.terminal_served_by(source);
                }
                Err(error) => {
                    trogonai_harness_host::trace_log!(handles.host.tracer, "acp", "shell tty unavailable err={error}");
                }
            }
        }
    }
    #[cfg_attr(
        all(unix, not(target_arch = "wasm32")),
        expect(
            clippy::arc_with_non_send_sync,
            reason = "shell is not Send/Sync, matching every other registry tool on this single-threaded host"
        )
    )]
    let shell_session = Arc::new(shell_tool.session());
    #[cfg_attr(
        all(unix, not(target_arch = "wasm32")),
        expect(
            clippy::arc_with_non_send_sync,
            reason = "shell is not Send/Sync, matching every other registry tool on this single-threaded host"
        )
    )]
    let shell_tool = Arc::new(shell_tool);
    if let Err(error) = registry.register(shell_tool) {
        trogonai_harness_host::trace_log!(handles.host.tracer, "acp", "shell tool registration failed err={error}");
    }
    if let Err(error) = registry.register(shell_session) {
        trogonai_harness_host::trace_log!(
            handles.host.tracer,
            "acp",
            "shell_session tool registration failed err={error}"
        );
    }
}

/// Where this turn's commands save their output, so a result's
/// `full_output_handle` is one `read_tool_result` can open.
///
/// `None` when the session has no writable log, or a commit holds it right
/// now; the shell then saves nothing and names no saved output.
fn session_replay<Transport>(
    handles: &PromptHandles<Transport>,
) -> Option<trogonai_harness_tools::session_replay::SessionReplayStore>
where
    Transport: trogonai_harness_host::http::HttpTransport + Clone + 'static,
{
    let mut writable = handles.session.log.try_lock()?;
    trogonai_harness_tools::session_replay::SessionReplayStore::in_session(
        writable.as_mut()?,
        Arc::clone(&handles.host.entropy),
    )
    .ok()
}

/// Whether this connection dispatches provider-executed host tools.
#[must_use]
pub fn host_tool_provider<Transport>(handles: &PromptHandles<Transport>) -> Option<Arc<dyn HostToolExecutor>> {
    handles.connection.borrow().host_tools_manifest.as_ref()?;
    Some(Arc::new(OutboundHostToolExecutor::for_handles(handles)))
}

/// Dispatches one host tool call through the connection's outbound bridge.
pub async fn call_host_tool<Transport>(
    handles: &PromptHandles<Transport>,
    invocation: HostToolInvocation,
) -> ToolOutcome {
    let Some(executor) = host_tool_provider(handles) else {
        return unavailable_host_tool("Host tools are unavailable");
    };
    match executor.call_admitted(invocation).await {
        Ok(outcome) => outcome,
        Err(error) => unavailable_host_tool(&error.to_string()),
    }
}

fn unavailable_host_tool(message: &str) -> ToolOutcome {
    ToolOutcome {
        content: message.to_owned(),
        is_error: true,
        ..ToolOutcome::text("")
    }
}

/// Sends a host tool call to the client and waits for its answer.
struct OutboundHostToolExecutor {
    outbound: Arc<OutboundRequests>,
    writer: SharedWriter,
    session_id: trogonai_harness_types::SessionId,
    cancel_flag: Arc<std::sync::atomic::AtomicBool>,
    cancel_token: trogonai_harness_host::CancelToken,
    hosted: Option<Arc<crate::hosted::HostedTurn>>,
    max_tool_result_bytes: trogonai_harness_tooling::limits::OutputLimit,
}

impl OutboundHostToolExecutor {
    fn for_handles<Transport>(handles: &PromptHandles<Transport>) -> Self {
        Self {
            outbound: Arc::clone(&handles.outbound),
            writer: handles.writer.clone(),
            session_id: handles.session.session_id.clone(),
            cancel_flag: Arc::clone(&handles.session.cancel_flag),
            cancel_token: handles.session.cancel_token.clone(),
            hosted: handles.connection.borrow().hosted.clone(),
            max_tool_result_bytes: handles.session.settings().max_tool_result_bytes,
        }
    }
}

#[async_trait(?Send)]
impl HostToolExecutor for OutboundHostToolExecutor {
    async fn call(
        &self,
        _call_id: &ToolCallId,
        _name: &ToolName,
        _arguments_json: &str,
        _max_result_bytes: usize,
    ) -> Result<ToolOutcome, trogonai_harness_contracts::ToolError> {
        Err(trogonai_harness_contracts::ToolError::Denied(
            "host tool call did not carry admitted turn authority".to_owned(),
        ))
    }

    async fn call_admitted(
        &self,
        invocation: HostToolInvocation,
    ) -> Result<ToolOutcome, trogonai_harness_contracts::ToolError> {
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Err(trogonai_harness_contracts::ToolError::Cancelled);
        }
        if invocation.session_id != self.session_id {
            return Err(trogonai_harness_contracts::ToolError::Denied(
                "Host tool invocation belongs to another session".to_owned(),
            ));
        }

        if let Some(hosted) = &self.hosted {
            self.until_cancelled(self.admit_hosted(hosted, &invocation)).await??;
        }
        let outbound_id = self.outbound.begin(OutboundKind::HostTool).ok_or_else(|| {
            trogonai_harness_contracts::ToolError::Failed("Host tool request limit reached".to_owned())
        })?;

        let result = self
            .dispatch_reserved(
                outbound_id,
                &invocation.call_id,
                &invocation.name,
                &invocation.arguments_json,
                usize::try_from(invocation.max_result_bytes.get()).unwrap_or(usize::MAX),
                &invocation.cancel,
            )
            .await;

        if result.is_err() {
            if self
                .hosted
                .as_ref()
                .and_then(|turn| turn.tool_state.as_ref())
                .is_some_and(|state| state.blocked())
            {
                self.interrupt();
            }
            self.outbound.cancel(outbound_id);
            let _ = self.outbound.await_response(outbound_id, OutboundKind::HostTool).await;
        }

        result
    }
}

/// The `params` object of a host tool request, keys in wire order.
fn tool_call_params(session_id: &str, tool_call_id: &str, name: &str, input: serde_json::Value) -> serde_json::Value {
    let mut params = serde_json::Map::new();
    params.insert("sessionId".to_owned(), serde_json::Value::String(session_id.to_owned()));
    params.insert(
        "toolCallId".to_owned(),
        serde_json::Value::String(tool_call_id.to_owned()),
    );
    params.insert("name".to_owned(), serde_json::Value::String(name.to_owned()));
    params.insert("input".to_owned(), input);
    serde_json::Value::Object(params)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct BatchEntry<'a> {
    tool_call_id: &'a str,
    name: &'a str,
}

impl OutboundHostToolExecutor {
    async fn until_cancelled<T>(&self, pending: impl Future<Output = T>) -> Result<T, ToolError> {
        let pending = std::pin::pin!(pending);
        let cancelled = std::pin::pin!(self.cancel_token.cancelled());
        match select(pending, cancelled).await {
            Either::Left((result, _)) => Ok(result),
            Either::Right(_) => Err(ToolError::Cancelled),
        }
    }

    fn interrupt(&self) -> ToolError {
        self.cancel_flag.store(true, Ordering::SeqCst);
        self.cancel_token.cancel();
        ToolError::Cancelled
    }

    async fn admit_hosted(
        &self,
        hosted: &crate::hosted::HostedTurn,
        invocation: &HostToolInvocation,
    ) -> Result<(), ToolError> {
        let approved = hosted
            .approvals
            .lock()
            .map_err(|_| self.interrupt())?
            .remove(&invocation.call_id)
            .ok_or_else(|| ToolError::Denied("tool call has no single-use permission".into()))?;
        if let Some(reason) = hosted.tool_restriction(&invocation.name) {
            return Err(ToolError::Denied(reason.into()));
        }
        let input: serde_json::Value = serde_json::from_str(&invocation.arguments_json)
            .map_err(|_| ToolError::InvalidArguments("invalid tool input".into()))?;
        let mut params = tool_call_params(
            self.session_id.as_str(),
            invocation.call_id.as_str(),
            invocation.name.as_str(),
            input,
        );
        {
            let calls = hosted.batch.lock().map_err(|_| self.interrupt())?;
            let matches = |call: &trogonai_harness_types::ToolCall| {
                call.id == invocation.call_id
                    && call.name == invocation.name
                    && serde_json::from_str::<serde_json::Value>(&call.arguments_json)
                        .is_ok_and(|raw| raw == params["input"])
            };
            if !matches(&approved) || !calls.iter().any(matches) {
                return Err(ToolError::Denied("tool call does not match this model response".into()));
            }
            let batch: Vec<_> = calls
                .iter()
                .map(|call| BatchEntry {
                    tool_call_id: call.id.as_str(),
                    name: call.name.as_str(),
                })
                .collect();
            params["batch"] = serde_json::to_value(batch).map_err(|_| self.interrupt())?;
        }
        let messages = checkpoint(
            &self.outbound,
            &self.writer,
            &self.cancel_flag,
            Checkpoint::BeforeTool,
            params,
            Some(hosted),
        )
        .await
        .ok_or_else(|| self.interrupt())?;
        if !messages.is_empty()
            && let Some(state) = &hosted.tool_state
        {
            state.supersede();
        }
        hosted
            .corrections
            .lock()
            .map_err(|_| self.interrupt())?
            .extend(messages);
        if let Some(reason) = hosted.tool_restriction(&invocation.name) {
            return Err(ToolError::Denied(reason.into()));
        }
        if self.cancel_flag.load(Ordering::SeqCst) || invocation.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        Ok(())
    }

    async fn dispatch_reserved(
        &self,
        outbound_id: u64,
        call_id: &ToolCallId,
        name: &ToolName,
        arguments_json: &str,
        max_result_bytes: usize,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<ToolOutcome, trogonai_harness_contracts::ToolError> {
        let input = serde_json::from_str::<serde_json::Value>(arguments_json)
            .unwrap_or_else(|_| serde_json::Value::String(arguments_json.to_owned()));
        let params = tool_call_params(self.session_id.as_str(), call_id.as_str(), name.as_str(), input);
        let dispatch = match self.hosted.as_ref().and_then(|turn| turn.tool_state.as_ref()) {
            Some(state) => Some(state.dispatch(call_id, name).ok_or_else(|| self.interrupt())?),
            None => None,
        };
        self.writer
            .lock()
            .write_request(
                &RequestId::Integer(i64::try_from(outbound_id).unwrap_or(i64::MAX)),
                crate::wire::TOOL_CALL_METHOD,
                &params,
            )
            .map_err(|error| trogonai_harness_contracts::ToolError::Failed(error.to_owned()))?;

        let pending = self.outbound.await_response(outbound_id, OutboundKind::HostTool);
        let response = if self.hosted.is_some() {
            self.until_cancelled(pending).await?
        } else {
            pending.await
        };
        let Some(response) = response else {
            return Err(trogonai_harness_contracts::ToolError::Failed(
                "Host tool request failed".to_owned(),
            ));
        };

        if self.cancel_flag.load(Ordering::SeqCst) {
            return Err(trogonai_harness_contracts::ToolError::Cancelled);
        }
        if response.cancelled {
            cancel.cancel();
            return Err(trogonai_harness_contracts::ToolError::Cancelled);
        }
        if response.error_json.is_some() {
            return Err(trogonai_harness_contracts::ToolError::Failed(
                "Host tool failed".to_owned(),
            ));
        }
        let Some(raw) = response.result_json else {
            return Err(trogonai_harness_contracts::ToolError::Failed(
                "Host tool returned no result".to_owned(),
            ));
        };

        if self.hosted.is_some()
            && ["terminal", "isError"]
                .iter()
                .any(|field| raw.get(field).is_some_and(|v| !v.is_boolean()))
        {
            return Err(ToolError::Failed("Host tool status must be a boolean".into()));
        }
        let outcome = parse_host_tool_result(
            &raw,
            call_id,
            max_result_bytes.min(self.max_tool_result_bytes.max_bytes),
            if self.hosted.is_some() {
                RichTextOverflow::Reject
            } else {
                RichTextOverflow::Truncate
            },
        )?;
        let terminal = raw["terminal"] == true && !outcome.is_error;
        if dispatch.is_some() && !recognized_result(&raw, &outcome) {
            return Err(self.interrupt());
        }
        if let Some(hosted) = &self.hosted
            && terminal
        {
            let mut result = Message::tool_result(call_id.clone(), name.clone(), &outcome.content, ToolStatus::Success);
            if !outcome.images.is_empty() {
                let size = outcome.content.len();
                result =
                    result.remembering(ToolResultMemory::inline(size, size, false).carrying(outcome.images.clone()));
            }
            *hosted.terminal_result.lock().map_err(|_| self.interrupt())? = Some(result);
        }
        if let Some(dispatch) = dispatch {
            dispatch.settle(outcome.is_error, terminal);
        }
        if let Some(hosted) = &self.hosted
            && terminal
        {
            hosted.completed.store(true, Ordering::SeqCst);
            self.cancel_token.cancel();
        }
        Ok(outcome)
    }
}

fn recognized_result(raw: &serde_json::Value, outcome: &ToolOutcome) -> bool {
    let Some(object) = raw.as_object() else { return false };
    if object.keys().any(|field| {
        !matches!(
            field.as_str(),
            "toolCallId" | "content" | "contentType" | "terminal" | "isError"
        )
    }) || (outcome.is_error && raw["terminal"] == true)
    {
        return false;
    }
    match object.get("contentType") {
        None => true,
        Some(kind) if kind == "text" => true,
        Some(kind) if kind == "rich" => {
            // The legacy decoder omits unsupported images. A receipt must cover the entire result.
            raw["content"]
                .as_str()
                .filter(|text| trogonai_harness_types::json::is_strict_document(text))
                .and_then(|text| serde_json::from_str::<serde_json::Value>(text).ok())
                .is_some_and(|rich| {
                    rich["images"]
                        .as_array()
                        .is_some_and(|images| images.len() == outcome.images.len())
                })
        }
        _ => false,
    }
}

fn parse_host_tool_result(
    value: &serde_json::Value,
    expected_call_id: &ToolCallId,
    max_result_bytes: usize,
    rich_text_overflow: RichTextOverflow,
) -> Result<ToolOutcome, trogonai_harness_contracts::ToolError> {
    let object = value.as_object().ok_or_else(|| {
        trogonai_harness_contracts::ToolError::Failed("Host tool returned an invalid result".to_owned())
    })?;
    let answered_call_id = object
        .get("toolCallId")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    bind_result_to_call(expected_call_id, answered_call_id)
        .map_err(|error| trogonai_harness_contracts::ToolError::Failed(error.to_string()))?;
    let content = object.get("content").ok_or_else(|| {
        trogonai_harness_contracts::ToolError::Failed("Host tool returned an invalid result".to_owned())
    })?;
    let is_error = object
        .get("isError")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);

    if let Some(text) = content.as_str() {
        if let Some(kind) = object.get("contentType").and_then(serde_json::Value::as_str)
            && kind == "rich"
        {
            return parse_rich_result_with_policy(
                text,
                trogonai_harness_tooling::limits::OutputLimit {
                    max_bytes: max_result_bytes,
                },
                is_error,
                rich_text_overflow,
            )
            .map_err(|error| trogonai_harness_contracts::ToolError::Failed(error.to_string()));
        }
        if text.len() > max_result_bytes {
            return Err(trogonai_harness_contracts::ToolError::Failed(
                "Host tool result exceeded the configured limit".to_owned(),
            ));
        }
        return Ok(ToolOutcome {
            content: text.to_owned(),
            is_error,
            ..ToolOutcome::text("")
        });
    }

    Err(trogonai_harness_contracts::ToolError::Failed(
        "Host tool returned an invalid result".to_owned(),
    ))
}

#[cfg(test)]
mod hosted_tests;
#[cfg(test)]
mod tests;
