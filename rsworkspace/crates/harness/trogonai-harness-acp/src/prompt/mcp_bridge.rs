//! The turn's connection to its session's live MCP runtime.
//!
//! A call keeps the session's watched servers and original legacy URL registry
//! leased across transport and client callbacks. Synchronous callback witnesses
//! observe that guarded source and the session's published runtime facts instead
//! of reacquiring a lock the call already owns.
//!
//! Native approval is bound to the definition actually advertised to the model.
//! Catalog refresh or runtime replacement cannot transfer that approval to a
//! different definition, even when the tool name is unchanged.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use trogonai_harness_host::http::HttpTransport;
use trogonai_harness_mcp::call_result::CallResult;
use trogonai_harness_mcp::elicitation::LegacyUrlRetryDecision;
use trogonai_harness_mcp::features::{completion, prompts, resources};
use trogonai_harness_mcp::legacy_url_interaction::{FeatureInteraction, Interaction, InteractionError, Requested};
use trogonai_harness_mcp::legacy_url_registry::RuntimeStatus;
use trogonai_harness_mcp::runtime::{
    Access, CallMeta, CallOptions, DefinitionSnapshot, DirectorySearch, DirectoryServer, DirectoryTool,
    DynamicToolCaller, FeatureCallOptions, FeatureRequest, FeatureResult, InputResponder, RuntimeError, SearchResult,
    ToolSchemaResult, UpfrontTools, ValidationResult,
};
use trogonai_harness_mcp::server_runtime::authentication_notice::{GuidancePolicy, GuidanceSurface};
use trogonai_harness_mcp::server_runtime::feature_call::LegacyUrlAsk;
use trogonai_harness_mcp::server_runtime::feature_catalog_refresh::FeatureLimits;
use trogonai_harness_mcp::server_runtime::lookup::{Reach, has_tool_where};
use trogonai_harness_mcp::server_runtime::tool_definition_snapshot::snapshot_tool_definition;
use trogonai_harness_mcp::server_runtime::tool_queries::{
    QueryError, SchemaBounds, SearchBounds, SearchRequest, ToolQuery, directory_describe, directory_search,
    directory_servers, search_tools, tool_schema_json_by_name, upfront_tools, validate_tool_arguments_by_name,
};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::mcp_feature_run::{FeatureRun, FeatureRunError, call_feature_for_model};
use trogonai_harness_tooling::mcp_tool_run::{
    LegacyUrlToolAsk, ToolRun, ToolRunError, call_tool_by_name, call_tool_from_snapshot,
    refresh_before_advertised_call, stale_definition_failure,
};
use trogonai_harness_types::McpToolBinding;
use trogonai_harness_types::{ToolCallId, ToolLifecycleId, ToolName};

use crate::prompt::context::AcpContext;
use crate::prompt::elicitation_responder::AcpElicitationResponder;
use crate::prompt::mcp_runtime_adapter::{self, NoReaderFinish, RuleRevocation};
use crate::session_mcp::{OpenMcp, SessionMcp};

/// The MCP session held by the active turn.
#[must_use]
pub fn active_mcp<Transport>(ctx: &AcpContext<Transport>) -> SessionMcp {
    ctx.handles().session.mcp.clone()
}

/// `hasToolWithAccess`'s self-method body (`isDiscovering`, an
/// `OperationAccessGuard`, `lookupCallableTool`, then `refresh` and a second
/// `authorize`) is entirely
/// [`trogonai_harness_mcp::server_runtime::lookup::has_tool_where`]'s job now; this
/// function's own work is deciding what the catalog walk between those two
/// authority checks reads.
///
/// It reads [`SessionMcp::facts`], not the runtime. The snapshot answers the same question, as
/// of the end of the last call.
///
/// Takes the [`SessionMcp`] handle itself rather than `ctx: &AcpContext`: a
/// caller reaching this through a borrowed `AcpContext` (a `Ref` from a
/// shared turn) can call [`active_mcp`] inside that borrow's own synchronous
/// scope, clone the handle out, and drop the borrow before awaiting this
/// function, instead of holding it across the await the way a `ctx`
/// parameter on an `async fn` would force.
pub async fn mcp_has_tool(mcp: &SessionMcp, name: &str, access: Access<'_>) -> bool {
    let facts = mcp.facts().clone();
    let Some(catalog) = facts.catalog else {
        return false;
    };
    has_tool_where(
        |name| catalog.has_tool(name, Reach::Callable),
        name,
        access,
        facts.at.generation,
        facts.at.discovering,
    )
    .await
}

