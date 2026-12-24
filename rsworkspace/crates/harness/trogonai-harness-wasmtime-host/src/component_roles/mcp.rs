//! MCP server-next components. Wire transports and the configured client broker stay separate.

#![allow(refining_impl_trait_reachable, reason = "generated async host traits")]

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use async_trait::async_trait;
use trogonai_harness_host::CancelToken;
use wasmtime::{
    Engine,
    component::{Accessor, HasSelf, Linker, Resource, ResourceAny, StreamReader},
};

use super::{BaseState, RoleLimits, RoleState, Runtime, bounded, collect, json_object, load};
use crate::ComponentRole;

/// Generated server component exports and request-scoped callbacks.
#[allow(missing_docs)]
pub mod bindings;
/// Continuation answers accepted by this server connection.
pub use bindings::exports::trogonstack::trogonai_mcp::server_next::Answer;
use bindings::exports::trogonstack::trogonai_mcp::server_next::CallOutcome;
use bindings::trogonstack::trogonai_mcp::server_callbacks as callbacks;
/// Versioned server values, separate from the configured MCP client broker.
pub use bindings::trogonstack::trogonai_mcp::{client, types};
use types::{ElicitationRequest, ElicitationResponse, McpError, ProgressEvent};

/// Explicit server callback grants. Defaults deny every optional host operation.
#[derive(Clone, Copy, Debug, Default)]
pub struct McpGrants {
    /// Deliver bounded progress events to the host callback.
    pub progress: bool,
    /// Request host-mediated form input. URL input is not supported here.
    pub form_input: bool,
    /// Open catalog subscriptions on this connection.
    pub subscriptions: bool,
}

/// Host-owned callbacks. Implementations own user interaction and progress delivery.
#[async_trait]
pub trait McpCallbacks: Send + Sync {
    /// Reports one validated progress frame for a host-minted request identity.
    async fn progress(&self, request: u64, event: ProgressEvent) -> Result<(), McpError>;
    /// Resolves one form request in the same request scope.
    async fn elicit(&self, request: u64, input: ElicitationRequest) -> Result<ElicitationResponse, McpError>;
}

