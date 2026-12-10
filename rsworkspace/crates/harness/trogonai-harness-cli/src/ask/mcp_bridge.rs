//! MCP tool execution and command-output relay for `trogonai-agent ask`.
//!
//! Permission checks inspect completed discovery without forcing a connection: a question asked
//! mid-turn must not wait on dormant servers. Execution forwards activate the MCP runtime before
//! calling it.
//!
//! A runtime lease pairs servers with the subscriptions returned by `connect_all_controlled`,
//! aligned by configured-server index. `WatchedServer::pair` preserves that alignment. Headless ask
//! drops subscriptions at the lease boundary when it has no per-server store; ACP preparation
//! installs them through `LiveMcp::new`.

#![expect(
    dead_code,
    reason = "landed ahead of tool_world.rs's caller, per this port's standing \
              landing-order convention; wiring the caller is a separate, later step"
)]

mod constants;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::num::NonZeroU64;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use trogonai_harness_agent::tool_presentation::ToolLifecycleSink;
use trogonai_harness_agent::worker_runtime::{TurnSignals, WorkerRuntime};
use trogonai_harness_host::standard_input::StandardInput;
use trogonai_harness_host::{CancelToken, Clock, Environment, Host, HttpTransport, Timer, Tracer, UrlOpener};
use trogonai_harness_mcp::call_result::{CallResult, InputOrigin, InputRequired};
use trogonai_harness_mcp::elicitation::{Capabilities as ElicitationCapabilities, LegacyUrlRetryDecision};
use trogonai_harness_mcp::elicitation_interaction::{
    self, Browser, BrowserError, Options as ElicitationOptions, QuestionError, Questioner,
};
use trogonai_harness_mcp::features::{completion, prompts, resources};
use trogonai_harness_mcp::legacy_url_interaction::{FeatureInteraction, Interaction, InteractionError, Requested};
use trogonai_harness_mcp::legacy_url_registry::{
    LegacyUrlRegistry, RegisterError, RuntimeStatus, SourceIdentity, SourceWitness, Waiters, WitnessCheck,
};
use trogonai_harness_mcp::runtime::{
    Access, CallMeta, CallOptions, DefinitionSnapshot, DirectorySearch, DirectoryServer, DirectoryTool,
    DynamicToolAdmission, DynamicToolCaller, DynamicToolCatalog, DynamicToolDirectory, FeatureCallOptions,
    FeatureRequest, FeatureResult, InputResponder, RuntimeError, SearchResult, SelectedTool, ToolSchemaResult,
    ValidationResult,
};
use trogonai_harness_mcp::server_runtime::authentication_notice::GuidancePolicy;
use trogonai_harness_mcp::server_runtime::catalog::DiscoveryState;
use trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer;
use trogonai_harness_mcp::server_runtime::discovery_pass::{DeferredHaltedError, DiscoveryRun};
use trogonai_harness_mcp::server_runtime::feature_call::LegacyUrlAsk;
use trogonai_harness_mcp::server_runtime::feature_catalog_refresh::FeatureLimits;
use trogonai_harness_mcp::server_runtime::legacy_elicitation::LegacyElicitationHost;
use trogonai_harness_mcp::server_runtime::lookup::{Reach, has_tool_where, lookup_tool};
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_mcp::server_runtime::tool_definition_snapshot::snapshot_tool_definition;
use trogonai_harness_mcp::server_runtime::tool_queries::{
    QueryError, SchemaBounds, SearchBounds, SearchRequest, ToolQuery, directory_describe, directory_search,
    directory_servers, search_tools, tool_schema_json_by_name, upfront_tools, validate_tool_arguments_by_name,
};
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_mcp::tool_subscription::NotificationSource;
use trogonai_harness_permissions::PermissionRuleSet;
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::mcp_feature_run::{FeatureRun, FeatureRunError, call_feature_for_model};
use trogonai_harness_tooling::mcp_tool_run::{LegacyUrlToolAsk, ToolRun, ToolRunError, call_advertised_tool_by_name};
use trogonai_harness_types::question::QuestionBatchEntry;
use trogonai_harness_types::{McpToolBinding, ToolLifecycleEvent, ToolLifecycleId};

use futures_util::future::{self, Either};

use super::bridge::{
    ask_awake_millis, map_terminal_answer, read_owned_stdin_line, wait_for_ask_abandonment, write_question_prompt,
};
use super::mcp_runtime_adapter::{self, NO_READER_FINISH, RuleRevocation};
use super::mcp_seams::AskMcpSeams;
use super::run::{AskContext, OutputMode, WriteFn};
use constants::LEASE_POLL;
use trogonai_harness_config::context_limits::Name as LimitName;
use trogonai_harness_mcp::menu_preview::MenuPreview;
use trogonai_harness_mcp::server_runtime::authentication_notice::GuidanceSurface;
use trogonai_harness_mcp::server_runtime::feature_operations::{FeatureOperation, get_prompt, read_resource};
use trogonai_harness_mcp::server_runtime::feature_queries::{
    FeatureQuery, ResourceListing, list_prompts, list_resources,
};

/// Host seams needed to call one tool on the interactive application's live
/// MCP runtime.
pub struct LiveMcpCall<'call> {
    /// The live runtime cell.
    pub runtime: &'call Arc<Mutex<Option<McpRuntime>>>,
    /// Leases and credential seams for the call.
    pub seams: &'call AskMcpSeams,
    /// Stops the call.
    pub cancel: &'call trogonai_harness_host::CancelToken,
    /// Environment a stdio server is started with.
    pub environment: &'call dyn trogonai_harness_host::Environment,
    /// The host the call runs over.
    pub host: &'call trogonai_harness_host::Host,
    /// Clock for the call.
    pub clock: &'call dyn trogonai_harness_host::Clock,
    /// Timer for the call.
    pub timer: &'call dyn trogonai_harness_host::Timer,
    /// Traces the call.
    pub tracer: &'call trogonai_harness_host::Tracer,
    /// The version trogonai names itself by in the handshake.
    pub app_version: &'call str,
    /// Where an MCP server's questions are raised, and how the surface that
    /// shows them is told to look again.
    pub worker: &'call Mutex<WorkerRuntime>,
    /// Asks the UI to draw a frame after a question is raised or progress is reported.
    pub wake_ui: &'call dyn Fn(),
    /// The tool call that progress updates are reported against, if any.
    pub lifecycle_id: Option<&'call ToolLifecycleId>,
    /// What the request's `_meta` says about the calling tool call.
    pub meta: CallMeta<'call>,
}

/// Host seams used to prepare an MCP runtime before publication.
pub struct LiveMcpConnect<'call> {
    /// Leases and credential seams for the connect.
    pub seams: &'call AskMcpSeams,
    /// Stops the connect.
    pub cancel: &'call trogonai_harness_host::CancelToken,
    /// Environment a stdio server is started with.
    pub environment: &'call dyn trogonai_harness_host::Environment,
    /// The host the connect runs over.
    pub host: &'call trogonai_harness_host::Host,
    /// Clock for the connect.
    pub clock: &'call dyn trogonai_harness_host::Clock,
    /// Timer for the connect.
    pub timer: &'call dyn trogonai_harness_host::Timer,
    /// Traces the connect.
    pub tracer: &'call trogonai_harness_host::Tracer,
    /// The version trogonai names itself by in the handshake.
    pub app_version: &'call str,
}

/// Calls one published MCP tool from the native interactive application.
pub struct NativeLiveMcpCaller {
    /// The live runtime cell.
    pub runtime: Arc<Mutex<Option<McpRuntime>>>,
    /// Leases and credential seams for each call.
    pub seams: Rc<AskMcpSeams>,
    /// Stops a call.
    pub cancel: CancelToken,
    /// Environment a stdio server is started with.
    pub environment: Arc<dyn Environment>,
    /// The host a call runs over.
    pub host: Host,
    /// Clock for each call.
    pub clock: Arc<dyn Clock>,
    /// Timer for each call.
    pub timer: Arc<dyn Timer>,
    /// Traces each call.
    pub tracer: Arc<Tracer>,
    /// The version trogonai names itself by in the handshake.
    pub app_version: String,
    /// Most bytes one tool result may carry.
    pub max_result_bytes: usize,
    /// Where an MCP server's questions are raised.
    pub worker: Arc<Mutex<WorkerRuntime>>,
    /// Asks the UI to draw a frame after a question is raised or progress is reported.
    pub wake_ui: Arc<dyn Fn() + Send + Sync>,
    /// The tool binding the model was advertised, if any.
    pub advertised: Option<McpToolBinding>,
    /// The tool call that progress updates are reported against, if any.
    pub lifecycle_id: Option<ToolLifecycleId>,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for NativeLiveMcpCaller {
    async fn call(&self, name: &str, arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.call_live(name, arguments_json, CallMeta::default()).await
    }

    async fn call_with_meta(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        match access {
            Access::Unrestricted => self.call_live(name, arguments_json, meta).await,
            Access::Disabled | Access::Scoped(_) => self.call_with_access(name, arguments_json, access).await,
        }
    }
}

impl NativeLiveMcpCaller {
    async fn call_live(
        &self,
        name: &str,
        arguments_json: &str,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        call_live_mcp_tool(
            LiveMcpCall {
                runtime: &self.runtime,
                seams: self.seams.as_ref(),
                cancel: &self.cancel,
                environment: self.environment.as_ref(),
                host: &self.host,
                clock: self.clock.as_ref(),
                timer: self.timer.as_ref(),
                tracer: &self.tracer,
                app_version: &self.app_version,
                worker: &self.worker,
                wake_ui: self.wake_ui.as_ref(),
                lifecycle_id: self.lifecycle_id.as_ref(),
                meta,
            },
            name,
            self.advertised,
            arguments_json,
            OutputLimit {
                max_bytes: self.max_result_bytes,
            },
        )
        .await
        .map_err(|error| tool_call_runtime_error(name, error))
    }
}

/// Calls one published MCP tool from a headless `trogonai-agent ask` run, the same way
/// [`NativeLiveMcpCaller`] does for the native interactive application.
///
/// [`mcp_call_tool`] takes an explicit [`CallOptions`] because it has no
/// `Default`; a headless call has no in-flight cancel flag, progress sink,
/// input responder or continuation of its own, and no access restriction
/// narrower than what the turn already granted, so every field is the same
/// "nothing further to add" value [`NativeLiveMcpCaller`]'s own
/// `call_live_mcp_tool` gets for free from not taking a `CallOptions` at all.
pub(crate) struct HeadlessMcpCaller {
    pub(crate) seams: HeadlessMcpCallSeams,
    pub(crate) max_result_bytes: usize,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for HeadlessMcpCaller {
    async fn call(&self, name: &str, arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.call_with_access(name, arguments_json, Access::Unrestricted).await
    }

    async fn call_with_access(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        self.call_with_meta(name, arguments_json, access, CallMeta::default())
            .await
    }

    async fn call_with_meta(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        mcp_call_tool(
            &self.seams,
            name,
            self.seams.selected_dynamic_mcp_tools.advertised(name),
            arguments_json,
            OutputLimit {
                max_bytes: self.max_result_bytes,
            },
            CallOptions {
                requests: None,
                cancel_flag: None,
                progress: None,
                input_responder: None,
                continuation: None,
                access,
                meta,
            },
        )
        .await
        .map_err(|error| tool_call_runtime_error(name, error))
    }
}

fn tool_call_runtime_error(name: &str, error: AskMcpError<ToolRunError>) -> RuntimeError {
    match error {
        AskMcpError::Query(ToolRunError::Request(trogonai_harness_mcp::stdio::RequestError::TimedOut)) => {
            RuntimeError::failed(format!(
                "MCP tool '{name}' timed out: its server did not answer within its operation timeout. Raise operation_timeout_ms for this server in its MCP config if it needs longer."
            ))
        }
        other => RuntimeError::failed(format!("{other:?}")),
    }
}

/// The dynamic MCP tool names a headless run has selected so far.
///
/// Shared by clone between [`HeadlessMcpCatalog`], which records a name as
/// `capability_search` or `mcp_select_tool` hands it to the model, and
/// [`HeadlessMcpAdmission`], which answers the permission ladder's
/// availability question out of it. Both are built from the same
/// [`AskContext`] through [`HeadlessMcpCallSeams::from_ctx`], so both see one
/// set per run without either construction site naming it.
#[derive(Clone, Default)]
pub(crate) struct SelectedDynamicMcpTools(Rc<RefCell<HashMap<String, Option<McpToolBinding>>>>);

impl SelectedDynamicMcpTools {
    fn record(&self, name: &str) {
        self.0.borrow_mut().entry(name.to_owned()).or_default();
    }