/// Publishes MCP progress without interrupting the call on a failed send.
pub fn on_mcp_progress<Transport>(ctx: &AcpContext<Transport>, lifecycle_id: &ToolLifecycleId, text: &str) {
    let _ = ctx.send_tool_call_progress_text(&lifecycle_id.call, Some(text));
}

/// Declines every legacy URL consent interaction met mid tool call when the
/// host cannot open a browser. Interactive ACP and native TUI use
/// [`InteractiveUrlAsk`] instead.
pub struct NobodyWaits;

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

/// Opens requested MCP URLs through the host, then retries the interrupted call.
pub struct InteractiveUrlAsk<'a> {
    urls: &'a dyn trogonai_harness_host::UrlOpener,
}

struct ClientConsentUrlAsk;

#[async_trait::async_trait(?Send)]
impl LegacyUrlToolAsk for ClientConsentUrlAsk {
    async fn ask(&mut self, interaction: &Interaction<'_>) -> Result<LegacyUrlRetryDecision, InteractionError> {
        let responses = interaction
            .responder
            .respond(
                &interaction.origin,
                &trogonai_harness_mcp::call_result::InputRequired {
                    input_requests_json: interaction.requests_json.to_owned(),
                    legacy_retry_without_responses: true,
                    legacy_url_phase: trogonai_harness_mcp::call_result::LegacyUrlPhase::Consent,
                    ..trogonai_harness_mcp::call_result::InputRequired::default()
                },
            )
            .await
            .map_err(InteractionError::Responder)?;
        let consent = trogonai_harness_mcp::mrtr::legacy_url_consent(
            interaction.requests,
            &responses,
            &trogonai_harness_mcp::mrtr::Limits::default(),
        )
        .map_err(|_| InteractionError::InvalidInputResponses)?;
        Ok(trogonai_harness_mcp::elicitation::decide_legacy_url_retry(
            consent,
            trogonai_harness_mcp::elicitation::LegacyUrlCompletionProof::None,
        ))
    }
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

/// Calls one published MCP tool from an ACP turn's live runtime.
///
/// Built for one of the model's calls. In a native session, a call to that
/// same tool reaches only the binding this step advertised, so an approval
/// never carries over to a changed definition. A call to any other name is
/// one the tool makes itself, such as a code-mode program's: the model never
/// selected it, it was validated against the live catalogue and judged by the
/// turn's gate before it got here, and it reaches the tool by name.
pub struct AcpLiveMcpCaller<Transport> {
    turn: Rc<RefCell<AcpContext<Transport>>>,
    tool_call_id: ToolCallId,
    call_name: ToolName,
    max_result_bytes: usize,
    cancel_flag: Arc<AtomicBool>,
}

impl<Transport> AcpLiveMcpCaller<Transport> {
    /// A caller bound to `turn` for the duration of one authorized tool call.
    #[must_use]
    pub fn new(
        turn: Rc<RefCell<AcpContext<Transport>>>,
        tool_call_id: ToolCallId,
        call_name: ToolName,
        max_result_bytes: usize,
        cancel_flag: Arc<AtomicBool>,
    ) -> Self {
        Self {
            turn,
            tool_call_id,
            call_name,
            max_result_bytes,
            cancel_flag,
        }
    }
}

struct AcpMcpProgress<'a, Transport> {
    caller: &'a AcpLiveMcpCaller<Transport>,
}