struct RequestContext {
    id: u64,
    active: Arc<AtomicBool>,
    frames: usize,
}
struct SubscriptionContext {
    active: Arc<AtomicBool>,
}
enum Context {
    Request(RequestContext),
    Subscription(SubscriptionContext),
}
struct State {
    base: BaseState,
    contexts: BTreeMap<u32, Context>,
    next_context: u32,
    grants: McpGrants,
    callbacks: Arc<dyn McpCallbacks>,
}
impl RoleState for State {
    fn base(&mut self) -> &mut BaseState {
        &mut self.base
    }
}
impl callbacks::Host for State {}
impl callbacks::HostRequestContext for State {
    fn drop(&mut self, resource: Resource<callbacks::RequestContext>) -> wasmtime::Result<()> {
        self.contexts.remove(&resource.rep());
        Ok(())
    }
}
impl callbacks::HostRequestContextWithStore<State> for HasSelf<State> {
    fn report_progress(
        accessor: &Accessor<State, Self>,
        resource: Resource<callbacks::RequestContext>,
        event: ProgressEvent,
    ) -> impl Future<Output = Result<(), McpError>> + Send {
        let admitted = accessor.with(|mut access| {
            let state = access.get();
            if !state.grants.progress {
                return Err(McpError::Unsupported);
            }
            let id = state.request(resource.rep())?;
            if !event.progress.is_finite()
                || event.progress < 0.0
                || event
                    .total
                    .is_some_and(|total| !total.is_finite() || total < event.progress)
                || format!("{event:?}").len() > 64 * 1024
            {
                return Err(McpError::InvalidRequest("invalid progress".to_owned()));
            }
            Ok((id, Arc::clone(&state.callbacks)))
        });
        async move {
            let (id, callbacks) = admitted?;
            callbacks.progress(id, event).await
        }
    }
    fn elicit(
        accessor: &Accessor<State, Self>,
        resource: Resource<callbacks::RequestContext>,
        input: ElicitationRequest,
    ) -> impl Future<Output = Result<ElicitationResponse, McpError>> + Send {
        let admitted = accessor.with(|mut access| {
            let state = access.get();
            if !state.grants.form_input {
                return Err(McpError::Unsupported);
            }
            let id = state.request(resource.rep())?;
            validate_question(&input).map_err(|error| McpError::InvalidRequest(error.to_string()))?;
            Ok((id, Arc::clone(&state.callbacks)))
        });
        async move {
            let (id, callbacks) = admitted?;
            let retained = input.clone();
            let answer = callbacks.elicit(id, input).await?;
            validate_answer(&retained, &answer).map_err(|error| McpError::InvalidRequest(error.to_string()))?;
            Ok(answer)
        }
    }
}
impl callbacks::HostSubscriptionContext for State {
    fn drop(&mut self, resource: Resource<callbacks::SubscriptionContext>) -> wasmtime::Result<()> {
        self.contexts.remove(&resource.rep());
        Ok(())
    }
    fn cancelled(&mut self, resource: Resource<callbacks::SubscriptionContext>) -> bool {
        self.base.cancel.is_cancelled()
            || self.contexts.get(&resource.rep()).is_none_or(|context| match context {
                Context::Subscription(context) => !context.active.load(Ordering::Acquire),
                Context::Request(_) => true,
            })
    }
}
impl State {
    fn push_context(&mut self, context: Context) -> anyhow::Result<u32> {
        anyhow::ensure!(
            self.contexts.len() < self.base.policy.continuations + self.base.policy.subscriptions + 1,
            "MCP context capacity reached"
        );
        self.next_context = self
            .next_context
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("MCP context identities exhausted"))?;
        self.contexts.insert(self.next_context, context);
        Ok(self.next_context)
    }
    fn request(&mut self, rep: u32) -> Result<u64, McpError> {
        if self.base.cancel.is_cancelled() {
            return Err(McpError::Cancelled);
        }
        let Some(Context::Request(context)) = self.contexts.get_mut(&rep) else {
            return Err(McpError::Cancelled);
        };
        if !context.active.load(Ordering::Acquire) {
            return Err(McpError::Cancelled);
        }
        if context.frames >= self.base.policy.frames {
            return Err(McpError::Failed("callback capacity reached".to_owned()));
        }
        context.frames += 1;
        Ok(context.id)
    }
}

/// A single-use continuation identity bound to this component connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ContinuationId {
    connection: u64,
    value: u64,
}
/// A bounded subscription identity bound to this component connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct SubscriptionId {
    connection: u64,
    value: u64,
}

/// A completed call or a retained continuation whose questions are validated.
#[derive(Debug)]
pub enum McpOutcome {
    /// Terminal typed server response.
    Settled(client::Response),
    /// Host-owned continuation identity plus bounded form requests.
    InputRequired(ContinuationId, Vec<ElicitationRequest>),
}
struct Pending {
    resource: ResourceAny,
    questions: Vec<ElicitationRequest>,
    context: u32,
    active: Arc<AtomicBool>,
}
struct Subscription {
    catalogs: Vec<client::CatalogKind>,
    context: u32,
    reader: StreamReader<Result<client::ChangeEvent, McpError>>,
    active: Arc<AtomicBool>,
}

/// One server component instance per client connection. Mutable methods serialize calls.
/// A trapped or interrupted instance is poisoned and all authority is released on close.
pub struct McpServerComponent {
    connection: u64,
    runtime: Option<Runtime<State>>,
    guest: bindings::McpServerNext,
    continuations: BTreeMap<ContinuationId, Pending>,
    subscriptions: BTreeMap<SubscriptionId, Subscription>,
    next: u64,
    tools: BTreeMap<String, String>,
    initialized: bool,
    capabilities: Option<types::Capabilities>,
}