    fn record_advertised(&self, name: &str, binding: Option<McpToolBinding>) {
        self.0.borrow_mut().insert(name.to_owned(), binding);
    }

    fn contains(&self, name: &str) -> bool {
        self.0.borrow().contains_key(name)
    }

    fn advertised(&self, name: &str) -> Option<McpToolBinding> {
        self.0.borrow().get(name).copied().flatten()
    }
}

pub(crate) struct HeadlessMcpAdmission {
    pub(crate) seams: HeadlessMcpCallSeams,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolAdmission for HeadlessMcpAdmission {
    async fn has(&self, name: &str, access: Access<'_>) -> bool {
        mcp_has_tool_in(&self.seams.mcp, name, access).await
    }

    async fn validate(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        let answer = mcp_validate_tool_headless(&self.seams, name, arguments_json, access).await;
        answer.map_err(|error| RuntimeError::failed(format!("{error:?}")))
    }
}

/// Which dynamic MCP tools this run has selected, read as a
/// [`trogonai_harness_tooling::call_target::DynamicToolCatalog`] so the permission ladder
/// can ask the availability question too.
///
/// Before this impl, [`CallJudgement.dynamic`](trogonai_harness_tooling::call_target::CallJudgement::dynamic)
/// on the headless `ask` path was [`trogonai_harness_tooling::call_target::NoDynamicTools`],
/// which answers every name `false` unconditionally. A name the model reached
/// through `capability_search`/`mcp_select_tool` is never in the static
/// [`trogonai_harness_tooling::Registry`], so `CallJudgement::name_or_command_target` fell
/// through to that stub, and `ResolvedAdmission::outcome`'s
/// `!is_registered() && !dynamic && !runs_command` branch treated the call as
/// though nothing about it were dynamic at all: not denied, not asked,
/// admitted as [`trogonai_harness_tooling::command_admission::ToolExecutionAuthority::Ordinary`]
/// with the whole rule-matching ladder skipped.
///
/// What is asked here is selection, not existence, matching `entry/mod.rs`'s `InteractiveDynamicTools`, which answers membership in the interactive turn's advertised set. [`Self::has`] still answers existence for the dispatch already in flight, which is a different question asked at a different point in the turn.
#[async_trait::async_trait(?Send)]
impl trogonai_harness_tooling::call_target::DynamicToolCatalog for HeadlessMcpAdmission {
    async fn is_available(&self, name: &trogonai_harness_types::ToolName) -> bool {
        self.seams.selected_dynamic_mcp_tools.contains(name.as_str())
    }
}

/// Backs `capability_search` and `mcp_select_tool` for a headless `trogonai-agent ask`
/// run, over [`mcp_search_tools_headless`]/[`mcp_tool_schema_json_headless`].
///
/// A genuine [`AskMcpError::Query`] is the runtime actually failing, and is reported as such through [`RuntimeError::failed`], the same mapping [`HeadlessMcpCaller`]/[`HeadlessMcpAdmission`] use.
///
/// `cancel: Option<&CancelToken>` is unused: every other headless adapter in
/// this module reads cancellation off its own [`HeadlessMcpCallSeams`]
/// rather than a per-call token, and `trogonai_harness_tooling::mcp_dispatch::run_search`/
/// `run_select` -- the only production callers of [`DynamicToolCatalog`] --
/// always pass `None` here today, a gap their own doc comment already names
/// as pre-existing and out of scope for this adapter to paper over.
pub(crate) struct HeadlessMcpCatalog {
    pub(crate) seams: HeadlessMcpCallSeams,
}

impl HeadlessMcpCatalog {
    fn no_runtime_search() -> SearchResult {
        SearchResult {
            model_output: trogonai_harness_tooling::mcp_dispatch_args::NO_MCP_RUNTIME.to_owned(),
            notice: None,
            selected_tools: Vec::new(),
        }
    }
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for HeadlessMcpCatalog {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        let limits = &self.seams.context_limits;
        match mcp_search_tools_headless(
            &self.seams,
            SearchRequest { text: query, limit },
            SearchBounds {
                description: ContextBound {
                    effective_bytes: limits.get(LimitName::McpDescriptionBytes).effective_bytes(),
                    source: limits.get(LimitName::McpDescriptionBytes).source.label(),
                },
                result: ContextBound {
                    effective_bytes: limits.get(LimitName::McpSearchResultBytes).effective_bytes(),
                    source: limits.get(LimitName::McpSearchResultBytes).source.label(),
                },
            },
            access,
        )
        .await
        {
            Ok(found) => {
                for selected in &found.selected_tools {
                    self.seams
                        .selected_dynamic_mcp_tools
                        .record_advertised(&selected.name, selected.mcp_binding);
                }
                Ok(found)
            }
            Err(AskMcpError::NoRuntime | AskMcpError::Retired | AskMcpError::UnknownServer) => {
                Ok(Self::no_runtime_search())
            }
            Err(AskMcpError::Query(error)) => Err(RuntimeError::failed(format!("{error:?}"))),
        }
    }

    async fn nearest(&self, name: &str, access: Access<'_>) -> Vec<String> {
        let directory = HeadlessMcpDirectory {
            seams: self.seams.clone(),
        };
        trogonai_harness_mcp::runtime::nearest_tools(&directory, name, access).await
    }

    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        _cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        let limits = &self.seams.context_limits;
        match mcp_tool_schema_json_headless(
            &self.seams,
            name,
            SchemaBounds {
                instructions: ContextBound {
                    effective_bytes: limits.get(LimitName::McpServerInstructionsBytes).effective_bytes(),
                    source: limits.get(LimitName::McpServerInstructionsBytes).source.label(),
                },
                schema: ContextBound {
                    effective_bytes: limits.get(LimitName::McpSelectedSchemaBytes).effective_bytes(),
                    source: limits.get(LimitName::McpSelectedSchemaBytes).source.label(),
                },
            },
            access,
        )
        .await
        {
            Ok(schema) => {
                if let Some(ToolSchemaResult::Selected(payload)) = &schema {
                    self.seams
                        .selected_dynamic_mcp_tools
                        .record_advertised(name, payload.binding);
                }
                Ok(schema)
            }
            Err(AskMcpError::NoRuntime | AskMcpError::Retired | AskMcpError::UnknownServer) => Ok(None),
            Err(AskMcpError::Query(error)) => Err(RuntimeError::failed(format!("{error:?}"))),
        }
    }
}

/// Puts an MCP server's form questions to whoever is at the interactive
/// surface, and opens its URLs through the host.
struct LiveHostInputResponder<'a> {
    urls: &'a dyn UrlOpener,
    questions: NativeWorkerQuestioner<'a>,
}

struct LiveHostBrowser<'a> {
    urls: &'a dyn UrlOpener,
}

/// Raises an MCP server's questions on the interactive application's question
/// prompt and waits for the answer typed there.
///
/// The worker owns the pending batch; the UI thread polls it onto the footer
/// panel, so waking the UI after the batch lands is what puts the panel on
/// screen. On abandonment the batch is withdrawn here rather than left for the
/// UI to find, so the panel comes down on the next poll instead of outliving
/// the question.
struct NativeWorkerQuestioner<'a> {
    worker: &'a Mutex<WorkerRuntime>,
    wake_ui: &'a dyn Fn(),
    clock: &'a dyn Clock,
    timer: &'a dyn Timer,
    tracer: &'a Tracer,
    cancel: &'a CancelToken,
}

type NativeQuestionAnswerFuture<'a> = Pin<Box<dyn Future<Output = Option<Vec<String>>> + 'a>>;

struct NativeQuestionWait<'a> {
    answer: Option<NativeQuestionAnswerFuture<'a>>,
    worker: &'a Mutex<WorkerRuntime>,
    wake_ui: &'a dyn Fn(),
}

impl Future for NativeQuestionWait<'_> {
    type Output = Option<Vec<String>>;

    #[expect(
        clippy::expect_used,
        reason = "the answer is set when the wait is built and only taken in `drop`, so every poll finds it"
    )]
    fn poll(mut self: Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Self::Output> {
        self.answer
            .as_mut()
            .expect("the question is still waiting")
            .as_mut()
            .poll(cx)
    }
}