impl<Transport> trogonai_harness_mcp::contract::ProgressSink for AcpMcpProgress<'_, Transport> {
    fn report(&self, update: &trogonai_harness_mcp::contract::Progress) {
        if self.caller.cancel_flag.load(Ordering::Acquire) {
            return;
        }
        let _ = self.caller.turn.borrow().send_tool_call_progress_text(
            &self.caller.tool_call_id,
            Some(&trogonai_harness_agent::tool_runtime::mcp_progress_label(update)),
        );
    }
}

#[async_trait::async_trait(?Send)]
impl<Transport: HttpTransport + Clone + 'static> DynamicToolCaller for AcpLiveMcpCaller<Transport> {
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

impl<Transport: HttpTransport + Clone + 'static> AcpLiveMcpCaller<Transport> {
    /// The call, with what the request's `_meta` says about the calling
    /// tool call, whether this process or the embedding host owns the
    /// MCP connection.
    async fn call_live(
        &self,
        name: &str,
        arguments_json: &str,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        let broker = self.turn.borrow().handles().mcp_broker.clone();
        if let Some(broker) = broker {
            let cancel = trogonai_harness_host::CancelToken::from_flag(Arc::clone(&self.cancel_flag));
            let mut progress = |text: &str| {
                let _ = self
                    .turn
                    .borrow()
                    .send_tool_call_progress_text(&self.tool_call_id, Some(text));
            };
            let observed = self.announce_brokered(broker.origin(name));
            let result = broker
                .call_cancellable(
                    name,
                    arguments_json,
                    meta,
                    &cancel,
                    &mut progress,
                    observed
                        .as_ref()
                        .map(|call| call as &dyn crate::mcp_broker::EngineRequestObserver),
                )
                .await;
            if let Some(call) = observed {
                call.end(call_status(&result));
            }
            return result;
        }
        let detached = {
            let turn = self.turn.borrow();
            turn.detached()
        };
        let observed = self.announce(&detached, name).await;
        let responder = AcpElicitationResponder::for_client(
            Rc::clone(&self.turn),
            self.tool_call_id.clone(),
            Some(Arc::clone(&self.cancel_flag)),
            None,
        );
        let progress = AcpMcpProgress { caller: self };
        let options = CallOptions {
            requests: observed
                .as_ref()
                .map(|call| call as &dyn trogonai_harness_mcp::runtime::RequestObserver),
            cancel_flag: Some(self.cancel_flag.as_ref()),
            progress: Some(&progress),
            input_responder: responder.as_ref().map(|responder| responder as &dyn InputResponder),
            continuation: None,
            access: Access::Unrestricted,
            meta,
        };
        let result = mcp_call_tool_with_responder(
            &detached,
            name,
            arguments_json,
            OutputLimit {
                max_bytes: self.max_result_bytes,
            },
            options,
            responder.as_ref(),
            name == self.call_name.as_str(),
        )
        .await
        .map_err(|error| RuntimeError::failed(format!("{error:?}")));
        if let Some(call) = observed {
            call.end(call_status(&result));
        }
        result
    }
}

fn call_status(result: &Result<Option<CallResult>, RuntimeError>) -> &'static str {
    match result {
        Ok(Some(answer)) => match answer.status {
            trogonai_harness_mcp::call_result::CallStatus::Success => "success",
            trogonai_harness_mcp::call_result::CallStatus::ToolFailure => "toolFailure",
            trogonai_harness_mcp::call_result::CallStatus::ProtocolFailure => "protocolFailure",
            trogonai_harness_mcp::call_result::CallStatus::InputRequired => "inputRequired",
        },
        Ok(None) => "unavailable",
        Err(_) => "error",
    }
}

