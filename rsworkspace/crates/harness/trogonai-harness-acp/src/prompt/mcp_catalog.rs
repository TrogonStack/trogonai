//! Session-bound MCP discovery and the tools actually offered to one model step.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use trogonai_harness_config::context_limits::Name;
use trogonai_harness_contracts::provider::{
    DynamicFunctionTool, EventStream, ProviderError, ProviderRequest, StreamProvider,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_mcp::runtime::{
    Access, DirectorySearch, DirectoryServer, DirectoryTool, DynamicToolAdmission, DynamicToolCatalog,
    DynamicToolDirectory, RuntimeError, SearchResult, ToolSchemaResult, ValidationResult,
};
use trogonai_harness_mcp::server_runtime::tool_queries::{SchemaBounds, SearchBounds, SearchRequest};
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_types::{McpToolBinding, ModelId, ToolName};

use super::context::{AcpContext, CapturedTurnPolicy};
use super::mcp_bridge::{
    WithoutMcp, mcp_directory_describe, mcp_directory_search, mcp_directory_servers, mcp_has_tool, mcp_search_tools,
    mcp_tool_schema_json, mcp_upfront_tools, mcp_validate_tool, query_failed,
};
use crate::prompt_seam::PromptHandles;

pub(super) struct SessionMcpCatalog<Transport> {
    context: AcpContext<Transport>,
}

impl<Transport> SessionMcpCatalog<Transport> {
    pub(super) fn new(handles: PromptHandles<Transport>, captured: CapturedTurnPolicy) -> Self {
        Self {
            context: AcpContext::new(handles, captured),
        }
    }

    fn bound(&self, name: Name) -> ContextBound<'static> {
        let resolved = self.context.handles().context_limits.get(name);
        ContextBound {
            effective_bytes: resolved.effective_bytes(),
            source: resolved.source.label(),
        }
    }

    /// The tools this turn offers from its first request, within the session's budget.
    ///
    /// Nothing is advertised here; a catalog that cannot be read offers nothing and keeps search.
    pub(super) async fn upfront_tools(&self) -> trogonai_harness_mcp::runtime::UpfrontTools {
        if self.cancelled(None) {
            return trogonai_harness_mcp::runtime::UpfrontTools::default();
        }
        let budget = self.bound(Name::McpUpfrontSchemaBytes).effective_bytes;
        let bounds = SchemaBounds {
            instructions: self.bound(Name::McpServerInstructionsBytes),
            schema: self.bound(Name::McpSelectedSchemaBytes),
        };
        mcp_upfront_tools(&self.context, budget, bounds)
            .await
            .unwrap_or_default()
    }

    fn cancelled(&self, cancel: Option<&CancelToken>) -> bool {
        self.context.handles().session.cancel_token.is_cancelled() || cancel.is_some_and(CancelToken::is_cancelled)
    }
}

#[async_trait(?Send)]
impl<Transport> DynamicToolCatalog for SessionMcpCatalog<Transport> {
    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        if self.cancelled(cancel) {
            return Err(RuntimeError::failed("cancelled"));
        }
        let result = mcp_search_tools(
            &self.context,
            SearchRequest { text: query, limit },
            SearchBounds {
                description: self.bound(Name::McpDescriptionBytes),
                result: self.bound(Name::McpSearchResultBytes),
            },
            access,
        )
        .await;
        if self.cancelled(cancel) {
            return Err(RuntimeError::failed("cancelled"));
        }
        match result {
            Ok(result) => Ok(result),
            Err(WithoutMcp::NoRuntime | WithoutMcp::UnknownServer) => Ok(SearchResult {
                model_output: trogonai_harness_tooling::mcp_dispatch_args::NO_MCP_RUNTIME.to_owned(),
                notice: None,
                selected_tools: Vec::new(),
            }),
            Err(WithoutMcp::Query(error)) => Err(query_failed(error)),
        }
    }

    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        if self.cancelled(cancel) {
            return Err(RuntimeError::failed("cancelled"));
        }
        let result = mcp_tool_schema_json(
            &self.context,
            name,
            SchemaBounds {
                instructions: self.bound(Name::McpServerInstructionsBytes),
                schema: self.bound(Name::McpSelectedSchemaBytes),
            },
            access,
        )
        .await
        .map_err(query_failed);
        if self.cancelled(cancel) {
            return Err(RuntimeError::failed("cancelled"));
        }
        result
    }
}