impl Drop for NativeQuestionWait<'_> {
    fn drop(&mut self) {
        self.answer.take();
        if self
            .worker
            .lock()
            .is_ok_and(|mut worker| worker.reap_abandoned_question_batch())
        {
            (self.wake_ui)();
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Questioner for NativeWorkerQuestioner<'_> {
    async fn ask(
        &self,
        entries: &[QuestionBatchEntry],
        deadline_ms: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<Vec<String>>, QuestionError> {
        let asked = {
            let mut worker = self.worker.lock().map_err(|_| QuestionError::Failed)?;
            worker.ask_mcp_elicitation(entries.to_vec(), self.tracer)
        };
        (self.wake_ui)();
        let answers = Box::pin(NativeQuestionWait {
            answer: Some(Box::pin(asked.answers())),
            worker: self.worker,
            wake_ui: self.wake_ui,
        });
        let abandonment = Box::pin(wait_for_ask_abandonment(
            deadline_ms,
            cancel,
            || self.cancel.is_cancelled(),
            self.clock,
            self.timer,
        ));
        match future::select(answers, abandonment).await {
            Either::Left((answers, _)) => Ok(answers),
            Either::Right(((), answers)) => {
                drop(answers);
                let timed_out = ask_awake_millis(self.clock) >= deadline_ms;
                if timed_out {
                    Err(QuestionError::TimedOut)
                } else {
                    Ok(None)
                }
            }
        }
    }
}

#[async_trait::async_trait(?Send)]
impl Browser for LiveHostBrowser<'_> {
    async fn open(&self, url: &str) -> Result<bool, BrowserError> {
        Ok(self.urls.open(url).await)
    }
}

#[async_trait::async_trait(?Send)]
impl InputResponder for LiveHostInputResponder<'_> {
    fn capabilities(&self) -> ElicitationCapabilities {
        ElicitationCapabilities { form: true, url: true }
    }

    fn legacy_url_manual_completion(&self) -> bool {
        true
    }

    async fn respond(&self, origin: &InputOrigin<'_>, required: &InputRequired) -> Result<String, RuntimeError> {
        let browser = LiveHostBrowser { urls: self.urls };
        let options = ElicitationOptions::new(&self.questions, &browser, self.capabilities());
        elicitation_interaction::respond(origin, required, options)
            .await
            .map_err(|error| RuntimeError::failed(error.to_string()))
    }
}

/// # Errors
pub(crate) fn on_command_output_chunk<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    chunk: &str,
) -> io::Result<()> {
    on_command_output_chunk_in(ctx.output_mode, &ctx.deps.write_stderr, chunk)
}

fn on_command_output_chunk_in(output_mode: OutputMode, write_stderr: &WriteFn, chunk: &str) -> io::Result<()> {
    if output_mode.is_terminal() {
        return Ok(());
    }
    write_stderr(chunk)
}

pub(crate) fn on_mcp_progress<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    lifecycle_id: &ToolLifecycleId,
    text: &str,
) {
    let _ = ctx.push(ToolLifecycleEvent::Progress {
        id: lifecycle_id.clone(),
        text: text.to_owned(),
    });
}

/// As described in this module's own doc comment, `activateAskMcp`'s `connectDeferredForAsk` call is not yet reachable from [`AskContext`], so this reads [`AskContext::mcp`]'s current snapshot instead of forcing a connect first, matching `AskSubagentAuthority::resolve`'s precedent (`crate::ask::bridge`). A session with no runtime yet, or no servers, answers `false`, exactly as `hasToolWithAccess` would for an empty catalog.
pub(crate) async fn mcp_has_tool<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    name: &str,
    access: Access<'_>,
) -> bool {
    mcp_has_tool_in(&ctx.mcp, name, access).await
}

async fn mcp_has_tool_in(mcp: &Arc<Mutex<Option<McpRuntime>>>, name: &str, access: Access<'_>) -> bool {
    // `has_tool_where`'s own doc comment sanctions this split: a caller
    // holding its servers behind a lock it must not hold across an await
    // passes a closure over a snapshot taken before the await instead of the
    // servers themselves, so the `RefCell` borrow ends here rather than
    // spanning the two authority checks below.
    let Some((tool_found, generation, discovering)) = mcp
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map(|runtime| {
            let discovering = runtime.is_discovering();
            let tool_found = lookup_tool(&runtime.servers, name, Reach::Callable, discovering).is_some();
            (tool_found, runtime.generation().get(), discovering)
        })
    else {
        return false;
    };
    has_tool_where(|_| tool_found, name, access, generation, discovering).await
}

/// Whether a lease took the whole runtime or one server of it.
#[derive(Clone, Copy)]
enum McpLeaseScope {
    Runtime,
    Server,
}

/// A runtime, or one server of it, taken out of [`AskContext::mcp`] for the length of
/// one call and put back on drop.
///
/// Named and shaped after [`trogonai_harness_acp::session_mcp::WatchedLease`], which solves
/// the same problem for the ACP surface: the servers and the runtime have to
/// come apart for a query to run and go back together afterwards, and the
/// only safe place to put the reassembly is a `Drop`, so no early return can
/// leave the session with no servers.
pub struct AskMcpLease<'cell> {
    cell: &'cell Arc<Mutex<Option<McpRuntime>>>,
    seams: &'cell AskMcpSeams,
    cancel: &'cell CancelToken,
    runtime: Option<McpRuntime>,
    watched: Vec<WatchedServer<'static>>,
    scope: McpLeaseScope,
}

/// Where a runtime stood when a call took it, read once.
///
/// A lease holds the runtime exclusively, so reading them once up front is what lets the
/// servers be moved out for the query that follows.
struct AskRuntimeMoment {
    generation: u64,
    discovering: bool,
    elicitation: trogonai_harness_mcp::elicitation::Capabilities,
    legacy_url_generation: u64,
    retiring: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

struct AskElicitationHost<'call> {
    moment: &'call AskRuntimeMoment,
    registry: &'call Mutex<LegacyUrlRegistry>,
    source: RefCell<Option<SourceWitness>>,
    clock: &'call dyn Clock,
    tracer: &'call Tracer,
}

impl AskElicitationHost<'_> {
    fn registry(&self) -> std::sync::MutexGuard<'_, LegacyUrlRegistry> {
        self.registry.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn status(&self) -> RuntimeStatus {
        RuntimeStatus {
            discovering: self.moment.discovering,
            retiring: self.moment.retiring.load(Ordering::Acquire),
            legacy_url_generation: self.url_runtime_generation(),
        }
    }
}

impl LegacyElicitationHost for AskElicitationHost<'_> {
    fn observe_source(&self, server: &McpServer, client_generation: u64) {
        *self.source.borrow_mut() = Some(SourceWitness::for_call(server, client_generation));
    }

    fn legacy_elicitation_capabilities(&self) -> ElicitationCapabilities {
        ElicitationCapabilities {
            form: self.moment.elicitation.form,
            url: self.moment.elicitation.url && self.moment.legacy_url_generation != 0,
        }
    }

    fn url_runtime_generation(&self) -> u64 {
        self.moment.legacy_url_generation
    }

    fn retirement_flag(&self) -> &AtomicBool {
        self.moment.retiring.as_ref()
    }

    fn begin_completion_window(
        &self,
        source: &NotificationSource<'_>,
        runtime_generation: u64,
    ) -> Result<u64, RegisterError> {
        if self.moment.legacy_url_generation == 0 {
            return Err(RegisterError::Cancelled);
        }
        self.registry().begin_window(&WitnessCheck {
            status: self.status(),
            witness: self.source.borrow().as_ref(),
            identity: SourceIdentity {
                source: *source,
                runtime_generation,
            },
        })
    }

    fn end_completion_window(&self, source: &NotificationSource<'_>, runtime_generation: u64, window: u64) {
        self.registry().end_window(
            &SourceIdentity {
                source: *source,
                runtime_generation,
            },
            window,
            self.tracer,
        );
    }

    fn register_completion_candidates(
        &self,
        source: &NotificationSource<'_>,
        runtime_generation: u64,
        window: Option<u64>,
        ids: &[&str],
    ) -> Result<(), RegisterError> {
        if self.moment.legacy_url_generation == 0 {
            return Err(RegisterError::Cancelled);
        }
        self.registry().register_candidates(
            &WitnessCheck {
                status: self.status(),
                witness: self.source.borrow().as_ref(),
                identity: SourceIdentity {
                    source: *source,
                    runtime_generation,
                },
            },
            window,
            ids,
            trogonai_harness_mcp::stdio::elapsed_millis(self.clock),
            self.tracer,
        )
    }

    fn register_completion_waiter<'wait>(
        &self,
        waiters: &mut Waiters<'wait>,
        waiter: trogonai_harness_mcp::legacy_url_completion::Waiter<'wait>,
        server: &McpServer,
    ) -> Result<trogonai_harness_mcp::legacy_url_registry::WaiterToken, RegisterError> {
        if self.moment.legacy_url_generation == 0 {
            return Err(RegisterError::Cancelled);
        }
        self.registry().register_current_waiter(
            waiters,
            waiter,
            self.status(),
            Some(server),
            trogonai_harness_mcp::stdio::elapsed_millis(self.clock),
        )
    }

    fn route_completion_notification(&self, source: &NotificationSource<'_>, notification: &serde_json::Value) {
        self.route_completion_to_waiters(source, notification, &mut Waiters::new());
    }

    fn route_completion_to_waiters(
        &self,
        source: &NotificationSource<'_>,
        notification: &serde_json::Value,
        waiters: &mut Waiters<'_>,
    ) {
        trogonai_harness_mcp::server_runtime::legacy_completion_routing::route_completion(
            &mut trogonai_harness_mcp::server_runtime::legacy_completion_routing::LegacyUrlTracking {
                registry: &mut self.registry(),
                waiters,
                sink: None,
            },
            &WitnessCheck {
                status: self.status(),
                witness: self.source.borrow().as_ref(),
                identity: SourceIdentity {
                    source: *source,
                    runtime_generation: self.url_runtime_generation(),
                },
            },
            notification,
            trogonai_harness_mcp::stdio::elapsed_millis(self.clock),
            self.tracer,
        );
    }
}

/// What a call waiting for a borrowed server waits with.
#[derive(Clone, Copy)]
struct LeaseWait<'call> {
    /// How the wait is paced.
    timer: &'call dyn trogonai_harness_host::Timer,
    /// This call's own give-up flag, beside the turn's.
    call_cancel: Option<&'call AtomicBool>,
}

/// How far an attempt to borrow the server that publishes a tool got.
enum ToolLease<'cell> {
    /// The server, borrowed for this call.
    Taken(Box<AskMcpLease<'cell>>),
    /// Another call has it, and it will come back.
    Busy,
    /// Nothing can serve the call.
    Absent,
}

impl<'cell> AskMcpLease<'cell> {
    /// Takes the runtime out, or answers `None` for a run that has none.
    pub fn take(
        cell: &'cell Arc<Mutex<Option<McpRuntime>>>,
        seams: &'cell AskMcpSeams,
        cancel: &'cell CancelToken,
    ) -> Option<Self> {
        let mut guard = cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.as_ref()?.servers.iter().any(|server| server.leased) {
            return None;
        }
        let runtime = guard.take()?;
        seams.publish_lease(cell, &runtime, cancel);
        drop(guard);
        Some(Self {
            cell,
            seams,
            cancel,
            runtime: Some(runtime),
            watched: Vec::new(),
            scope: McpLeaseScope::Runtime,
        })
    }