impl<Transport: HttpTransport + Clone + 'static> AcpLiveMcpCaller<Transport> {
    fn announce_brokered(&self, origin: Option<crate::mcp_broker::McpToolOrigin>) -> Option<crate::hooks::McpCall> {
        let origin = origin?;
        let turn = self.turn.borrow();
        let hooks = turn.handles().hooks.as_ref()?;
        Some(hooks.mcp_call(
            turn.session_id().clone(),
            turn.turn_id(),
            &self.tool_call_id,
            &origin.server,
            &origin.tool,
        ))
    }

    async fn announce(&self, context: &AcpContext<Transport>, name: &str) -> Option<crate::hooks::McpCall> {
        let handles = context.handles();
        let hooks = handles.hooks.as_ref()?;
        let mcp = active_mcp(context);
        let mut guard = mcp.lock().await;
        let open = guard.open()?;
        let tool = open.watched.iter().find_map(|watched| {
            watched
                .server
                .connection
                .tool_catalog
                .tools
                .iter()
                .find(|tool| tool.prefixed_name == name)
        })?;
        Some(hooks.mcp_call(
            handles.session.session_id.clone(),
            context.turn_id(),
            &self.tool_call_id,
            &tool.server_name,
            &tool.original_name,
        ))
    }
}

/// What a forward answers when its session has no active runtime, or, for
/// [`mcp_call_feature`] only, when the runtime it has names no server by the
/// requested name.
///
/// This crate's decomposition makes the runtime a `Rc<RefCell<Option<McpRuntime>>>` that a
/// forward borrows explicitly, so the two failure shapes have to be named. Three of the five
/// forwards ([`mcp_validate_tool`], [`mcp_call_tool`], [`mcp_tool_schema_json`]) already answer
/// "not available" with a value their own return type carries
/// (`ValidationResult::NotAvailable`, `None`, `None`) and need no wrapper; [`mcp_search_tools`]
/// and [`mcp_call_feature`] have no such value in [`QueryError`] or [`FeatureRunError`] (both
/// read in full to check), so they report `NoRuntime` here instead. See this module's doc
/// comment for why `UnknownServer` exists at all.
#[derive(Debug)]
pub enum WithoutMcp<E> {
    /// The session's `McpRuntime` cell was empty.
    NoRuntime,
    /// [`mcp_call_feature`]'s `request.server_name` named no server this
    /// session's runtime holds.
    UnknownServer,
    /// Building the answer failed for a reason the underlying function
    /// names.
    Query(E),
}

/// Runs `$body` against the session's MCP runtime, with `$watched` and
/// `$query` ready for one catalogue query and `$at` and `$retiring` in scope
/// for whatever the answer needs from the runtime. Returns `$none` from the
/// enclosing function when no runtime is attached. The short form runs one
/// query, `$read`, and answers what it answers.
///
/// The one copy of the session-guard, connection and revocation setup the
/// catalogue queries share. A macro rather than a function because the query
/// borrows locals the read's future also holds.
macro_rules! with_acp_query {
    ($ctx:expr, $access:expr, else $none:expr, |$watched:ident, $query:ident| $read:expr) => {
        with_acp_query!($ctx, $access, else $none, |at, retiring, $watched, $query| $read.await)
    };
    (
        $ctx:expr,
        $access:expr,
        else $none:expr,
        |$at:ident, $retiring:ident, $watched:ident, $query:ident| $body:expr
    ) => {{
        let ctx = $ctx;
        let mcp = active_mcp(ctx);
        let hidden = crate::prompt_hooks::hidden_tool_names(&ctx.handles().session);
        let mut guard = mcp.lock().await;
        let Some((open, seams)) = guard.open().zip(ctx.handles().session.mcp_seams.as_deref())
        else {
            return $none;
        };
        let OpenMcp {
            at: $at,
            retiring: $retiring,
            mut watched,
            ..
        } = open;
        let cancel_token = ctx.handles().session.cancel_token.clone();
        let publication = mcp_runtime_adapter::tool_publication(ctx);
        let lifecycle = mcp_runtime_adapter::credential_lifecycle(seams, &cancel_token);
        let control = mcp_runtime_adapter::connection_control(
            ctx.handles().session.cancel_flag.as_ref(),
            $retiring.as_ref(),
        );
        let access_effect = mcp_runtime_adapter::auth_effect_access($access, $at.generation);
        let post_seams = mcp_runtime_adapter::post_seams(ctx);
        let connect = mcp_runtime_adapter::server_connect(
            &publication,
            &lifecycle,
            control,
            access_effect,
            ctx.handles().host.environment.as_ref(),
            &seams.app_version,
            &seams.limits,
            $at.elicitation,
            post_seams,
        );
        let mut claimed = HashSet::new();
        let permission_rules = ctx
            .handles()
            .session
            .settings
            .borrow()
            .permission_rules
            .clone();
        let revoked = RuleRevocation {
            rules: &permission_rules,
            hidden: &hidden,
        };
        let $watched = &mut watched;
        let $query = ToolQuery {
            guidance: guidance_policy(ctx),
            claimed: &mut claimed,
            connect,
            reader: &NoReaderFinish,
            revoked: &revoked,
            discovering: $at.discovering,
        };
        $body
    }};
}