struct ConnectionOperation<'a> {
    component: &'a mut McpServerComponent,
    settled: bool,
}

impl Drop for ConnectionOperation<'_> {
    fn drop(&mut self) {
        if !self.settled {
            self.component.close();
        }
    }
}

impl McpServerComponent {
    /// Loads server-next only. Legacy host-callbacks and every ambient I/O import are refused.
    pub async fn load(
        engine: &Engine,
        path: impl AsRef<Path>,
        limits: RoleLimits,
        cancel: CancelToken,
        grants: McpGrants,
        callbacks: Arc<dyn McpCallbacks>,
    ) -> anyhow::Result<Self> {
        let component = load(
            engine,
            path.as_ref(),
            ComponentRole::McpServer,
            &[
                "trogonstack:trogonai-mcp/types@0.2.0",
                "trogonstack:trogonai-mcp/client@0.2.0",
                "trogonstack:trogonai-mcp/server-callbacks@0.2.0",
            ],
            "trogonstack:trogonai-mcp/server-next@0.2.0",
        )?;
        let mut runtime = Runtime::new(
            engine,
            State {
                base: BaseState::new(limits, cancel.clone())?,
                contexts: BTreeMap::new(),
                next_context: 0,
                grants,
                callbacks,
            },
        );
        let mut linker = Linker::new(engine);
        callbacks::add_to_linker::<State, HasSelf<State>>(&mut linker, |state| state)?;
        let guest = bounded(limits.timeout, cancel, async {
            Ok(bindings::McpServerNext::instantiate_async(&mut runtime.store, &component, &linker).await?)
        })
        .await?;
        Ok(Self {
            connection: identity(&NEXT_CONNECTION)?,
            runtime: Some(runtime),
            guest,
            continuations: BTreeMap::new(),
            subscriptions: BTreeMap::new(),
            next: 0,
            tools: BTreeMap::new(),
            initialized: false,
            capabilities: None,
        })
    }