    /// Takes the server that publishes `name`, waiting while another call
    /// holds it.
    ///
    /// A server another call has borrowed is still the server that publishes
    /// the tool, so a second call to it waits for it to come back rather than
    /// being told there is no such tool. Answers `Ok(None)` only when nothing
    /// could serve the call at all.
    ///
    /// # Errors
    ///
    /// Returns [`ToolRunError::Cancelled`] when the turn, or this call, is
    /// cancelled while the call waits.
    async fn take_tool(
        cell: &'cell Arc<Mutex<Option<McpRuntime>>>,
        seams: &'cell AskMcpSeams,
        cancel: &'cell CancelToken,
        name: &str,
        waiting: LeaseWait<'_>,
    ) -> Result<Option<Self>, ToolRunError> {
        loop {
            match Self::try_take_tool(cell, seams, cancel, name) {
                ToolLease::Taken(lease) => return Ok(Some(*lease)),
                ToolLease::Absent => return Ok(None),
                ToolLease::Busy => {
                    let call_cancelled = waiting.call_cancel.is_some_and(|flag| flag.load(Ordering::Acquire));
                    if cancel.is_cancelled() || call_cancelled {
                        return Err(ToolRunError::Cancelled);
                    }
                    waiting.timer.sleep(LEASE_POLL).await;
                }
            }
        }
    }

    fn try_take_tool(
        cell: &'cell Arc<Mutex<Option<McpRuntime>>>,
        seams: &'cell AskMcpSeams,
        cancel: &'cell CancelToken,
        name: &str,
    ) -> ToolLease<'cell> {
        let mut guard = cell.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(current) = guard.as_mut() else {
            return ToolLease::Absent;
        };
        let index = current.servers.iter().position(|server| {
            server
                .connection
                .tool_catalog
                .tools
                .iter()
                .any(|tool| tool.prefixed_name == name)
        });
        let Some(index) = index else {
            drop(guard);
            return Self::take(cell, seams, cancel)
                .map_or(ToolLease::Absent, |lease| ToolLease::Taken(Box::new(lease)));
        };
        let server = &current.servers[index];
        if server.leased && !server.retiring && !current.retiring().load(Ordering::Acquire) {
            return ToolLease::Busy;
        }
        let Some(runtime) = current.lease_server(index) else {
            return ToolLease::Absent;
        };
        seams.record_server_lease(cell, &runtime);
        ToolLease::Taken(Box::new(Self {
            cell,
            seams,
            cancel,
            runtime: Some(runtime),
            watched: Vec::new(),
            scope: McpLeaseScope::Server,
        }))
    }

    #[expect(
        clippy::expect_used,
        reason = "a lease holds its runtime from creation until it drops"
    )]
    pub(crate) fn runtime(&mut self) -> &mut McpRuntime {
        self.runtime.as_mut().expect("a lease holds its runtime until it drops")
    }

    fn moment(&mut self) -> AskRuntimeMoment {
        let runtime = self.runtime();
        AskRuntimeMoment {
            generation: runtime.generation().get(),
            discovering: runtime.discovery == DiscoveryState::Loading,
            elicitation: runtime.elicitation(),
            legacy_url_generation: runtime.legacy_url_generation().map_or(0, NonZeroU64::get),
            retiring: runtime.retiring(),
        }
    }

    /// Moves the servers into the paired slice every query takes.
    fn pair(&mut self) {
        #[expect(
            clippy::expect_used,
            reason = "a lease holds its runtime from creation until it drops"
        )]
        let runtime = self.runtime.as_ref().expect("a leased runtime");
        match self.scope {
            McpLeaseScope::Runtime => self.seams.refresh_lease(self.cell, runtime, self.cancel),
            McpLeaseScope::Server => self.seams.refresh_server_lease(self.cell, runtime),
        }
        let servers = std::mem::take(&mut self.runtime().servers);
        self.watched = WatchedServer::pair(servers, Vec::new());
    }

    fn watched(&mut self) -> &mut [WatchedServer<'static>] {
        &mut self.watched
    }

    fn elicitation_parts(&mut self) -> (&mut [WatchedServer<'static>], &Mutex<LegacyUrlRegistry>) {
        (&mut self.watched, &self.seams.leases.legacy_urls)
    }
}

impl Drop for AskMcpLease<'_> {
    fn drop(&mut self) {
        let Some(mut runtime) = self.runtime.take() else {
            return;
        };
        let (servers, _subscriptions) = WatchedServer::unpair(std::mem::take(&mut self.watched));
        if !servers.is_empty() {
            runtime.servers = servers;
        }
        match self.scope {
            McpLeaseScope::Runtime => self.seams.return_lease(self.cell, runtime),
            McpLeaseScope::Server => self.seams.return_server_lease(self.cell, runtime),
        }
    }
}

/// Why a forward never reached the runtime it was going to ask.
#[derive(Debug)]
pub enum AskMcpError<E> {
    /// One variant for two conditions because they are one condition from the caller's side.
    NoRuntime,
    /// The runtime is going away and is taking no more work.
    Retired,
    /// The request named a server this runtime's access does not reach:
    /// `error.McpServerNotFound`.
    UnknownServer,
    /// The query itself failed, for a reason it names.
    Query(E),
}

impl<E> From<DeferredHaltedError> for AskMcpError<E> {
    fn from(_halted: DeferredHaltedError) -> Self {
        Self::Retired
    }
}

/// Declines every legacy URL consent interaction met mid tool call.
///
/// Headless `trogonai-agent ask` has nobody to send to a browser. Discovery-time consent
/// is unaffected.
pub(crate) struct NobodyWaits;

#[async_trait::async_trait(?Send)]
impl LegacyUrlToolAsk for NobodyWaits {
    async fn ask(&mut self, _interaction: &Interaction<'_>) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(LegacyUrlRetryDecision::Declined)
    }
}

#[async_trait::async_trait(?Send)]
impl LegacyUrlAsk for NobodyWaits {
    async fn ask(
        &mut self,
        _feature: &FeatureInteraction<'_>,
        _requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(LegacyUrlRetryDecision::Declined)
    }
}

/// Opens requested MCP URLs in the host browser, then retries the call.
pub(crate) struct InteractiveUrlAsk<'a> {
    urls: &'a dyn trogonai_harness_host::UrlOpener,
}

#[async_trait::async_trait(?Send)]
impl LegacyUrlToolAsk for InteractiveUrlAsk<'_> {
    async fn ask(&mut self, interaction: &Interaction<'_>) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(
            trogonai_harness_mcp::legacy_url_interaction::retry_after_opening_urls(self.urls, interaction.requests)
                .await,
        )
    }
}

#[async_trait::async_trait(?Send)]
impl LegacyUrlAsk for InteractiveUrlAsk<'_> {
    async fn ask(
        &mut self,
        _feature: &FeatureInteraction<'_>,
        requested: &Requested,
    ) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(
            trogonai_harness_mcp::legacy_url_interaction::retry_after_opening_urls(self.urls, &requested.requests)
                .await,
        )
    }
}

/// Only the connect half is here: the null check is [`AskMcpLease::take`] answering `None`, and the caller already holds the runtime through the lease, so there is nothing to hand back.
///
/// The subscriptions a pass opens are dropped rather than kept, for the
/// reason this module's doc comment gives.
///
/// # Errors
///
/// [`DeferredHaltedError::RuntimeRetired`] when the runtime is going away, which
/// it may be by the time a call asks for the dormant servers.
async fn activate_ask_mcp(runtime: &mut McpRuntime, run: DiscoveryRun<'_, 'static>) -> Result<(), DeferredHaltedError> {
    runtime.connect_deferred_for_ask(run).await.map(|_pass| ())
}

/// How far a run reaches when it opens its MCP servers at startup.
pub(crate) enum AskStartupReach {
    /// Every configured server, which is what a terminal run does.
    EveryServer,
    /// Only the servers the run cannot proceed without.
    RequiredOnly,
}

/// Without this, a `required: true` server never connects on the ask path at
/// all. `startup_admission::decide` answers `Decision::Deferred` for one
/// during `Phase::AskDeferred`, handing it to the eager `Phase::AskStartup`
/// pass, and [`activate_ask_mcp`]'s deferred pass does not run that phase.
///
/// Answers without doing anything for a run that has no MCP seams or no
/// runtime, which is the same "nothing published this" shape
/// [`mcp_call_tool`] folds into `Ok(None)`.
pub(crate) async fn connect_servers_at_ask_startup(seams: &HeadlessMcpCallSeams, reach: AskStartupReach) {
    let Some(mcp_seams) = seams.mcp_seams.clone() else {
        return;
    };
    let Some(mut lease) = AskMcpLease::take(&seams.mcp, &mcp_seams, &seams.cancel) else {
        return;
    };
    let cancel = seams.cancel.clone();
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(&mcp_seams, &cancel);
    let generation = lease.runtime().generation().get();
    let run = mcp_runtime_adapter::discovery_run_headless(seams, &mcp_seams, &lifecycle, generation);
    match reach {
        AskStartupReach::EveryServer => {
            let flag = seams.cancel.as_flag();
            let _subscriptions = lease.runtime().connect_all_cancellable(run, flag).await;
        }
        AskStartupReach::RequiredOnly => {
            let _subscriptions = lease.runtime().connect_required_for_ask(run).await;
        }
    }
}

/// The seams a forward needs, or `None` for a run that has none.
fn ask_mcp_seams<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'_, T>) -> Option<Rc<AskMcpSeams>> {
    ctx.deps.mcp_seams.clone()
}

pub(crate) async fn mcp_validate_tool<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    name: &str,
    arguments_json: &str,
    access: Access<'_>,
) -> Result<ValidationResult, AskMcpError<QueryError>> {
    mcp_validate_tool_headless(&HeadlessMcpCallSeams::from_ctx(ctx), name, arguments_json, access).await
}