/// Validates an MCP tool, returning unavailable when the turn has no MCP runtime.
pub async fn mcp_validate_tool<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    arguments_json: &str,
    access: Access<'_>,
) -> Result<ValidationResult, QueryError> {
    with_acp_query!(ctx, access, else Ok(ValidationResult::NotAvailable), |watched, query| {
        validate_tool_arguments_by_name(watched, name, arguments_json, query)
    })
}

/// A query that could not be answered, as the runtime error a catalogue
/// reader reports.
pub(super) fn query_failed(error: QueryError) -> RuntimeError {
    RuntimeError::failed(format!("{error:?}"))
}

/// The servers a code-mode program may reach; none when no runtime is
/// attached.
pub async fn mcp_directory_servers<Transport>(
    ctx: &AcpContext<Transport>,
    access: Access<'_>,
) -> Result<Vec<DirectoryServer>, RuntimeError> {
    with_acp_query!(ctx, access, else Ok(Vec::new()), |watched, query| {
        directory_servers(watched, query)
    })
    .map_err(query_failed)
}

/// The tools a turn offers from its first request, selected, within `budget`
/// bytes of schema; none, and search kept, when no runtime is attached.
pub async fn mcp_upfront_tools<Transport>(
    ctx: &AcpContext<Transport>,
    budget: usize,
    bounds: SchemaBounds<'_>,
) -> Result<UpfrontTools, RuntimeError> {
    with_acp_query!(ctx, Access::Unrestricted, else Ok(UpfrontTools::default()), |watched, query| {
        upfront_tools(watched, budget, bounds, query)
    })
    .map_err(query_failed)
}

/// The tools that answer a code-mode program's search; none when no runtime
/// is attached.
pub async fn mcp_directory_search<Transport>(
    ctx: &AcpContext<Transport>,
    search: DirectorySearch<'_>,
    access: Access<'_>,
) -> Result<Vec<DirectoryTool>, RuntimeError> {
    with_acp_query!(ctx, access, else Ok(Vec::new()), |watched, query| {
        directory_search(watched, search, query)
    })
    .map_err(query_failed)
}

/// One tool with its input schema for a code-mode program; none when no
/// runtime is attached.
pub async fn mcp_directory_describe<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    access: Access<'_>,
) -> Result<Option<DirectoryTool>, RuntimeError> {
    with_acp_query!(ctx, access, else Ok(None), |watched, query| {
        directory_describe(watched, name, query)
    })
    .map_err(query_failed)
}

/// Calls an MCP tool by name, returning `Ok(None)` when no runtime or
/// published tool is available.
///
/// For a subagent child, whose one caller serves its whole turn: the step's
/// advertisement belongs to the parent, and a code-mode program's calls were
/// never advertised. Each call was admitted against the live catalogue and the
/// turn's gate first, as a CLI child's is.
pub async fn mcp_call_tool<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    arguments_json: &str,
    limit: OutputLimit,
    options: CallOptions<'_>,
) -> Result<Option<CallResult>, ToolRunError> {
    mcp_call_tool_with_responder(ctx, name, arguments_json, limit, options, None, false).await
}