/// Reads the session's catalogue for code-mode programs, over the same
/// session context as its [`SessionMcpCatalog`].
///
/// A type of its own because its reads answer differently: data for a
/// program, empty when there is no runtime, where the catalogue's search
/// answers the model in prose.
pub(super) struct SessionMcpDirectory<Transport>(Arc<SessionMcpCatalog<Transport>>);

impl<Transport> SessionMcpDirectory<Transport> {
    pub(super) fn new(catalog: Arc<SessionMcpCatalog<Transport>>) -> Self {
        Self(catalog)
    }

    /// The session's context, unless the turn was cancelled.
    fn context(&self) -> Result<&AcpContext<Transport>, RuntimeError> {
        if self.0.cancelled(None) {
            return Err(RuntimeError::failed("cancelled"));
        }
        Ok(&self.0.context)
    }
}

#[async_trait(?Send)]
impl<Transport> DynamicToolDirectory for SessionMcpDirectory<Transport> {
    async fn servers(&self, access: Access<'_>) -> Result<Vec<DirectoryServer>, RuntimeError> {
        mcp_directory_servers(self.context()?, access).await
    }

    async fn search(
        &self,
        search: DirectorySearch<'_>,
        access: Access<'_>,
    ) -> Result<Vec<DirectoryTool>, RuntimeError> {
        mcp_directory_search(self.context()?, search, access).await
    }

    async fn describe(&self, name: &str, access: Access<'_>) -> Result<Option<DirectoryTool>, RuntimeError> {
        mcp_directory_describe(self.context()?, name, access).await
    }
}

#[async_trait(?Send)]
impl<Transport> DynamicToolAdmission for SessionMcpCatalog<Transport> {
    async fn has(&self, name: &str, access: Access<'_>) -> bool {
        !self.cancelled(None) && mcp_has_tool(&self.context.handles().session.mcp, name, access).await
    }

    async fn validate(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        if self.cancelled(None) {
            return Ok(ValidationResult::NotAvailable);
        }
        mcp_validate_tool(&self.context, name, arguments_json, access)
            .await
            .map_err(query_failed)
    }
}

#[derive(Clone, Default)]
pub(super) struct StepMcpAdvertisement(Arc<Mutex<Vec<DynamicFunctionTool>>>);

impl StepMcpAdvertisement {
    pub(super) fn contains(&self, name: &ToolName) -> bool {
        self.0
            .lock()
            .is_ok_and(|tools| tools.iter().any(|tool| &tool.name == name))
    }

    pub(super) fn binding(&self, name: &str) -> Option<McpToolBinding> {
        self.0
            .lock()
            .ok()?
            .iter()
            .find_map(|tool| (tool.name.as_str() == name).then_some(tool.mcp_binding).flatten())
    }

    pub(super) fn record_resolved(
        &self,
        name: &ToolName,
        payload: &trogonai_harness_mcp::runtime::SchemaPayload,
    ) -> Result<bool, RuntimeError> {
        let Ok(schema) = serde_json::from_str::<serde_json::Value>(&payload.model_output) else {
            return Ok(false);
        };
        let Some(description) = schema["description"].as_str() else {
            return Ok(false);
        };
        if schema["name"].as_str() != Some(name.as_str())
            || !schema["inputSchema"].is_object()
            || payload.binding.is_none()
        {
            return Ok(false);
        }
        let mut tools = self
            .0
            .lock()
            .map_err(|_| RuntimeError::failed("MCP advertisement is unavailable"))?;
        tools.retain(|tool| &tool.name != name);
        tools.push(DynamicFunctionTool {
            name: name.clone(),
            description: description.to_owned(),
            input_schema: schema["inputSchema"].clone(),
            mcp_binding: payload.binding,
        });
        Ok(true)
    }

    fn replace(&self, request: &ProviderRequest) -> Result<(), ProviderError> {
        let mut tools = self
            .0
            .lock()
            .map_err(|_| ProviderError::Malformed("MCP step advertisement is unavailable".to_owned()))?;
        *tools = request.selected_dynamic.clone();
        Ok(())
    }

    /// Wraps a turn's `provider` so each request it sends sets this step's
    /// advertisement and becomes the session's `last_turn` request.
    pub(super) fn recording(
        &self,
        provider: Arc<dyn StreamProvider>,
        last_turn: &super::context_compaction::LastTurnRequest,
        clock: Arc<dyn trogonai_harness_host::Clock>,
    ) -> Arc<dyn StreamProvider> {
        Arc::new(RecordingProvider {
            provider,
            advertisement: self.clone(),
            last_turn: last_turn.clone(),
            clock,
        })
    }
}