/// Host seams needed to call one tool from a headless `trogonai-agent ask` run, without
/// the `AskContext<'_, T>` [`mcp_call_tool`] forwards from in every other
/// direction this module calls out to production `AskContext` methods.
///
/// `AskContext<'_, T>` is only generic because `Config.gateway_provider`
/// is (`&'cfg GatewayProvider<T>`); nothing [`mcp_call_tool`]'s body reads
/// -- `deps.mcp_seams`, `mcp`, `cancel`, `environment`,
/// `cfg.url_opener`/[`Host::urls`], `mcp_elicitation_capabilities`, `tracer`
/// -- is itself generic. Holding `&AskContext<'_, T>` here would still force
/// `mcp_call_tool` to carry `T`, and `T` is a wall: every signature that
/// names it is one more place a second, unrelated edit to `Config` or
/// `RunDeps` has to touch to keep compiling. This bundle owns clones/`Arc`
/// handles instead of borrowing `AskContext` itself, mirroring
/// [`NativeLiveMcpCaller`]: `host: Host` is owned wholesale there for the
/// same reason it is here, and [`Host::urls`]/[`Host::http`] are the
/// genuine substitutes for `Config.url_opener`/`RunDeps.host.http()` --
/// confirmed by compiling [`call_live_mcp_tool`] above, not by inspection.
#[derive(Clone)]
pub(crate) struct HeadlessMcpCallSeams {
    pub(crate) guidance: trogonai_harness_mcp::server_runtime::authentication_notice::GuidancePolicy,
    pub(crate) mcp: Arc<Mutex<Option<McpRuntime>>>,
    pub(crate) mcp_seams: Option<Rc<AskMcpSeams>>,
    pub(crate) cancel: CancelToken,
    pub(crate) environment: Arc<dyn Environment>,
    pub(crate) host: Host,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) timer: Arc<dyn Timer>,
    pub(crate) tracer: Arc<Tracer>,
    pub(crate) mcp_elicitation_capabilities: ElicitationCapabilities,
    pub(crate) write_stderr: WriteFn,
    pub(crate) stdin_reader: Rc<RefCell<Box<dyn StandardInput>>>,
    /// The rules [`mcp_validate_tool_headless`] revokes tools against, the
    /// same [`RuleRevocation`] wrapping [`mcp_validate_tool`] builds from
    /// [`AskContext::permission_rules`]. [`mcp_call_tool`]'s [`ToolRun`] has
    /// no equivalent field: revocation is a `ToolQuery`-only concern, not a
    /// call-path one.
    pub(crate) permission_rules: PermissionRuleSet,
    /// The turn this call runs under, so a headless question wait can give
    /// up the moment the turn is cancelled from outside, the same as
    /// [`AskContext::cancel_requested`]'s `worker.signals()` arm.
    pub(crate) worker_signals: TurnSignals,
    /// Mirrors [`AskContext::use_process_interrupt_flag`]: whether this run
    /// installed the process-wide SIGINT/SIGTERM poll, so
    /// [`Self::cancel_requested`] can defer to it the same way
    /// [`AskContext::cancel_requested`] does.
    pub(crate) use_process_interrupt_flag: bool,
    /// Mirrors [`AskContext::context_limits`]: the bounds
    /// [`mcp_search_tools_headless`]/[`mcp_tool_schema_json_headless`] build
    /// their `SearchBounds`/`SchemaBounds` from, the same way
    /// [`AskContext::snapshot_mcp_definition`] does for the generic,
    /// `ctx`-based twins of those functions.
    pub(crate) context_limits: trogonai_harness_config::context_limits::Limits,
    /// Mirrors [`AskContext::selected_dynamic_mcp_tools`]: the one set per run
    /// [`HeadlessMcpCatalog`] records into and [`HeadlessMcpAdmission`] reads
    /// membership out of.
    pub(crate) selected_dynamic_mcp_tools: SelectedDynamicMcpTools,
}

impl HeadlessMcpCallSeams {
    /// Builds the seams a headless [`mcp_call_tool`] needs from a full
    /// [`AskContext`], for a caller that still holds one. `T` is not part of
    /// [`HeadlessMcpCallSeams`]'s own shape; this conversion is the one
    /// place it is still read.
    pub(crate) fn from_ctx<T: HttpTransport + Clone + 'static>(ctx: &AskContext<'_, T>) -> Self {
        Self {
            guidance: guidance_policy(ctx),
            mcp: ctx.mcp.clone(),
            mcp_seams: ctx.deps.mcp_seams.clone(),
            cancel: ctx.cancel.clone(),
            environment: ctx.environment.clone(),
            host: ctx.deps.host.clone(),
            clock: ctx.clock.clone(),
            timer: ctx.timer.clone(),
            tracer: ctx.tracer.clone(),
            mcp_elicitation_capabilities: ctx.mcp_elicitation_capabilities,
            write_stderr: ctx.deps.write_stderr.clone(),
            stdin_reader: ctx.deps.stdin_reader.clone(),
            permission_rules: ctx.permission_rules.clone(),
            worker_signals: ctx.worker.signals(),
            use_process_interrupt_flag: ctx.use_process_interrupt_flag,
            context_limits: ctx.context_limits,
            selected_dynamic_mcp_tools: ctx.selected_dynamic_mcp_tools.clone(),
        }
    }

    /// A headless twin of [`AskContext::cancel_requested`], reproducing its
    /// full check rather than narrowing to `cancel.is_cancelled()` alone:
    /// every input it reads (`worker.signals()`, `deps.cancel`,
    /// `use_process_interrupt_flag`) is cheap to own, so there is no
    /// forced tradeoff here to document.
    fn cancel_requested(&self) -> bool {
        if self.use_process_interrupt_flag {
            super::run::headless_interrupt::cancel_requested()
        } else {
            self.worker_signals.is_cancel_requested() || self.cancel.is_cancelled()
        }
    }
}

/// A headless twin of [`AskContext::read_ask_terminal_line`], built from
/// [`HeadlessMcpCallSeams`] instead of a full `AskContext`. See that
/// method's doc comment for the race this runs.
async fn read_headless_terminal_line(
    seams: &HeadlessMcpCallSeams,
    deadline_ms: i64,
    lifecycle_cancel_flag: Option<&AtomicBool>,
) -> Option<String> {
    let line = Box::pin(read_owned_stdin_line(&seams.stdin_reader));
    let abandonment = Box::pin(wait_for_ask_abandonment(
        deadline_ms,
        lifecycle_cancel_flag,
        || seams.cancel_requested(),
        seams.clock.as_ref(),
        seams.timer.as_ref(),
    ));
    match future::select(line, abandonment).await {
        Either::Left((line, _)) => line,
        Either::Right(((), _)) => None,
    }
}

/// A headless twin of `TerminalQuestioner`, puts one MCP server question at
/// a time to whoever is at the terminal running `trogonai-agent ask` headlessly. See
/// that type's doc comment for why `dispatch_attention_required` has no
/// call here either.
struct HeadlessQuestioner<'seams> {
    seams: &'seams HeadlessMcpCallSeams,
}

#[async_trait::async_trait(?Send)]
impl Questioner for HeadlessQuestioner<'_> {
    async fn ask(
        &self,
        entries: &[QuestionBatchEntry],
        deadline_ms: i64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Option<Vec<String>>, QuestionError> {
        if !self.seams.mcp_elicitation_capabilities.any() {
            return Ok(None);
        }
        let mut answers = Vec::with_capacity(entries.len());
        for entry in entries {
            write_question_prompt(&mut |text| (self.seams.write_stderr)(text), entry)?;
            let line = match read_headless_terminal_line(self.seams, deadline_ms, cancel).await {
                Some(line) => line,
                None => {
                    if ask_awake_millis(self.seams.clock.as_ref()) >= deadline_ms {
                        return Err(QuestionError::TimedOut);
                    }
                    return Ok(None);
                }
            };
            answers.push(map_terminal_answer(&entry.options, &line));
        }
        Ok(Some(answers))
    }
}

/// A headless twin of `TerminalBrowser`. See that type's doc comment for why
/// [`Browser::open`] always returns `Ok`.
struct HeadlessBrowser<'seams> {
    seams: &'seams HeadlessMcpCallSeams,
}

#[async_trait::async_trait(?Send)]
impl Browser for HeadlessBrowser<'_> {
    async fn open(&self, url: &str) -> Result<bool, BrowserError> {
        Ok(self.seams.host.urls().open(url).await)
    }
}

/// A headless twin of `TerminalInputResponder`. See that type's doc comment
/// for why [`Self::respond`] is a thin wrapper over
/// [`elicitation_interaction::respond`].
pub(crate) struct HeadlessInputResponder<'seams> {
    seams: &'seams HeadlessMcpCallSeams,
}

impl<'seams> HeadlessInputResponder<'seams> {
    pub fn new(seams: &'seams HeadlessMcpCallSeams) -> Self {
        Self { seams }
    }
}

#[async_trait::async_trait(?Send)]
impl InputResponder for HeadlessInputResponder<'_> {
    fn capabilities(&self) -> ElicitationCapabilities {
        self.seams.mcp_elicitation_capabilities
    }

    fn legacy_url_manual_completion(&self) -> bool {
        true
    }

    async fn respond(&self, origin: &InputOrigin<'_>, required: &InputRequired) -> Result<String, RuntimeError> {
        if !self.seams.mcp_elicitation_capabilities.any() {
            return Err(RuntimeError::failed("no elicitation mode is available to answer with"));
        }
        let questioner = HeadlessQuestioner { seams: self.seams };
        let browser = HeadlessBrowser { seams: self.seams };
        let options = ElicitationOptions::new(&questioner, &browser, self.seams.mcp_elicitation_capabilities);
        elicitation_interaction::respond(origin, required, options)
            .await
            .map_err(|error| RuntimeError::failed(error.to_string()))
    }
}