/// Calls the tool `tool` publishes on `server` for the host itself, the one
/// path that reaches a prompt-hook tool the model is not shown.
pub async fn mcp_call_host_tool<Transport>(
    ctx: &AcpContext<Transport>,
    server: &str,
    tool: &str,
    arguments_json: &str,
    limit: OutputLimit,
) -> Result<Option<CallResult>, ToolRunError> {
    let Some(name) = active_mcp(ctx)
        .facts()
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.published_name(server, tool))
        .map(str::to_owned)
    else {
        return Ok(None);
    };
    let options = CallOptions {
        requests: None,
        cancel_flag: Some(ctx.handles().session.cancel_flag.as_ref()),
        progress: None,
        input_responder: None,
        continuation: None,
        // The host's own call reaches the session's whole MCP surface, as the
        // model's calls do.
        access: Access::Unrestricted,
        meta: CallMeta::default(),
    };
    call_published_tool(ctx, &name, arguments_json, limit, options, None, false).await
}

/// Whether `name` is one of the session's prompt-hook tools, which only the
/// host may call.
fn hidden_from_model<Transport>(ctx: &AcpContext<Transport>, name: &str) -> bool {
    let session = &ctx.handles().session;
    let hooks = session.prompt_hooks.borrow();
    let Some(hooks) = hooks.as_ref() else {
        return false;
    };
    let facts = session.mcp.facts();
    facts
        .catalog
        .as_ref()
        .and_then(|catalog| catalog.published_tool(name))
        .is_some_and(|(server, tool)| hooks.config().hides(&server.identity.name, &tool.original_name))
}

async fn mcp_call_tool_with_responder<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    arguments_json: &str,
    limit: OutputLimit,
    options: CallOptions<'_>,
    responder: Option<&AcpElicitationResponder<Transport>>,
    // Whether this is the model's own call, held to the binding it was shown.
    pins_advertised: bool,
) -> Result<Option<CallResult>, ToolRunError> {
    // Every call but the host's own comes through here, so a hook tool the
    // model found some other way is still answered as unknown.
    if hidden_from_model(ctx, name) {
        return Ok(None);
    }
    call_published_tool(ctx, name, arguments_json, limit, options, responder, pins_advertised).await
}