    fn runtime(&mut self) -> anyhow::Result<&mut Runtime<State>> {
        self.runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))
    }
    fn id(&mut self) -> anyhow::Result<u64> {
        self.next = self
            .next
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("MCP identity exhausted"))?;
        Ok(self.next)
    }
    fn fail<T>(&mut self, result: anyhow::Result<T>) -> anyhow::Result<T> {
        if result.is_err() {
            self.close();
        }
        result
    }

    /// Completes protocol initialization once before exposing calls.
    pub async fn initialize(&mut self, request: types::InitializeRequest) -> anyhow::Result<types::InitializeResult> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.initialize_in_place(request).await;
        operation.settled = true;
        result
    }

    async fn initialize_in_place(
        &mut self,
        request: types::InitializeRequest,
    ) -> anyhow::Result<types::InitializeResult> {
        anyhow::ensure!(!self.initialized, "MCP connection already initialized");
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_initialize(accessor, request)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP initialize: {error:?}"))
        })
        .await;
        let result = self.fail(result)?;
        anyhow::ensure!(
            format!("{result:?}").len() <= 1024 * 1024,
            "MCP initialization exceeds discovery limit"
        );
        self.capabilities = Some(result.capabilities);
        self.initialized = true;
        Ok(result)
    }

    /// Validates one complete catalog atomically before allowing named tool invocation.
    pub async fn list_tools(&mut self) -> anyhow::Result<types::ToolPage> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.list_tools_in_place().await;
        operation.settled = true;
        result
    }

    async fn list_tools_in_place(&mut self) -> anyhow::Result<types::ToolPage> {
        anyhow::ensure!(self.initialized, "MCP connection not initialized");
        anyhow::ensure!(
            self.capabilities.as_ref().is_some_and(|caps| caps.tools),
            "MCP tool catalog not advertised"
        );
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            let page = runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_list_tools(accessor, None)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP catalog: {error:?}"))?;
            anyhow::ensure!(
                page.next_cursor.is_none() && format!("{page:?}").len() <= 1024 * 1024,
                "paged or oversized MCP catalog unsupported"
            );
            let mut names = BTreeSet::new();
            for tool in &page.tools {
                trogonai_harness_types::ToolName::new(tool.name.clone())?;
                anyhow::ensure!(names.insert(tool.name.clone()), "duplicate MCP tool name");
                json_object(&tool.input_schema_json, 1024 * 1024)?;
                anyhow::ensure!(
                    trogonai_harness_mcp::schema::validate_schema_text(
                        &tool.input_schema_json,
                        &trogonai_harness_mcp::schema::Limits::default()
                    )? == trogonai_harness_mcp::schema::Assessment::LocallyEvaluable,
                    "MCP component schema is not locally enforceable"
                );
                if let Some(schema) = &tool.output_schema_json {
                    json_object(schema, 1024 * 1024)?;
                }
            }
            Ok(page)
        })
        .await;
        let page = self.fail(result)?;
        self.tools = page
            .tools
            .iter()
            .map(|tool| (tool.name.clone(), tool.input_schema_json.clone()))
            .collect();
        Ok(page)
    }

    fn context(&mut self) -> anyhow::Result<(Resource<callbacks::RequestContext>, Arc<AtomicBool>)> {
        let id = identity(&NEXT_REQUEST)?;
        let runtime = self.runtime()?;
        let state = runtime.store.data_mut();
        anyhow::ensure!(
            state.contexts.len() < state.base.policy.continuations + state.base.policy.subscriptions + 1,
            "MCP context capacity reached"
        );
        let active = Arc::new(AtomicBool::new(true));
        let rep = state.push_context(Context::Request(RequestContext {
            id,
            active: Arc::clone(&active),
            frames: 0,
        }))?;
        Ok((Resource::new_own(rep), active))
    }

    /// Calls only a tool present in the validated catalog, with a fresh request callback scope.
    pub async fn call_tool(&mut self, request: types::ToolCall) -> anyhow::Result<McpOutcome> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.call_tool_in_place(request).await;
        operation.settled = true;
        result
    }

    async fn call_tool_in_place(&mut self, request: types::ToolCall) -> anyhow::Result<McpOutcome> {
        anyhow::ensure!(
            self.initialized && self.tools.contains_key(&request.name),
            "MCP tool was not admitted"
        );
        json_object(&request.arguments_json, 1024 * 1024)?;
        anyhow::ensure!(
            trogonai_harness_mcp::schema::validate_text(
                &self.tools[&request.name],
                &request.arguments_json,
                &trogonai_harness_mcp::schema::Limits::default()
            )? == trogonai_harness_mcp::schema::Outcome::Valid,
            "MCP arguments do not satisfy admitted schema"
        );
        let (context, active) = self.context()?;
        let context_rep = context.rep();
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_call_tool(accessor, request, context)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP call: {error:?}"))
        })
        .await;
        let result = self.fail(result)?;
        let result = self.outcome(result, active, context_rep).await;
        self.fail(result)
    }

    /// Invokes only a feature advertised at initialization, with fresh callback authority.
    pub async fn feature(&mut self, request: client::FeatureRequest) -> anyhow::Result<McpOutcome> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.feature_in_place(request).await;
        operation.settled = true;
        result
    }

    async fn feature_in_place(&mut self, request: client::FeatureRequest) -> anyhow::Result<McpOutcome> {
        let capabilities = self
            .capabilities
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("MCP connection not initialized"))?;
        let allowed = match &request {
            client::FeatureRequest::ListResources(_) | client::FeatureRequest::ReadResource(_) => {
                capabilities.resources
            }
            client::FeatureRequest::ListResourceTemplates(_) => capabilities.resource_templates,
            client::FeatureRequest::ListPrompts(_) | client::FeatureRequest::GetPrompt(_) => capabilities.prompts,
            client::FeatureRequest::Complete(_) => capabilities.completion,
        };
        anyhow::ensure!(
            allowed && format!("{request:?}").len() <= 1024 * 1024,
            "MCP feature not admitted"
        );
        let (context, active) = self.context()?;
        let context_rep = context.rep();
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_feature(accessor, request, context)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP feature: {error:?}"))
        })
        .await;
        let result = self.fail(result)?;
        let result = self.outcome(result, active, context_rep).await;
        self.fail(result)
    }

    async fn outcome(
        &mut self,
        outcome: CallOutcome,
        active: Arc<AtomicBool>,
        context: u32,
    ) -> anyhow::Result<McpOutcome> {
        match outcome {
            CallOutcome::Settled(response) => {
                active.store(false, Ordering::Release);
                self.runtime()?.store.data_mut().contexts.remove(&context);
                let limit = self.runtime()?.store.data().base.policy.output_bytes;
                validate_response(&response, limit)?;
                Ok(McpOutcome::Settled(response))
            }
            CallOutcome::InputRequired(resource) => {
                anyhow::ensure!(
                    self.runtime()?.store.data().grants.form_input,
                    "MCP interactive continuations not granted"
                );
                let guest = &self.guest;
                let runtime = self
                    .runtime
                    .as_mut()
                    .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
                anyhow::ensure!(
                    self.continuations.len() < runtime.store.data().base.policy.continuations,
                    "MCP continuation capacity reached"
                );
                let base = &runtime.store.data().base;
                let questions = bounded(base.policy.timeout, base.cancel.clone(), async {
                    Ok(runtime
                        .store
                        .run_concurrent(async |accessor| {
                            guest
                                .trogonstack_trogonai_mcp_server_next()
                                .continuation()
                                .call_requests(accessor, resource)
                                .await
                        })
                        .await??)
                })
                .await?;
                anyhow::ensure!(
                    !questions.is_empty() && questions.len() <= 16,
                    "invalid MCP question count"
                );
                let mut seen = BTreeSet::new();
                for question in &questions {
                    validate_question(question)?;
                    anyhow::ensure!(seen.insert(question.id.clone()), "duplicate MCP question id");
                }
                let id = ContinuationId {
                    connection: self.connection,
                    value: self.id()?,
                };
                self.continuations.insert(
                    id,
                    Pending {
                        resource,
                        questions: questions.clone(),
                        active,
                        context,
                    },
                );
                Ok(McpOutcome::InputRequired(id, questions))
            }
        }
    }

    /// Consumes this connection's continuation identity before entering the guest.
    pub async fn resume(&mut self, id: ContinuationId, answers: Vec<Answer>) -> anyhow::Result<McpOutcome> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.resume_in_place(id, answers).await;
        operation.settled = true;
        result
    }

    async fn resume_in_place(&mut self, id: ContinuationId, answers: Vec<Answer>) -> anyhow::Result<McpOutcome> {
        anyhow::ensure!(id.connection == self.connection, "foreign MCP continuation");
        let pending = self
            .continuations
            .remove(&id)
            .ok_or_else(|| anyhow::anyhow!("stale MCP continuation"))?;
        let result = self.resume_pending(pending, answers).await;
        self.fail(result)
    }
    async fn resume_pending(&mut self, pending: Pending, answers: Vec<Answer>) -> anyhow::Result<McpOutcome> {
        anyhow::ensure!(answers.len() == pending.questions.len(), "MCP answer count mismatch");
        let mut seen = BTreeSet::new();
        for answer in &answers {
            anyhow::ensure!(
                pending.questions.iter().any(|question| question.id == answer.id) && seen.insert(answer.id.clone()),
                "MCP answer identity mismatch"
            );
            let question = pending
                .questions
                .iter()
                .find(|question| question.id == answer.id)
                .ok_or_else(|| anyhow::anyhow!("MCP answer identity mismatch"))?;
            validate_answer(question, &answer.response)?;
        }
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            let result = runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .continuation()
                        .call_resume(accessor, pending.resource, answers)
                        .await
                })
                .await??;
            pending.resource.resource_drop_async(&mut runtime.store).await?;
            result.map_err(|error| anyhow::anyhow!("MCP resume: {error:?}"))
        })
        .await?;
        self.outcome(result, pending.active, pending.context).await
    }

    /// Abandons and drops a continuation. Repeating abandonment is refused.
    pub async fn abandon(&mut self, id: ContinuationId) -> anyhow::Result<()> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.abandon_in_place(id).await;
        operation.settled = true;
        result
    }

    async fn abandon_in_place(&mut self, id: ContinuationId) -> anyhow::Result<()> {
        anyhow::ensure!(id.connection == self.connection, "foreign MCP continuation");
        let pending = self
            .continuations
            .remove(&id)
            .ok_or_else(|| anyhow::anyhow!("stale MCP continuation"))?;
        pending.active.store(false, Ordering::Release);
        self.runtime()?.store.data_mut().contexts.remove(&pending.context);
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            let result = runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .continuation()
                        .call_abandon(accessor, pending.resource)
                        .await
                })
                .await??;
            pending.resource.resource_drop_async(&mut runtime.store).await?;
            result.map_err(|error| anyhow::anyhow!("MCP abandon: {error:?}"))
        })
        .await;
        self.fail(result)
    }

    /// Starts a bounded catalog-only subscription under an explicit opt-in grant.
    pub async fn subscribe(&mut self, filter: client::WatchFilter) -> anyhow::Result<SubscriptionId> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.subscribe_in_place(filter).await;
        operation.settled = true;
        result
    }

    async fn subscribe_in_place(&mut self, filter: client::WatchFilter) -> anyhow::Result<SubscriptionId> {
        anyhow::ensure!(self.initialized, "MCP connection not initialized");
        anyhow::ensure!(
            !filter.catalogs.is_empty() && filter.resource_uris.is_empty(),
            "only catalog subscriptions supported"
        );
        let capabilities = self
            .capabilities
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("MCP connection not initialized"))?;
        let mut seen = BTreeSet::new();
        for kind in &filter.catalogs {
            anyhow::ensure!(seen.insert(*kind as u8), "duplicate MCP subscription catalog");
            let advertised = match kind {
                client::CatalogKind::Tools => capabilities.tools_list_changed,
                client::CatalogKind::Resources | client::CatalogKind::Templates => capabilities.resources_list_changed,
                client::CatalogKind::Prompts => capabilities.prompts_list_changed,
            };
            anyhow::ensure!(advertised, "MCP subscription catalog not advertised");
        }
        let catalogs = filter.catalogs.clone();
        let id = SubscriptionId {
            connection: self.connection,
            value: self.id()?,
        };
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        let state = runtime.store.data_mut();
        anyhow::ensure!(state.grants.subscriptions, "MCP subscriptions not granted");
        anyhow::ensure!(
            self.subscriptions.len() < state.base.policy.subscriptions,
            "MCP subscription capacity reached"
        );
        anyhow::ensure!(
            state.contexts.len() < state.base.policy.continuations + state.base.policy.subscriptions + 1,
            "MCP context capacity reached"
        );
        let active = Arc::new(AtomicBool::new(true));
        let context_rep = state.push_context(Context::Subscription(SubscriptionContext {
            active: Arc::clone(&active),
        }))?;
        let context = Resource::new_own(context_rep);
        state.base.start();
        let guest = &self.guest;
        let base = &state.base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_subscribe(accessor, filter, context)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP subscribe: {error:?}"))
        })
        .await;
        let reader = self.fail(result)?;
        self.subscriptions.insert(
            id,
            Subscription {
                reader,
                active,
                context: context_rep,
                catalogs,
            },
        );
        Ok(id)
    }

    /// Drains one finite subscription within the frame/deadline limits, then releases it.
    pub async fn drain_subscription(&mut self, id: SubscriptionId) -> anyhow::Result<Vec<client::ChangeEvent>> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.drain_subscription_in_place(id).await;
        operation.settled = true;
        result
    }

    async fn drain_subscription_in_place(&mut self, id: SubscriptionId) -> anyhow::Result<Vec<client::ChangeEvent>> {
        anyhow::ensure!(id.connection == self.connection, "foreign MCP subscription");
        let subscription = self
            .subscriptions
            .remove(&id)
            .ok_or_else(|| anyhow::anyhow!("stale MCP subscription"))?;
        let runtime = self.runtime()?;
        runtime.store.data_mut().base.start();
        let policy = runtime.store.data().base.policy;
        let cancel = runtime.store.data().base.cancel.clone();
        let result = bounded(policy.timeout, cancel, async {
            let events = collect(&mut runtime.store, subscription.reader, policy).await?;
            let mut sequence = 0;
            let mut output = Vec::new();
            for event in events {
                let event = event.map_err(|error| anyhow::anyhow!("MCP subscription: {error:?}"))?;
                anyhow::ensure!(
                    matches!(&event.value, client::Change::Catalog(kind) if subscription.catalogs.contains(kind)),
                    "MCP subscription event outside admitted catalog filter"
                );
                anyhow::ensure!(event.sequence > sequence, "MCP subscription sequence is not increasing");
                sequence = event.sequence;
                output.push(event);
            }
            Ok(output)
        })
        .await;
        subscription.active.store(false, Ordering::Release);
        if let Some(runtime) = &mut self.runtime {
            runtime.store.data_mut().contexts.remove(&subscription.context);
        }
        self.fail(result)
    }

    /// Cancels a subscription and releases its stream without polling it again.
    pub fn cancel_subscription(&mut self, id: SubscriptionId) -> anyhow::Result<()> {
        anyhow::ensure!(id.connection == self.connection, "foreign MCP subscription");
        let mut subscription = self
            .subscriptions
            .remove(&id)
            .ok_or_else(|| anyhow::anyhow!("stale MCP subscription"))?;
        subscription.active.store(false, Ordering::Release);
        let runtime = self.runtime()?;
        runtime.store.data_mut().contexts.remove(&subscription.context);
        let result = subscription.reader.close(&mut runtime.store).map_err(Into::into);
        self.fail(result)
    }

    /// Public ownership counts: continuations, subscriptions, and guest-held callback contexts.
    pub fn ownership(&self) -> (usize, usize, usize) {
        (
            self.continuations.len(),
            self.subscriptions.len(),
            self.runtime
                .as_ref()
                .map_or(0, |runtime| runtime.store.data().contexts.len()),
        )
    }

    /// Shuts the guest down before disposing the entire connection store.
    pub async fn shutdown(&mut self) -> anyhow::Result<()> {
        let mut operation = ConnectionOperation {
            component: self,
            settled: false,
        };
        let result = operation.component.shutdown_in_place().await;
        operation.settled = true;
        result
    }

    async fn shutdown_in_place(&mut self) -> anyhow::Result<()> {
        let guest = &self.guest;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("MCP connection closed"))?;
        runtime.store.data_mut().base.start();
        let base = &runtime.store.data().base;
        let result = bounded(base.policy.timeout, base.cancel.clone(), async {
            runtime
                .store
                .run_concurrent(async |accessor| {
                    guest
                        .trogonstack_trogonai_mcp_server_next()
                        .call_shutdown(accessor)
                        .await
                })
                .await??
                .map_err(|error| anyhow::anyhow!("MCP shutdown: {error:?}"))
        })
        .await;
        self.close();
        result
    }

    /// Revokes every callback and drops the bounded instance, including all guest resources.
    pub fn close(&mut self) {
        if let Some(runtime) = &self.runtime {
            for context in runtime.store.data().contexts.values() {
                match context {
                    Context::Request(context) => context.active.store(false, Ordering::Release),
                    Context::Subscription(context) => context.active.store(false, Ordering::Release),
                }
            }
        }
        for pending in self.continuations.values() {
            pending.active.store(false, Ordering::Release);
        }
        for subscription in self.subscriptions.values() {
            subscription.active.store(false, Ordering::Release);
        }
        self.continuations.clear();
        self.subscriptions.clear();
        self.tools.clear();
        self.runtime.take();
        self.initialized = false;
        self.capabilities = None;
    }
}
impl Drop for McpServerComponent {
    fn drop(&mut self) {
        self.close();
    }
}