/// [`call_tool_by_name`] answers `Ok(None)` for the same "nothing published this" shape, so a run with no runtime is folded into that same `Ok(None)`.
///
/// Takes [`HeadlessMcpCallSeams`] rather than `&AskContext<'_, T>`: see that
/// type's doc comment for why the generic borrow was never load-bearing
/// here. A caller still holding a real `AskContext` builds one from its
/// fields at the call site.
pub(crate) async fn mcp_call_tool(
    seams: &HeadlessMcpCallSeams,
    name: &str,
    advertised: Option<McpToolBinding>,
    arguments_json: &str,
    limit: OutputLimit,
    options: CallOptions<'_>,
) -> Result<Option<CallResult>, AskMcpError<ToolRunError>> {
    let Some(mcp_seams) = seams.mcp_seams.clone() else {
        return Ok(None);
    };
    let Some(mut lease) = AskMcpLease::take_tool(
        &seams.mcp,
        &mcp_seams,
        &seams.cancel,
        name,
        LeaseWait {
            timer: seams.timer.as_ref(),
            call_cancel: options.cancel_flag,
        },
    )
    .await
    .map_err(AskMcpError::Query)?
    else {
        return Ok(None);
    };
    let cancel = seams.cancel.clone();
    let credentials = mcp_seams
        .credentials
        .clone()
        .with_publication(lease.runtime().credential_publication());
    let lifecycle = trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle {
        store: &credentials,
        ..mcp_runtime_adapter::credential_lifecycle(&mcp_seams, &cancel)
    };
    let generation = lease.runtime().generation().get();
    activate_ask_mcp(
        lease.runtime(),
        mcp_runtime_adapter::discovery_run_headless(seams, &mcp_seams, &lifecycle, generation),
    )
    .await?;
    let responder = HeadlessInputResponder::new(seams);
    let _ = lease.runtime().bind_manual_url_owner(Some(&responder));
    let at = lease.moment();
    lease.pair();

    let publication = mcp_runtime_adapter::tool_publication_headless(seams);
    let control = mcp_runtime_adapter::connection_control(seams.cancel.as_flag(), at.retiring.as_ref());
    let connect = mcp_runtime_adapter::server_connect(
        &mcp_seams,
        &publication,
        &lifecycle,
        control,
        mcp_runtime_adapter::auth_effect_access(options.access, at.generation),
        seams.environment.as_ref(),
        at.elicitation,
        mcp_runtime_adapter::post_seams_headless(seams),
    );
    let mut claimed = HashSet::new();
    let mut interactive_ask = InteractiveUrlAsk {
        urls: seams.host.urls(),
    };
    let mut nobody = NobodyWaits;
    let ask: &mut dyn LegacyUrlToolAsk = if seams.mcp_elicitation_capabilities.url {
        &mut interactive_ask
    } else {
        &mut nobody
    };
    let options = CallOptions {
        requests: None,
        cancel_flag: options.cancel_flag,
        progress: options.progress,
        input_responder: if options.input_responder.is_some() {
            options.input_responder
        } else if seams.mcp_elicitation_capabilities.any() {
            Some(&responder)
        } else {
            None
        },
        continuation: options.continuation,
        access: options.access,
        meta: options.meta,
    };
    let (watched, registry) = lease.elicitation_parts();
    let host = AskElicitationHost {
        moment: &at,
        registry,
        source: RefCell::new(None),
        clock: seams.clock.as_ref(),
        tracer: seams.tracer.as_ref(),
    };
    let run = ToolRun {
        connect,
        reader: &NO_READER_FINISH,
        arguments_json,
        limit,
        retiring: Some(at.retiring.as_ref()),
        host: Some(&host),
        runtime: host.status(),
        catalog_invalidated: false,
        options,
    };
    call_advertised_tool_by_name(watched, name, advertised, &mut claimed, run, ask)
        .await
        .map_err(AskMcpError::Query)
}

/// Runs `$body` against the headless MCP runtime, with `$watched` and `$query`
/// ready for one catalogue query and `$lease` and `$at` still in scope for
/// whatever the answer needs from the runtime afterwards. Returns `$none` from
/// the enclosing function when there is no runtime to ask. The shorter forms
/// run one query, `$read`, mapping its failure; the shortest also takes the
/// seams' own guidance and answers [`AskMcpError::NoRuntime`] without a runtime.
///
/// The one copy of the lease, activation and connection setup the headless
/// catalogue reads share. A macro rather than a function because the query
/// borrows locals the read's future also holds.
macro_rules! with_headless_query {
    ($seams:expr, $access:expr, |$watched:ident, $query:ident| $read:expr) => {
        with_headless_query!(
            $seams,
            $access,
            guidance = $seams.guidance,
            else Err(AskMcpError::NoRuntime),
            |$watched, $query| $read
        )
    };
    (
        $seams:expr,
        $access:expr,
        guidance = $guidance:expr,
        else $none:expr,
        |$watched:ident, $query:ident| $read:expr
    ) => {
        with_headless_query!(
            $seams,
            $access,
            guidance = $guidance,
            else $none,
            |lease, at, $watched, $query| $read.await.map_err(AskMcpError::Query)
        )
    };
    (
        $seams:expr,
        $access:expr,
        guidance = $guidance:expr,
        else $none:expr,
        |$lease:ident, $at:ident, $watched:ident, $query:ident| $body:expr
    ) => {{
        let seams: &HeadlessMcpCallSeams = $seams;
        let Some(mcp_seams) = seams.mcp_seams.clone() else {
            return $none;
        };
        let Some(mut $lease) = AskMcpLease::take(&seams.mcp, &mcp_seams, &seams.cancel) else {
            return $none;
        };
        let cancel = seams.cancel.clone();
        let lifecycle = mcp_runtime_adapter::credential_lifecycle(&mcp_seams, &cancel);
        let generation = $lease.runtime().generation().get();
        activate_ask_mcp(
            $lease.runtime(),
            mcp_runtime_adapter::discovery_run_headless(seams, &mcp_seams, &lifecycle, generation),
        )
        .await?;
        let $at = $lease.moment();
        $lease.pair();
        let publication = mcp_runtime_adapter::tool_publication_headless(seams);
        let control =
            mcp_runtime_adapter::connection_control(seams.cancel.as_flag(), $at.retiring.as_ref());
        let connect = mcp_runtime_adapter::server_connect(
            &mcp_seams,
            &publication,
            &lifecycle,
            control,
            mcp_runtime_adapter::auth_effect_access($access, $at.generation),
            seams.environment.as_ref(),
            $at.elicitation,
            mcp_runtime_adapter::post_seams_headless(seams),
        );
        let revoked = RuleRevocation(&seams.permission_rules);
        let mut claimed = HashSet::new();
        let $watched = $lease.watched();
        let $query = ToolQuery {
            guidance: $guidance,
            claimed: &mut claimed,
            connect,
            reader: &NO_READER_FINISH,
            revoked: &revoked,
            discovering: $at.discovering,
        };
        $body
    }};
}

/// A headless twin of [`mcp_validate_tool`], for a caller that only holds
/// [`HeadlessMcpCallSeams`] rather than a full `AskContext<'_, T>` -- see
/// that type's doc comment for why the generic borrow was never
/// load-bearing here.
pub(crate) async fn mcp_validate_tool_headless(
    seams: &HeadlessMcpCallSeams,
    name: &str,
    arguments_json: &str,
    access: Access<'_>,
) -> Result<ValidationResult, AskMcpError<QueryError>> {
    with_headless_query!(
        seams,
        access,
        guidance = GuidancePolicy::default(),
        else Ok(ValidationResult::NotAvailable),
        |watched, query| validate_tool_arguments_by_name(watched, name, arguments_json, query)
    )
}

async fn directory_servers_headless(
    seams: &HeadlessMcpCallSeams,
    access: Access<'_>,
) -> Result<Vec<DirectoryServer>, AskMcpError<QueryError>> {
    with_headless_query!(seams, access, |watched, query| directory_servers(watched, query))
}

/// The MCP tools a turn offers from its first request, selected as a search's picks are.
///
/// Reading the catalog connects the servers held back until wanted, so their tools are known
/// before the first request rather than after the first search. A catalog that cannot be read
/// offers nothing, and the model searches as it did before.
pub(crate) async fn upfront_mcp_tools_headless(seams: &HeadlessMcpCallSeams) -> Vec<SelectedTool> {
    let limits = &seams.context_limits;
    let budget = limits.get(LimitName::McpUpfrontSchemaBytes).effective_bytes();
    let bounds = SchemaBounds {
        instructions: ContextBound {
            effective_bytes: limits.get(LimitName::McpServerInstructionsBytes).effective_bytes(),
            source: limits.get(LimitName::McpServerInstructionsBytes).source.label(),
        },
        schema: ContextBound {
            effective_bytes: limits.get(LimitName::McpSelectedSchemaBytes).effective_bytes(),
            source: limits.get(LimitName::McpSelectedSchemaBytes).source.label(),
        },
    };
    let answer: Result<Vec<SelectedTool>, AskMcpError<QueryError>> = async {
        with_headless_query!(seams, Access::Unrestricted, |watched, query| upfront_tools(
            watched, budget, bounds, query
        ))
    }
    .await;
    let offered = answer.unwrap_or_default();
    for tool in &offered {
        seams
            .selected_dynamic_mcp_tools
            .record_advertised(&tool.name, tool.mcp_binding);
    }
    offered
}

async fn directory_search_headless(
    seams: &HeadlessMcpCallSeams,
    search: DirectorySearch<'_>,
    access: Access<'_>,
) -> Result<Vec<DirectoryTool>, AskMcpError<QueryError>> {
    with_headless_query!(seams, access, |watched, query| directory_search(watched, search, query))
}

async fn directory_describe_headless(
    seams: &HeadlessMcpCallSeams,
    name: &str,
    access: Access<'_>,
) -> Result<Option<DirectoryTool>, AskMcpError<QueryError>> {
    with_headless_query!(seams, access, |watched, query| directory_describe(watched, name, query))
}

/// A directory answer for a code-mode program: an empty one when there is no
/// runtime to ask, as the catalogue reads above answer, and the query's own
/// failure otherwise.
fn directory_answer<T>(answer: Result<T, AskMcpError<QueryError>>, empty: T) -> Result<T, RuntimeError> {
    match answer {
        Ok(found) => Ok(found),
        Err(AskMcpError::NoRuntime | AskMcpError::Retired | AskMcpError::UnknownServer) => Ok(empty),
        Err(AskMcpError::Query(error)) => Err(RuntimeError::failed(format!("{error:?}"))),
    }
}

/// Reads the catalogue for code-mode programs.
///
/// A type of its own rather than another trait on [`HeadlessMcpCatalog`]:
/// unlike that type's [`DynamicToolCatalog`] reads, nothing found here is
/// recorded as advertised, so a program's lookups never reach the model's
/// context, and the two must not be mistaken for each other.
pub(crate) struct HeadlessMcpDirectory {
    pub(crate) seams: HeadlessMcpCallSeams,
}

#[async_trait::async_trait(?Send)]
impl DynamicToolDirectory for HeadlessMcpDirectory {
    async fn servers(&self, access: Access<'_>) -> Result<Vec<DirectoryServer>, RuntimeError> {
        directory_answer(directory_servers_headless(&self.seams, access).await, Vec::new())
    }

    async fn search(
        &self,
        search: DirectorySearch<'_>,
        access: Access<'_>,
    ) -> Result<Vec<DirectoryTool>, RuntimeError> {
        directory_answer(directory_search_headless(&self.seams, search, access).await, Vec::new())
    }

    async fn describe(&self, name: &str, access: Access<'_>) -> Result<Option<DirectoryTool>, RuntimeError> {
        directory_answer(directory_describe_headless(&self.seams, name, access).await, None)
    }
}