async fn call_published_tool<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    arguments_json: &str,
    limit: OutputLimit,
    options: CallOptions<'_>,
    responder: Option<&AcpElicitationResponder<Transport>>,
    pins_advertised: bool,
) -> Result<Option<CallResult>, ToolRunError> {
    let advertised_binding = if ctx.native_mcp_admission.is_some() && pins_advertised {
        let Some(binding) = ctx.mcp_advertisement.binding(name) else {
            return Ok(None);
        };
        Some(binding)
    } else {
        None
    };
    let mcp = active_mcp(ctx);
    let mut guard = mcp.lock().await;
    let Some((open, seams)) = guard.open().zip(ctx.handles().session.mcp_seams.as_deref()) else {
        return Ok(None);
    };
    let OpenMcp {
        at,
        retiring: retiring_arc,
        mut watched,
        legacy_urls,
    } = open;
    let retiring_now = retiring_arc.load(Ordering::Acquire);
    let call_identity = Rc::new(super::mcp_catalog::CallMcpIdentity::new(
        mcp.clone(),
        at,
        &watched,
        legacy_urls.shared(),
        Arc::clone(&retiring_arc),
        &ctx.handles().host,
        Rc::new(crate::legacy_url::LegacyUrlSink::new(
            Rc::clone(&ctx.handles().legacy_urls),
            ctx.handles().writer.clone(),
        )),
    ));
    let _cleanup = call_identity.cleanup_on_return();
    if let Some(responder) = responder {
        responder.bind_runtime(call_identity.clone());
    }
    let cancel_token = ctx.handles().session.cancel_token.clone();
    let publication = mcp_runtime_adapter::tool_publication(ctx);
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(seams, &cancel_token);
    let control =
        mcp_runtime_adapter::connection_control(ctx.handles().session.cancel_flag.as_ref(), retiring_arc.as_ref());
    let access_effect = mcp_runtime_adapter::auth_effect_access(options.access, at.generation);
    let post_seams = mcp_runtime_adapter::post_seams(ctx);
    let connect = mcp_runtime_adapter::server_connect(
        &publication,
        &lifecycle,
        control,
        access_effect,
        ctx.handles().host.environment.as_ref(),
        &seams.app_version,
        &seams.limits,
        at.elicitation,
        post_seams,
    );
    let mut claimed = HashSet::new();
    let mut by_identity = std::collections::HashMap::new();
    // An approval cannot transfer to a replacement runtime or changed definition.
    let admitted_snapshot = if let Some(known) = advertised_binding {
        refresh_before_advertised_call(
            &mut watched,
            name,
            &mut claimed,
            &mut by_identity,
            connect,
            &NoReaderFinish,
        )
        .await?;
        let Some((index, snapshot)) = watched
            .iter()
            .enumerate()
            .find_map(|(index, watched)| {
                watched.server.connection.tool_catalog.tools.iter().find_map(|tool| {
                    (tool.prefixed_name == name
                        && trogonai_harness_mcp::server_runtime::tool_binding::binding_for_snapshot(
                            at.generation,
                            &watched.server,
                            tool,
                        )
                        .same_definition(known))
                    .then(|| {
                        trogonai_harness_mcp::server_runtime::catalog::ToolCallSnapshot::of(&watched.server, tool)
                            .map(|snapshot| (index, snapshot))
                    })
                })
            })
            .transpose()?
        else {
            return Ok(Some(stale_definition_failure(limit, name)));
        };
        Some((index, snapshot))
    } else {
        None
    };
    let mut browser_ask = InteractiveUrlAsk {
        urls: ctx.handles().host.platform.urls(),
    };
    let mut client_ask = ClientConsentUrlAsk;
    let ask: &mut dyn LegacyUrlToolAsk = if responder.is_some() {
        &mut client_ask
    } else {
        &mut browser_ask
    };
    let run = ToolRun {
        connect,
        reader: &NoReaderFinish,
        arguments_json,
        limit,
        retiring: Some(retiring_arc.as_ref()),
        host: Some(call_identity.as_ref()),
        runtime: RuntimeStatus {
            discovering: at.discovering,
            retiring: retiring_now,
            legacy_url_generation: at.legacy_url_generation,
        },
        catalog_invalidated: false,
        options,
    };
    if let Some((index, mut snapshot)) = admitted_snapshot {
        trogonai_harness_mcp::features::tools::validate_arguments(
            arguments_json,
            &trogonai_harness_mcp::features::tools::Limits::default(),
        )
        .map_err(|_| ToolRunError::InvalidToolArguments)?;
        call_tool_from_snapshot(
            &mut watched[index],
            &mut snapshot,
            &mut claimed,
            &mut by_identity,
            run,
            ask,
        )
        .await
        .map(Some)
    } else {
        call_tool_by_name(&mut watched, name, &mut claimed, run, ask).await
    }
}

fn guidance_policy<Transport>(
    ctx: &AcpContext<Transport>,
) -> trogonai_harness_mcp::server_runtime::authentication_notice::GuidancePolicy {
    let notices = ctx.handles().connection.borrow().client_notices;
    GuidancePolicy {
        surface: GuidanceSurface::Acp,
        notices,
    }
}

/// Searches the MCP tool catalog, failing with [`WithoutMcp::NoRuntime`] when no runtime is
/// attached.
pub async fn mcp_search_tools<Transport>(
    ctx: &AcpContext<Transport>,
    search: SearchRequest<'_>,
    bounds: SearchBounds<'_>,
    access: Access<'_>,
) -> Result<SearchResult, WithoutMcp<QueryError>> {
    with_acp_query!(ctx, access, else Err(WithoutMcp::NoRuntime), |watched, query| {
        search_tools(watched, search, bounds, query)
    })
    .map_err(WithoutMcp::Query)
}