struct RecordingProvider {
    provider: Arc<dyn StreamProvider>,
    advertisement: StepMcpAdvertisement,
    last_turn: super::context_compaction::LastTurnRequest,
    clock: Arc<dyn trogonai_harness_host::Clock>,
}

pub(super) struct CallMcpIdentity {
    session: crate::session_mcp::SessionMcp,
    generation: u64,
    witnesses: RefCell<Vec<(String, trogonai_harness_mcp::runtime::InputIdentityWitness)>>,
    sources: RefCell<Vec<(String, trogonai_harness_mcp::legacy_url_registry::SourceWitness)>>,
    issued: RefCell<Vec<trogonai_harness_mcp::legacy_url_completion::Candidate>>,
    registry: Rc<RefCell<trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry>>,
    at: crate::session_mcp::RuntimeMoment,
    retiring: Arc<std::sync::atomic::AtomicBool>,
    clock: Arc<dyn trogonai_harness_host::Clock>,
    tracer: Arc<trogonai_harness_host::Tracer>,
    sink: Rc<dyn trogonai_harness_mcp::call_result::LegacyUrlCompletionSink>,
}

impl CallMcpIdentity {
    pub(super) fn cleanup_on_return(&self) -> CallMcpCleanup<'_> {
        CallMcpCleanup(self)
    }

    fn finish_issued(&self) {
        let mut registry = self.registry.borrow_mut();
        for candidate in self.issued.borrow_mut().drain(..) {
            registry.mark_wire_handled(&trogonai_harness_mcp::legacy_url_completion::WireCompletionIdentity {
                server_name: &candidate.server_name,
                elicitation_id: &candidate.elicitation_id,
                runtime_generation: candidate.runtime_generation,
                connection_generation: candidate.connection_generation,
                client_generation: candidate.client_generation,
                auth_generation: candidate.auth_generation,
            });
        }
    }

    pub(super) fn new(
        session: crate::session_mcp::SessionMcp,
        at: crate::session_mcp::RuntimeMoment,
        watched: &[trogonai_harness_mcp::server_runtime::catalog_refresh::WatchedServer<'_>],
        registry: Rc<RefCell<trogonai_harness_mcp::legacy_url_registry::LegacyUrlRegistry>>,
        retiring: Arc<std::sync::atomic::AtomicBool>,
        host: &crate::server::ServerHost,
        sink: Rc<dyn trogonai_harness_mcp::call_result::LegacyUrlCompletionSink>,
    ) -> Self {
        let witnesses = watched
            .iter()
            .filter_map(|watched| {
                let server = &watched.server;
                trogonai_harness_mcp::server_runtime::catalog_identity::input_identity_witness(
                    std::slice::from_ref(server),
                    &server.config.name,
                    trogonai_harness_mcp::server_runtime::catalog_identity::RuntimeIdentity {
                        generation: at.legacy_url_generation,
                        discovering: at.discovering,
                        retiring: false,
                    },
                )
                .map(|witness| (server.config.name.clone(), witness))
            })
            .collect();
        Self {
            session,
            generation: at.generation,
            witnesses: RefCell::new(witnesses),
            sources: RefCell::new(
                watched
                    .iter()
                    .map(|watched| {
                        (
                            watched.server.config.name.clone(),
                            trogonai_harness_mcp::legacy_url_registry::SourceWitness::of(&watched.server),
                        )
                    })
                    .collect(),
            ),
            registry,
            issued: RefCell::new(Vec::new()),
            at,
            retiring,
            clock: Arc::clone(&host.clock),
            tracer: Arc::clone(&host.tracer),
            sink,
        }
    }

    fn status(&self) -> trogonai_harness_mcp::legacy_url_registry::RuntimeStatus {
        let facts = self.session.facts();
        trogonai_harness_mcp::legacy_url_registry::RuntimeStatus {
            discovering: facts.at.discovering,
            retiring: facts.at.generation != self.generation || self.retiring.load(Ordering::Acquire),
            legacy_url_generation: facts.at.legacy_url_generation,
        }
    }

    fn with_check<T>(
        &self,
        source: trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        runtime_generation: u64,
        decide: impl FnOnce(&trogonai_harness_mcp::legacy_url_registry::WitnessCheck<'_>) -> T,
    ) -> T {
        let sources = self.sources.borrow();
        let check = trogonai_harness_mcp::legacy_url_registry::WitnessCheck {
            status: self.status(),
            witness: sources
                .iter()
                .find_map(|(name, witness)| (name == source.server_name).then_some(witness)),
            identity: trogonai_harness_mcp::legacy_url_registry::SourceIdentity {
                source,
                runtime_generation,
            },
        };
        decide(&check)
    }

    fn with_origin_check<T>(
        &self,
        origin: &trogonai_harness_mcp::call_result::InputOrigin<'_>,
        decide: impl FnOnce(&trogonai_harness_mcp::legacy_url_registry::WitnessCheck<'_>) -> T,
    ) -> T {
        self.with_check(
            trogonai_harness_mcp::tool_subscription::NotificationSource {
                server_name: origin.server_name,
                connection_generation: origin.connection_generation,
                client_generation: origin.client_generation,
                auth_generation: origin.auth_generation,
            },
            origin.runtime_generation,
            decide,
        )
    }
}

impl Drop for CallMcpIdentity {
    fn drop(&mut self) {
        self.finish_issued();
    }
}

pub(super) struct CallMcpCleanup<'call>(&'call CallMcpIdentity);

impl Drop for CallMcpCleanup<'_> {
    fn drop(&mut self) {
        self.0.finish_issued();
    }
}