fn validate_question(input: &ElicitationRequest) -> anyhow::Result<()> {
    anyhow::ensure!(
        !input.id.is_empty() && input.id.len() <= 128 && input.message.len() <= 4096,
        "invalid MCP question identity or message"
    );
    match &input.input {
        types::ElicitationInput::Form(schema) => {
            json_object(schema, 64 * 1024)?;
            trogonai_harness_mcp::elicitation::parse_form_schema(
                trogonai_harness_mcp::elicitation::Wire::ModernMcp,
                schema,
                &trogonai_harness_mcp::elicitation::Limits::default(),
            )?;
            Ok(())
        }
        types::ElicitationInput::Url(_) => anyhow::bail!("MCP URL elicitation not granted"),
    }
}

fn validate_response(response: &client::Response, limit: usize) -> anyhow::Result<()> {
    anyhow::ensure!(
        format!("{response:?}").len() <= limit,
        "MCP response exceeds frame limit"
    );
    match response {
        client::Response::Tool(result) => {
            anyhow::ensure!(
                result.status != types::CallStatus::InputRequired,
                "interactive MCP results require a continuation"
            );
            if let Some(value) = &result.structured_json {
                json_object(value, 4 * 1024 * 1024)?;
            }
            for content in &result.content {
                match &content.value {
                    types::ContentValue::Image(binary) | types::ContentValue::Audio(binary) => {
                        anyhow::ensure!(
                            binary.data.len() <= 5 * 1024 * 1024 && !binary.media_type.is_empty(),
                            "invalid or oversized MCP binary content"
                        );
                    }
                    _ => {}
                }
            }
        }
        client::Response::Completion(result) => {
            anyhow::ensure!(
                result.values.len() <= 100
                    && result.values.iter().all(|value| value.len() <= 4096)
                    && result.values.iter().map(String::len).sum::<usize>() <= 64 * 1024,
                "MCP completion exceeds bounds"
            );
        }
        _ => {
            anyhow::ensure!(
                format!("{response:?}").len() <= 4 * 1024 * 1024,
                "MCP feature exceeds limit"
            );
        }
    }
    Ok(())
}

fn validate_answer(question: &ElicitationRequest, answer: &ElicitationResponse) -> anyhow::Result<()> {
    if let ElicitationResponse::Accept(content) = answer {
        let Some(value) = content else {
            anyhow::bail!("form answer requires content");
        };
        json_object(value, 64 * 1024)?;
        let types::ElicitationInput::Form(schema) = &question.input else {
            anyhow::bail!("form input required");
        };
        anyhow::ensure!(
            trogonai_harness_mcp::schema::validate_text(
                schema,
                value,
                &trogonai_harness_mcp::schema::Limits::default()
            )? == trogonai_harness_mcp::schema::Outcome::Valid,
            "MCP answer does not satisfy retained question schema"
        );
    }
    Ok(())
}

static NEXT_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
static NEXT_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
fn identity(counter: &std::sync::atomic::AtomicU64) -> anyhow::Result<u64> {
    let mut current = counter.load(Ordering::Acquire);
    loop {
        let next = current
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("MCP identities exhausted"))?;
        match counter.compare_exchange_weak(current, next, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => return Ok(current),
            Err(observed) => current = observed,
        }
    }
}