/// Returns a tool schema, or `Ok(None)` when no MCP runtime is attached.
pub async fn mcp_tool_schema_json<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    bounds: SchemaBounds<'_>,
    access: Access<'_>,
) -> Result<Option<ToolSchemaResult>, QueryError> {
    with_acp_query!(ctx, access, else Ok(None), |at, retiring, watched, query| {
        let mut selected = tool_schema_json_by_name(&mut *watched, name, bounds, query).await?;
        if let Some(ToolSchemaResult::Selected(payload)) = &mut selected {
            payload.binding = watched.iter().find_map(|watched| {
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
    })
}

/// Calls an MCP feature, failing with [`WithoutMcp::NoRuntime`] when no runtime is attached.
pub async fn mcp_call_feature<Transport>(
    ctx: &AcpContext<Transport>,
    request: FeatureRequest<'_>,
    options: FeatureCallOptions<'_>,
) -> Result<FeatureResult, WithoutMcp<FeatureRunError>> {
    let mcp = active_mcp(ctx);
    let mut guard = mcp.lock().await;
    let Some((open, seams)) = guard.open().zip(ctx.handles().session.mcp_seams.as_deref()) else {
        return Err(WithoutMcp::NoRuntime);
    };
    let OpenMcp {
        at,
        retiring: retiring_arc,
        mut watched,
        ..
    } = open;
    let retiring_now = retiring_arc.load(Ordering::Acquire);
    let cancel_token = ctx.handles().session.cancel_token.clone();
    let publication = mcp_runtime_adapter::tool_publication(ctx);
    let lifecycle = mcp_runtime_adapter::credential_lifecycle(seams, &cancel_token);
    let control =
        mcp_runtime_adapter::connection_control(ctx.handles().session.cancel_flag.as_ref(), retiring_arc.as_ref());
    let access_effect = mcp_runtime_adapter::auth_effect_access(options.access, at.generation);
    let post_seams = mcp_runtime_adapter::post_seams(ctx);
    let connect = mcp_runtime_adapter::server_connect(
        &publication,
        &lifecycle,
        control,
        access_effect,
        ctx.handles().host.environment.as_ref(),
        &seams.app_version,
        &seams.limits,
        at.elicitation,
        post_seams,
    );
    let resources_limits = resources::Limits::default();
    let prompts_limits = prompts::Limits::default();
    let completion_limits = completion::Limits::default();
    let mut claimed = HashSet::new();
    let Some(index) = watched
        .iter()
        .position(|entry| entry.server.config.name == request.server_name)
    else {
        return Err(WithoutMcp::UnknownServer);
    };
    let mut ask = InteractiveUrlAsk {
        urls: ctx.handles().host.platform.urls(),
    };
    let run = FeatureRun {
        connect,
        reader: &NoReaderFinish,
        catalog_limits: FeatureLimits {
            resources: &resources_limits,
            prompts: &prompts_limits,
        },
        completion_limits: &completion_limits,
        retiring: Some(retiring_arc.as_ref()),
        elicitation_host: None,
        runtime: RuntimeStatus {
            discovering: at.discovering,
            retiring: retiring_now,
            legacy_url_generation: at.legacy_url_generation,
        },
        catalog_invalidated: false,
    };
    call_feature_for_model(&mut watched[index], &mut claimed, request, options, &mut ask, run)
        .await
        .map_err(WithoutMcp::Query)
}

/// Snapshots a tool definition, returning [`DefinitionSnapshot::Unavailable`] without a
/// runtime.
pub async fn mcp_snapshot_tool<Transport>(
    ctx: &AcpContext<Transport>,
    name: &str,
    known: McpToolBinding,
    bounds: SchemaBounds<'_>,
    access: Access<'_>,
) -> Result<DefinitionSnapshot, WithoutMcp<QueryError>> {
    with_acp_query!(
        ctx,
        access,
        else Ok(DefinitionSnapshot::Unavailable),
        |at, retiring, watched, query| {
            snapshot_tool_definition(
                watched,
                name,
                known,
                bounds,
                query,
                at.generation,
                retiring.load(Ordering::Acquire),
            )
            .await
            .map_err(WithoutMcp::Query)
        }
    )
}

#[cfg(test)]
mod tests;