impl trogonai_harness_mcp::server_runtime::legacy_elicitation::LegacyElicitationHost for CallMcpIdentity {
    fn register_completion_waiter<'wait>(
        &self,
        waiters: &mut trogonai_harness_mcp::legacy_url_registry::Waiters<'wait>,
        waiter: trogonai_harness_mcp::legacy_url_completion::Waiter<'wait>,
        server: &trogonai_harness_mcp::server_runtime::server::McpServer,
    ) -> Result<
        trogonai_harness_mcp::legacy_url_registry::WaiterToken,
        trogonai_harness_mcp::legacy_url_registry::RegisterError,
    > {
        self.registry.borrow_mut().register_current_waiter(
            waiters,
            waiter,
            self.status(),
            Some(server),
            trogonai_harness_mcp::stdio::elapsed_millis(self.clock.as_ref()),
        )
    }
    fn observe_source(&self, server: &trogonai_harness_mcp::server_runtime::server::McpServer, client_generation: u64) {
        if let Some((_, source)) = self
            .sources
            .borrow_mut()
            .iter_mut()
            .find(|(name, _)| name == &server.config.name)
        {
            *source = trogonai_harness_mcp::legacy_url_registry::SourceWitness::for_call(server, client_generation);
        }
        if let Some((_, witness)) = self
            .witnesses
            .borrow_mut()
            .iter_mut()
            .find(|(name, _)| name == &server.config.name)
        {
            *witness = trogonai_harness_mcp::runtime::InputIdentityWitness {
                runtime_generation: self.at.legacy_url_generation,
                connection_generation: server.connection_generation,
                client_generation,
                catalog_generation: server.catalog_generation,
                auth_generation: server.auth_generation,
            };
        }
    }
    fn legacy_elicitation_capabilities(&self) -> trogonai_harness_mcp::elicitation::Capabilities {
        self.at.elicitation
    }
    fn url_runtime_generation(&self) -> u64 {
        self.status().legacy_url_generation
    }
    fn retirement_flag(&self) -> &std::sync::atomic::AtomicBool {
        &self.retiring
    }
    fn begin_completion_window(
        &self,
        source: &trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        runtime_generation: u64,
    ) -> Result<u64, trogonai_harness_mcp::legacy_url_registry::RegisterError> {
        self.with_check(*source, runtime_generation, |check| {
            self.registry.borrow_mut().begin_window(check)
        })
    }
    fn end_completion_window(
        &self,
        source: &trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        runtime_generation: u64,
        window: u64,
    ) {
        self.registry.borrow_mut().end_window(
            &trogonai_harness_mcp::legacy_url_registry::SourceIdentity {
                source: *source,
                runtime_generation,
            },
            window,
            &self.tracer,
        );
    }
    fn register_completion_candidates(
        &self,
        source: &trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        runtime_generation: u64,
        window: Option<u64>,
        ids: &[&str],
    ) -> Result<(), trogonai_harness_mcp::legacy_url_registry::RegisterError> {
        self.with_check(*source, runtime_generation, |check| {
            let mut registry = self.registry.borrow_mut();
            registry.register_candidates(
                check,
                window,
                ids,
                trogonai_harness_mcp::stdio::elapsed_millis(self.clock.as_ref()),
                &self.tracer,
            )?;
            self.issued.borrow_mut().extend(
                registry
                    .candidates()
                    .iter()
                    .filter(|candidate| {
                        candidate.server_name == source.server_name
                            && candidate.runtime_generation == runtime_generation
                            && candidate.connection_generation == source.connection_generation
                            && candidate.client_generation == source.client_generation
                            && candidate.auth_generation == source.auth_generation
                            && ids.contains(&candidate.elicitation_id.as_str())
                    })
                    .cloned(),
            );
            Ok(())
        })
    }
    fn route_completion_notification(
        &self,
        source: &trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        notification: &serde_json::Value,
    ) {
        self.route_completion_to_waiters(
            source,
            notification,
            &mut trogonai_harness_mcp::legacy_url_registry::Waiters::new(),
        );
    }
    fn route_completion_to_waiters(
        &self,
        source: &trogonai_harness_mcp::tool_subscription::NotificationSource<'_>,
        notification: &serde_json::Value,
        waiters: &mut trogonai_harness_mcp::legacy_url_registry::Waiters<'_>,
    ) {
        self.with_check(*source, self.status().legacy_url_generation, |check| {
            trogonai_harness_mcp::server_runtime::legacy_completion_routing::route_completion(
                &mut trogonai_harness_mcp::server_runtime::legacy_completion_routing::LegacyUrlTracking {
                    registry: &mut self.registry.borrow_mut(),
                    waiters,
                    sink: Some(self.sink.as_ref()),
                },
                check,
                notification,
                trogonai_harness_mcp::stdio::elapsed_millis(self.clock.as_ref()),
                &self.tracer,
            )
        });
    }
}