/// A headless twin of [`mcp_search_tools`], for a caller that only holds
/// [`HeadlessMcpCallSeams`] rather than a full `AskContext<'_, T>` -- see
/// that type's doc comment for why the generic borrow was never
/// load-bearing here.
pub(crate) async fn mcp_search_tools_headless(
    seams: &HeadlessMcpCallSeams,
    search: SearchRequest<'_>,
    bounds: SearchBounds<'_>,
    access: Access<'_>,
) -> Result<SearchResult, AskMcpError<QueryError>> {
    with_headless_query!(seams, access, |watched, query| search_tools(
        watched, search, bounds, query
    ))
}

/// A headless twin of [`mcp_tool_schema_json`], for a caller that only holds
/// [`HeadlessMcpCallSeams`] rather than a full `AskContext<'_, T>` -- see
/// that type's doc comment for why the generic borrow was never
/// load-bearing here.
pub(crate) async fn mcp_tool_schema_json_headless(
    seams: &HeadlessMcpCallSeams,
    name: &str,
    bounds: SchemaBounds<'_>,
    access: Access<'_>,
) -> Result<Option<ToolSchemaResult>, AskMcpError<QueryError>> {
    with_headless_query!(
        seams,
        access,
        guidance = GuidancePolicy::default(),
        else Err(AskMcpError::NoRuntime),
        |lease, at, watched, query| {
            let mut selected = tool_schema_json_by_name(watched, name, bounds, query)
                .await
                .map_err(AskMcpError::Query)?;
            if let Some(ToolSchemaResult::Selected(payload)) = &mut selected {
                payload.binding = lease.watched().iter().find_map(|watched| {
                    watched
                        .server
                        .connection
                        .tool_catalog
                        .tools
                        .iter()
                        .find_map(|tool| {
                            (tool.prefixed_name == name).then(|| {
                                trogonai_harness_mcp::server_runtime::tool_binding::binding_for_snapshot(
                                    at.generation,
                                    &watched.server,
                                    tool,
                                )
                            })
                        })
                });
            }
            Ok(selected)
        }
    )
}

/// Calls one tool through the interactive application's published runtime.
///
/// This is the same production call path as [`mcp_call_tool`], with the
/// application-owned seams passed directly instead of reached through an
/// [`AskContext`].
pub async fn call_live_mcp_tool(
    live: LiveMcpCall<'_>,
    name: &str,
    advertised: Option<McpToolBinding>,
    arguments_json: &str,
    limit: OutputLimit,
) -> Result<Option<CallResult>, AskMcpError<ToolRunError>> {
    let Some(mut lease) = AskMcpLease::take_tool(
        live.runtime,
        live.seams,
        live.cancel,
        name,
        LeaseWait {
            timer: live.timer,
            call_cancel: None,
        },
    )
    .await
    .map_err(AskMcpError::Query)?
    else {
        return Ok(None);
    };
    let credentials = live
        .seams
        .credentials
        .clone()
        .with_publication(lease.runtime().credential_publication());
    let lifecycle = trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle {
        store: &credentials,
        ..mcp_runtime_adapter::credential_lifecycle(live.seams, live.cancel)
    };
    let generation = lease.runtime().generation().get();
    let discovery = DiscoveryRun {
        attach: live.seams.attach.as_ref(),
        seams: trogonai_harness_mcp::streamable_http::PostSeams {
            http: live.host.http(),
            clock: live.clock,
            timer: live.timer,
        },
        lifecycle: &lifecycle,
        access: Access::Unrestricted,
        runtime_generation: generation,
        waiters: &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
        environment: live.environment,
        app_version: live.app_version,
        limits: &live.seams.limits,
        reserved: &trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames,
        diagnostic: &trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic,
        reader: &NO_READER_FINISH,
        tracer: live.tracer,
    };
    activate_ask_mcp(lease.runtime(), discovery).await?;
    let responder = LiveHostInputResponder {
        urls: live.host.urls(),
        questions: NativeWorkerQuestioner {
            worker: live.worker,
            wake_ui: live.wake_ui,
            clock: live.clock,
            timer: live.timer,
            tracer: live.tracer,
            cancel: live.cancel,
        },
    };
    let _ = lease.runtime().bind_manual_url_owner(Some(&responder));
    let at = lease.moment();
    lease.pair();

    let publication = trogonai_harness_mcp::server_runtime::published_tools::ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames,
        tracer: live.tracer,
    };
    let control = mcp_runtime_adapter::connection_control(live.cancel.as_flag(), at.retiring.as_ref());
    let connect = mcp_runtime_adapter::server_connect(
        live.seams,
        &publication,
        &lifecycle,
        control,
        mcp_runtime_adapter::auth_effect_access(Access::Unrestricted, at.generation),
        live.environment,
        at.elicitation,
        trogonai_harness_mcp::streamable_http::PostSeams {
            http: live.host.http(),
            clock: live.clock,
            timer: live.timer,
        },
    );
    let mut claimed = HashSet::new();
    let mut ask = InteractiveUrlAsk { urls: live.host.urls() };
    let (watched, registry) = lease.elicitation_parts();
    let elicitation_host = AskElicitationHost {
        moment: &at,
        registry,
        source: RefCell::new(None),
        clock: live.clock,
        tracer: live.tracer,
    };
    let progress = NativeMcpProgress {
        live: &live,
        retiring: at.retiring.as_ref(),
    };
    call_advertised_tool_by_name(
        watched,
        name,
        advertised,
        &mut claimed,
        ToolRun {
            connect,
            reader: &NO_READER_FINISH,
            arguments_json,
            limit,
            retiring: Some(at.retiring.as_ref()),
            host: Some(&elicitation_host),
            runtime: elicitation_host.status(),
            catalog_invalidated: false,
            options: CallOptions {
                requests: None,
                cancel_flag: Some(live.cancel.as_flag()),
                progress: Some(&progress),
                input_responder: Some(&responder),
                continuation: None,
                access: Access::Unrestricted,
                meta: live.meta,
            },
        },
        &mut ask,
    )
    .await
    .map_err(AskMcpError::Query)
}

struct NativeMcpProgress<'a> {
    live: &'a LiveMcpCall<'a>,
    retiring: &'a AtomicBool,
}

impl trogonai_harness_mcp::contract::ProgressSink for NativeMcpProgress<'_> {
    fn report(&self, update: &trogonai_harness_mcp::contract::Progress) {
        if self.live.cancel.is_cancelled() || self.retiring.load(Ordering::Acquire) {
            return;
        }
        if let Some(id) = self.live.lifecycle_id {
            self.live
                .worker
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push_event(trogonai_harness_agent::worker_event::WorkerEvent::ToolLifecycle(
                    Box::new(ToolLifecycleEvent::Progress {
                        id: id.clone(),
                        text: trogonai_harness_agent::tool_runtime::mcp_progress_label(update),
                    }),
                ));
            (self.live.wake_ui)();
        }
    }
}

/// What the MCP menu asks one server for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuFeatureAsk<'a> {
    /// The resources and resource templates it publishes.
    Resources,
    /// The prompts it publishes.
    Prompts,
    /// One resource's contents, by URI.
    ReadResource(&'a str),
    /// One prompt, rendered without arguments.
    GetPrompt(&'a str),
}

/// What one server answered the MCP menu with.
#[derive(Debug)]
pub enum MenuFeatureAnswer {
    /// The resources and resource templates the server publishes.
    Resources {
        /// Published resources.
        resources: Vec<trogonai_harness_mcp::server_runtime::catalog::ResourceSummary>,
        /// Published resource templates.
        templates: Vec<trogonai_harness_mcp::server_runtime::catalog::ResourceSummary>,
    },
    /// The prompts the server publishes.
    Prompts(Vec<trogonai_harness_mcp::server_runtime::catalog::PromptSummary>),
    /// A preview of one resource's contents or one rendered prompt.
    Preview(trogonai_harness_mcp::menu_preview::MenuPreview),
}

/// Asks one server on the interactive application's published runtime for
/// what the MCP menu shows, the same way [`call_live_mcp_tool`] calls a tool.
pub async fn ask_live_mcp_menu(
    live: LiveMcpCall<'_>,
    server_name: &str,
    ask: MenuFeatureAsk<'_>,
) -> Result<Option<MenuFeatureAnswer>, AskMcpError<FeatureRunError>> {
    let Some(mut lease) = AskMcpLease::take(live.runtime, live.seams, live.cancel) else {
        return Ok(None);
    };
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(live.seams, live.cancel);
    let generation = lease.runtime().generation().get();
    let discovery = DiscoveryRun {
        attach: live.seams.attach.as_ref(),
        seams: trogonai_harness_mcp::streamable_http::PostSeams {
            http: live.host.http(),
            clock: live.clock,
            timer: live.timer,
        },
        lifecycle: &lifecycle,
        access: Access::Unrestricted,
        runtime_generation: generation,
        waiters: &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
        environment: live.environment,
        app_version: live.app_version,
        limits: &live.seams.limits,
        reserved: &trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames,
        diagnostic: &trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic,
        reader: &NO_READER_FINISH,
        tracer: live.tracer,
    };
    activate_ask_mcp(lease.runtime(), discovery).await?;
    let at = lease.moment();
    let retiring_now = at.retiring.load(Ordering::Acquire);
    lease.pair();

    let publication = trogonai_harness_mcp::server_runtime::published_tools::ToolPublication {
        server_name: "",
        server_instructions: None,
        transport: trogonai_harness_mcp::contract::McpTransport::default(),
        protocol: trogonai_harness_mcp::protocol_negotiation::Protocol::default(),
        reserved: &trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames,
        tracer: live.tracer,
    };
    let control = mcp_runtime_adapter::connection_control(live.cancel.as_flag(), at.retiring.as_ref());
    let connect = mcp_runtime_adapter::server_connect(
        live.seams,
        &publication,
        &lifecycle,
        control,
        mcp_runtime_adapter::auth_effect_access(Access::Unrestricted, at.generation),
        live.environment,
        at.elicitation,
        trogonai_harness_mcp::streamable_http::PostSeams {
            http: live.host.http(),
            clock: live.clock,
            timer: live.timer,
        },
    );
    let resources_limits = resources::Limits::default();
    let prompts_limits = prompts::Limits::default();
    let catalog_limits = FeatureLimits {
        resources: &resources_limits,
        prompts: &prompts_limits,
    };
    let mut claimed = HashSet::new();
    let mut url_ask = InteractiveUrlAsk { urls: live.host.urls() };
    let responder = LiveHostInputResponder {
        urls: live.host.urls(),
        questions: NativeWorkerQuestioner {
            worker: live.worker,
            wake_ui: live.wake_ui,
            clock: live.clock,
            timer: live.timer,
            tracer: live.tracer,
            cancel: live.cancel,
        },
    };
    let query = FeatureQuery {
        connect,
        reader: &NO_READER_FINISH,
        catalog_limits,
        discovering: at.discovering,
    };
    let operation = FeatureOperation {
        connect,
        reader: &NO_READER_FINISH,
        catalog_limits,
        responder: Some(&responder),
        elicitation_host: None,
        retiring: Some(at.retiring.as_ref()),
        runtime: RuntimeStatus {
            discovering: at.discovering,
            retiring: retiring_now,
            legacy_url_generation: at.legacy_url_generation,
        },
        catalog_invalidated: false,
    };
    let watched = lease.watched();
    let Some(server) = watched.iter_mut().find(|entry| entry.server.config.name == server_name) else {
        return Err(AskMcpError::UnknownServer);
    };
    let answer = match ask {
        MenuFeatureAsk::Resources => {
            let resources = list_resources(
                &mut server.server,
                ResourceListing::Concrete,
                &mut server.subscription,
                &mut claimed,
                query,
            )
            .await
            .map_err(|error| AskMcpError::Query(error.into()))?;
            let templates = list_resources(
                &mut server.server,
                ResourceListing::Templates,
                &mut server.subscription,
                &mut claimed,
                query,
            )
            .await
            .map_err(|error| AskMcpError::Query(error.into()))?;
            MenuFeatureAnswer::Resources {
                resources: resources.items,
                templates: templates.items,
            }
        }
        MenuFeatureAsk::Prompts => MenuFeatureAnswer::Prompts(
            list_prompts(&mut server.server, &mut server.subscription, &mut claimed, query)
                .await
                .map_err(|error| AskMcpError::Query(error.into()))?
                .items,
        ),
        MenuFeatureAsk::ReadResource(uri) => {
            let result = read_resource(server, uri, &mut claimed, &mut url_ask, operation)
                .await
                .map_err(|error| AskMcpError::Query(error.into()))?;
            MenuFeatureAnswer::Preview(MenuPreview::of_resource(&result.contents))
        }
        MenuFeatureAsk::GetPrompt(name) => {
            let result = get_prompt(server, name, "{}", &mut claimed, &mut url_ask, operation)
                .await
                .map_err(|error| AskMcpError::Query(error.into()))?;
            MenuFeatureAnswer::Preview(MenuPreview::of_prompt(&result.messages))
        }
    };
    Ok(Some(answer))
}

/// Connects and discovers a candidate runtime before it can be published.
pub async fn prepare_live_mcp_runtime(runtime: &mut McpRuntime, live: LiveMcpConnect<'_>) -> Result<(), String> {
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(live.seams, live.cancel);
    let subscriptions = runtime
        .connect_all(DiscoveryRun {
            attach: live.seams.attach.as_ref(),
            seams: trogonai_harness_mcp::streamable_http::PostSeams {
                http: live.host.http(),
                clock: live.clock,
                timer: live.timer,
            },
            lifecycle: &lifecycle,
            access: Access::Unrestricted,
            runtime_generation: runtime.generation().get(),
            waiters: &trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters,
            environment: live.environment,
            app_version: live.app_version,
            limits: &live.seams.limits,
            reserved: &trogonai_harness_mcp::server_runtime::published_tools::NoReservedToolNames,
            diagnostic: &trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic,
            reader: &NO_READER_FINISH,
            tracer: live.tracer,
        })
        .await;
    drop(subscriptions);
    if let Some(server) = runtime.servers.iter().find(|server| {
        server.config.required && server.state == trogonai_harness_mcp::server_runtime::catalog::ServerState::Failed
    }) {
        return Err(format!(
            "required MCP server failed before publication: {}",
            server.config.name
        ));
    }
    Ok(())
}

fn guidance_policy<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
) -> trogonai_harness_mcp::server_runtime::authentication_notice::GuidancePolicy {
    GuidancePolicy {
        surface: if ctx.live_permission_worker.is_some() {
            GuidanceSurface::Interactive
        } else {
            GuidanceSurface::Cli
        },
        notices: true,
    }
}