impl trogonai_harness_mcp::runtime::ElicitationRuntime for CallMcpIdentity {
    fn input_identity_witness(&self, server_name: &str) -> Option<trogonai_harness_mcp::runtime::InputIdentityWitness> {
        // The call holds the runtime lock; this synchronous view must never acquire it again.
        let facts = self.session.facts();
        if facts.at.generation != self.generation
            || facts.at.discovering
            || facts.retiring.as_ref().is_none_or(|flag| flag.load(Ordering::Acquire))
        {
            return None;
        }
        let witness = self
            .witnesses
            .borrow()
            .iter()
            .find_map(|(name, witness)| (name == server_name).then_some(*witness))?;
        self.with_check(
            trogonai_harness_mcp::tool_subscription::NotificationSource {
                server_name,
                connection_generation: witness.connection_generation,
                client_generation: witness.client_generation,
                auth_generation: witness.auth_generation,
            },
            witness.runtime_generation,
            |check| {
                trogonai_harness_mcp::legacy_url_registry::SourceAuthority::state(check)
                    .current()
                    .then_some(witness)
            },
        )
    }

    fn accept_legacy_url_completion(
        &self,
        origin: &trogonai_harness_mcp::call_result::InputOrigin<'_>,
        acp_id: &str,
        sink: &dyn trogonai_harness_mcp::call_result::LegacyUrlCompletionSink,
    ) -> Option<trogonai_harness_mcp::call_result::LegacyUrlAcceptTransition> {
        let accepted = self.with_origin_check(origin, |check| {
            trogonai_harness_mcp::server_runtime::legacy_completion_routing::accept_completion_from_witness(
                check, origin, acp_id, sink,
            )
        })?;
        if let trogonai_harness_mcp::call_result::LegacyUrlAcceptTransition::Completed(payload) = &accepted {
            sink.publish(payload.clone());
        }
        Some(accepted)
    }

    fn reconcile_legacy_url_completion(
        &self,
        origin: &trogonai_harness_mcp::call_result::InputOrigin<'_>,
        source_id: &str,
        sink: &dyn trogonai_harness_mcp::call_result::LegacyUrlCompletionSink,
    ) {
        self.with_origin_check(origin, |check| {
            trogonai_harness_mcp::server_runtime::legacy_completion_routing::reconcile_completion_from_witness(
                &mut trogonai_harness_mcp::server_runtime::legacy_completion_routing::LegacyUrlTracking {
                    registry: &mut self.registry.borrow_mut(),
                    waiters: &mut trogonai_harness_mcp::legacy_url_registry::Waiters::new(),
                    sink: Some(sink),
                },
                check,
                origin,
                source_id,
                sink,
            )
        });
    }
}

#[async_trait]
impl StreamProvider for RecordingProvider {
    fn host_binding(&self) -> Option<trogonai_harness_contracts::provider::HostProviderBinding> {
        self.provider.host_binding()
    }

    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        // Selection results do not authorize calls until the next step actually offers their schemas.
        self.advertisement.replace(&request)?;
        let sent = request.clone();
        let sent_at = self.clock.elapsed();
        let stream = self.provider.stream(request).await?;
        self.last_turn.record(sent, sent_at);
        Ok(stream)
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        self.provider.models().await
    }
}