pub(crate) async fn mcp_search_tools<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    search: SearchRequest<'_>,
    bounds: SearchBounds<'_>,
    access: Access<'_>,
) -> Result<SearchResult, AskMcpError<QueryError>> {
    mcp_search_tools_headless(&HeadlessMcpCallSeams::from_ctx(ctx), search, bounds, access).await
}

pub(crate) async fn mcp_tool_schema_json<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    name: &str,
    bounds: SchemaBounds<'_>,
    access: Access<'_>,
) -> Result<Option<ToolSchemaResult>, AskMcpError<QueryError>> {
    // Unlike its headless twin, this read leaves the payload's binding unset.
    let seams = HeadlessMcpCallSeams::from_ctx(ctx);
    with_headless_query!(
        &seams,
        access,
        guidance = GuidancePolicy::default(),
        else Err(AskMcpError::NoRuntime),
        |watched, query| tool_schema_json_by_name(watched, name, bounds, query)
    )
}

impl<'ctx, T: HttpTransport + Clone + 'static> crate::ask::run::AskContext<'ctx, T> {
    /// Copies one published MCP tool definition when the caller's binding is stale.
    ///
    /// # Errors
    ///
    /// Returns [`AskMcpError::Query`] when building the answer failed.
    pub async fn snapshot_mcp_definition(
        &self,
        name: &str,
        known: trogonai_harness_types::McpToolBinding,
        access: Access<'_>,
    ) -> Result<DefinitionSnapshot, AskMcpError<QueryError>> {
        let limits = &self.context_limits;
        let bounds = SchemaBounds {
            instructions: ContextBound {
                effective_bytes: limits.get(LimitName::McpServerInstructionsBytes).effective_bytes(),
                source: limits.get(LimitName::McpServerInstructionsBytes).source.label(),
            },
            schema: ContextBound {
                effective_bytes: limits.get(LimitName::McpSelectedSchemaBytes).effective_bytes(),
                source: limits.get(LimitName::McpSelectedSchemaBytes).source.label(),
            },
        };
        mcp_snapshot_tool(self, name, known, bounds, access).await
    }
}

/// A run with no runtime answers `.unavailable`, not an error.
pub(crate) async fn mcp_snapshot_tool<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    name: &str,
    known: McpToolBinding,
    bounds: SchemaBounds<'_>,
    access: Access<'_>,
) -> Result<DefinitionSnapshot, AskMcpError<QueryError>> {
    let Some(seams) = ask_mcp_seams(ctx) else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    let Some(mut lease) = AskMcpLease::take(&ctx.mcp, &seams, &ctx.cancel) else {
        return Ok(DefinitionSnapshot::Unavailable);
    };
    let at = lease.moment();
    if at.retiring.load(Ordering::Acquire) {
        return Ok(DefinitionSnapshot::Unavailable);
    }
    lease.pair();

    let cancel = ctx.cancel.clone();
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(&seams, &cancel);
    let publication = mcp_runtime_adapter::tool_publication(ctx);
    let control = mcp_runtime_adapter::connection_control(ctx.cancel.as_flag(), at.retiring.as_ref());
    let connect = mcp_runtime_adapter::server_connect(
        &seams,
        &publication,
        &lifecycle,
        control,
        mcp_runtime_adapter::auth_effect_access(access, at.generation),
        ctx.environment.as_ref(),
        at.elicitation,
        mcp_runtime_adapter::post_seams(ctx),
    );
    let permission_rules = ctx.permission_rules.clone();
    let revoked = RuleRevocation(&permission_rules);
    let mut claimed = HashSet::new();
    snapshot_tool_definition(
        lease.watched(),
        name,
        known,
        bounds,
        ToolQuery {
            guidance: trogonai_harness_mcp::server_runtime::authentication_notice::GuidancePolicy::default(),
            claimed: &mut claimed,
            connect,
            reader: &NO_READER_FINISH,
            revoked: &revoked,
            discovering: at.discovering,
        },
        at.generation,
        at.retiring.load(Ordering::Acquire),
    )
    .await
    .map_err(AskMcpError::Query)
}

pub(crate) async fn mcp_call_feature<T: HttpTransport + Clone + 'static>(
    ctx: &AskContext<'_, T>,
    request: FeatureRequest<'_>,
    options: FeatureCallOptions<'_>,
) -> Result<FeatureResult, AskMcpError<FeatureRunError>> {
    let Some(seams) = ask_mcp_seams(ctx) else {
        return Err(AskMcpError::NoRuntime);
    };
    let Some(mut lease) = AskMcpLease::take(&ctx.mcp, &seams, &ctx.cancel) else {
        return Err(AskMcpError::NoRuntime);
    };
    let cancel = ctx.cancel.clone();
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(&seams, &cancel);
    let generation = lease.runtime().generation().get();
    activate_ask_mcp(
        lease.runtime(),
        mcp_runtime_adapter::discovery_run(ctx, &seams, &lifecycle, generation),
    )
    .await?;
    let at = lease.moment();
    if !options.access.allows_feature_server(at.generation, request.server_name) {
        return Err(AskMcpError::UnknownServer);
    }
    let retiring_now = at.retiring.load(Ordering::Acquire);
    lease.pair();

    let publication = mcp_runtime_adapter::tool_publication(ctx);
    let control = mcp_runtime_adapter::connection_control(ctx.cancel.as_flag(), at.retiring.as_ref());
    let connect = mcp_runtime_adapter::server_connect(
        &seams,
        &publication,
        &lifecycle,
        control,
        mcp_runtime_adapter::auth_effect_access(options.access, at.generation),
        ctx.environment.as_ref(),
        at.elicitation,
        mcp_runtime_adapter::post_seams(ctx),
    );
    let resources_limits = resources::Limits::default();
    let prompts_limits = prompts::Limits::default();
    let completion_limits = completion::Limits::default();
    let mut claimed = HashSet::new();
    let mut ask = NobodyWaits;
    let run = FeatureRun {
        connect,
        reader: &NO_READER_FINISH,
        catalog_limits: FeatureLimits {
            resources: &resources_limits,
            prompts: &prompts_limits,
        },
        completion_limits: &completion_limits,
        retiring: Some(at.retiring.as_ref()),
        elicitation_host: None,
        runtime: RuntimeStatus {
            discovering: at.discovering,
            retiring: retiring_now,
            legacy_url_generation: at.legacy_url_generation,
        },
        catalog_invalidated: false,
    };
    let watched = lease.watched();
    let Some(index) = watched
        .iter()
        .position(|entry| entry.server.config.name == request.server_name)
    else {
        return Err(AskMcpError::UnknownServer);
    };
    call_feature_for_model(&mut watched[index], &mut claimed, request, options, &mut ask, run)
        .await
        .map_err(AskMcpError::Query)
}

#[cfg(test)]
mod tests;
