#![allow(
    refining_impl_trait_reachable,
    reason = "generated Preview 3 host traits use return-position impl Future"
)]

use std::future::{Future, Ready, ready};
use std::sync::Arc;

use wasmtime::component::{Accessor, HasSelf, Linker, Resource};

use crate::core::trogonstack::trogonai::{
    clipboard, config_store, definitions, host_tools, language_sessions, prompt_history, result_store, script_runs,
    session_store, types, url_opener, workspace,
};
use crate::core::trogonstack::trogonai_context::workspace_context;
use crate::core::trogonstack::trogonai_invocation::{capability_discovery, types as invocation_types};
use crate::core::trogonstack::trogonai_provider::host_provider;
use crate::mcp_broker::{BrokerReply, BrokerRequest};
use crate::mcp_client_component::trogonstack::trogonai_mcp::client as mcp_client;
use crate::mcp_host::{ChangeProducer, OperationProducer};
use crate::oauth_storage::trogonstack::trogonai::oauth_store;
use crate::terminal::trogonstack::trogonai::{artifacts, images, terminal_host};
use crate::{
    Capability, CapabilityState, ConfigBackend, HistoryBackend, HostPolicy, HostState, HostStores, OauthBackend,
    ResultBackend, SessionBackend, StoreScope,
};

mod constants;
use constants::MAX_VALUE_BYTES;

fn unavailable_provider_error() -> crate::provider_component::trogonstack::trogonai_provider::types::ProviderError {
    crate::provider_component::trogonstack::trogonai_provider::types::ProviderError::Unauthorized(
        "host provider is unavailable".to_owned(),
    )
}

impl host_provider::Host for HostState {}
impl mcp_client::Host for HostState {}

impl mcp_client::HostPendingInput for HostState {
    fn requests(&mut self, resource: Resource<mcp_client::PendingInput>) -> Vec<mcp_client::ElicitationRequest> {
        self.mcp_resources
            .pending
            .get(&resource.rep())
            .map(|value| value.data.requests.clone())
            .unwrap_or_default()
    }

    fn cancel(&mut self, resource: Resource<mcp_client::PendingInput>) {
        self.mcp_resources.drop_pending(resource.rep());
    }

    fn drop(&mut self, resource: Resource<mcp_client::PendingInput>) -> wasmtime::Result<()> {
        self.mcp_resources.drop_pending(resource.rep());
        Ok(())
    }
}

impl mcp_client::HostPendingInputWithStore<HostState> for HostData {
    fn respond(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::PendingInput>,
        answers: Vec<mcp_client::InputAnswer>,
    ) -> impl Future<Output = Result<(), mcp_client::BrokerError>> + Send {
        let pending = with_state(accessor, |state| {
            state
                .mcp_resources
                .pending
                .get(&resource.rep())
                .map(|value| (value.broker.clone(), value.data.operation.clone(), value.data.epoch))
                .ok_or(mcp_client::BrokerError::Conflict)
        });
        async move {
            let (broker, operation, expected_epoch) = pending?;
            match broker
                .request(BrokerRequest::Respond {
                    operation,
                    expected_epoch,
                    answers,
                })
                .await?
            {
                BrokerReply::Accepted => Ok(()),
                _ => Err(mcp_client::BrokerError::Conflict),
            }
        }
    }
}

impl mcp_client::HostSelectedTool for HostState {
    #[expect(
        clippy::expect_used,
        reason = "the guest can only hold resource handles the host created and has not dropped"
    )]
    fn describe(&mut self, resource: Resource<mcp_client::SelectedTool>) -> mcp_client::SelectedToolInfo {
        self.mcp_resources
            .selected
            .get(&resource.rep())
            .map(|value| value.info.clone())
            .expect("selected MCP resource is live")
    }
    fn drop(&mut self, resource: Resource<mcp_client::SelectedTool>) -> wasmtime::Result<()> {
        self.mcp_resources.drop_selected(resource.rep());
        Ok(())
    }
}

impl mcp_client::HostSelectedToolWithStore<HostState> for HostData {
    fn advertise(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::SelectedTool>,
    ) -> impl Future<Output = Result<mcp_client::Advertisement, mcp_client::BrokerError>> + Send {
        ready(with_state(accessor, |state| {
            state
                .mcp_resources
                .selected
                .get(&resource.rep())
                .map(|value| value.advertisement.clone())
                .ok_or(mcp_client::BrokerError::Conflict)
        }))
    }
    fn validate(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::SelectedTool>,
        arguments_json: String,
    ) -> impl Future<Output = Result<mcp_client::Validation, mcp_client::BrokerError>> + Send {
        let selected = with_state(accessor, |state| crate::mcp_host::selected(state, resource));
        async move {
            let (selection, _, broker) = selected?;
            match broker
                .request(BrokerRequest::Validate {
                    selection,
                    arguments_json,
                })
                .await?
            {
                BrokerReply::Validation(value) => Ok(value),
                _ => Err(mcp_client::BrokerError::Conflict),
            }
        }
    }
    fn call(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::SelectedTool>,
        arguments_json: String,
        meta: mcp_client::CallMeta,
    ) -> impl Future<
        Output = Result<
            wasmtime::component::StreamReader<Result<mcp_client::OperationEvent, mcp_client::BrokerError>>,
            mcp_client::BrokerError,
        >,
    > + Send {
        let selected = with_state(accessor, |state| {
            let selected = crate::mcp_host::selected(state, resource)?;
            let admission = state.mcp_resources.operation_stream()?;
            Ok::<_, mcp_client::BrokerError>((selected, admission))
        });
        async move {
            let ((selection, server, broker), admission) = selected?;
            let stream = broker
                .call(selection, crate::mcp_host::operation(&server), arguments_json, meta)
                .await?;
            accessor.with(|mut access| {
                wasmtime::component::StreamReader::new(&mut access, OperationProducer::new(stream, broker, admission))
                    .map_err(|_| mcp_client::BrokerError::Unavailable)
            })
        }
    }
}

impl mcp_client::HostBroker for HostState {
    fn drop(&mut self, resource: Resource<mcp_client::Broker>) -> wasmtime::Result<()> {
        self.mcp_resources.drop_broker(resource.rep());
        Ok(())
    }
}

impl mcp_client::HostBrokerWithStore<HostState> for HostData {
    fn configured(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
    ) -> impl Future<Output = Result<Vec<mcp_client::ConfiguredServer>, mcp_client::BrokerError>> + Send {
        broker_request(accessor, resource, BrokerRequest::Configured, |reply| match reply {
            BrokerReply::Configured(value) => Ok(value),
            _ => Err(mcp_client::BrokerError::Conflict),
        })
    }
    fn list_tools(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
        server: mcp_client::ServerId,
        cursor: Option<String>,
    ) -> impl Future<Output = Result<mcp_client::ToolPage, mcp_client::BrokerError>> + Send {
        broker_request(
            accessor,
            resource,
            BrokerRequest::ListTools { server, cursor },
            |reply| match reply {
                BrokerReply::Tools(value) => Ok(value),
                _ => Err(mcp_client::BrokerError::Conflict),
            },
        )
    }
    fn search_tools(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
        query: String,
        limit: u32,
    ) -> impl Future<Output = Result<mcp_client::SearchResult, mcp_client::BrokerError>> + Send {
        let broker = with_state(accessor, |state| crate::mcp_host::broker(state, resource));
        async move {
            let broker = broker?;
            match broker.request(BrokerRequest::SearchTools { query, limit }).await? {
                BrokerReply::Search(value) => accessor.with(|mut access| {
                    let selected_tools = access.get().mcp_resources.selected_batch(value.selected_tools)?;
                    Ok(mcp_client::SearchResult {
                        model_output: value.model_output,
                        notice: value.notice,
                        selected_tools,
                    })
                }),
                _ => Err(mcp_client::BrokerError::Conflict),
            }
        }
    }
    fn select_tool(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
        server: mcp_client::ServerId,
        name: String,
    ) -> impl Future<Output = Result<Option<Resource<mcp_client::SelectedTool>>, mcp_client::BrokerError>> + Send {
        let broker = with_state(accessor, |state| crate::mcp_host::broker(state, resource));
        async move {
            let broker = broker?;
            match broker.request(BrokerRequest::SelectTool { server, name }).await? {
                BrokerReply::Selected(value) => {
                    accessor.with(|mut access| value.map(|tool| access.get().mcp_resources.selected(tool)).transpose())
                }
                _ => Err(mcp_client::BrokerError::Conflict),
            }
        }
    }
    fn feature(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
        server: mcp_client::ServerId,
        request: mcp_client::FeatureRequest,
    ) -> impl Future<
        Output = Result<
            wasmtime::component::StreamReader<Result<mcp_client::OperationEvent, mcp_client::BrokerError>>,
            mcp_client::BrokerError,
        >,
    > + Send {
        let broker = with_state(accessor, |state| {
            let broker = crate::mcp_host::broker(state, resource)?;
            let admission = state.mcp_resources.operation_stream()?;
            Ok::<_, mcp_client::BrokerError>((broker, admission))
        });
        async move {
            let (broker, admission) = broker?;
            let stream = broker
                .feature(server.clone(), request, crate::mcp_host::operation(&server))
                .await?;
            accessor.with(|mut access| {
                wasmtime::component::StreamReader::new(&mut access, OperationProducer::new(stream, broker, admission))
                    .map_err(|_| mcp_client::BrokerError::Unavailable)
            })
        }
    }
    fn watch(
        accessor: &Accessor<HostState, Self>,
        resource: Resource<mcp_client::Broker>,
        server: mcp_client::ServerId,
        filter: mcp_client::WatchFilter,
    ) -> impl Future<
        Output = Result<
            wasmtime::component::StreamReader<Result<mcp_client::ChangeEvent, mcp_client::BrokerError>>,
            mcp_client::BrokerError,
        >,
    > + Send {
        let broker = with_state(accessor, |state| {
            let broker = crate::mcp_host::broker(state, resource)?;
            let admission = state.mcp_resources.subscription()?;
            Ok::<_, mcp_client::BrokerError>((broker, admission))
        });
        async move {
            let (broker, admission) = broker?;
            let stream = broker.watch(server, filter).await?;
            accessor.with(|mut access| {
                wasmtime::component::StreamReader::new(&mut access, ChangeProducer::new(stream, admission))
                    .map_err(|_| mcp_client::BrokerError::Unavailable)
            })
        }
    }
}

fn broker_request<R: Send + 'static>(
    accessor: &Accessor<HostState, HostData>,
    resource: Resource<mcp_client::Broker>,
    request: BrokerRequest,
    convert: impl FnOnce(BrokerReply) -> Result<R, mcp_client::BrokerError> + Send + 'static,
) -> impl Future<Output = Result<R, mcp_client::BrokerError>> + Send {
    let broker = with_state(accessor, |state| crate::mcp_host::broker(state, resource));
    async move { convert(broker?.request(request).await?) }
}

impl mcp_client::HostWithStore<HostState> for HostData {
    fn open(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<Resource<mcp_client::Broker>, mcp_client::BrokerError>> + Send {
        ready(with_state(accessor, |state| {
            let broker = state.mcp.clone().ok_or(mcp_client::BrokerError::Unavailable)?;
            state.mcp_resources.broker(broker)
        }))
    }
}

impl capability_discovery::Host for HostState {
    fn catalog(&mut self) -> invocation_types::CapabilityCatalog {
        let catalog = self.capability_catalog();
        invocation_types::CapabilityCatalog {
            generation: catalog.epoch().get(),
            operations: catalog.states().map(capability_state_to_wit).collect(),
        }
    }
}

fn capability_state_to_wit(state: CapabilityState) -> invocation_types::CapabilityState {
    invocation_types::CapabilityState {
        operation: match state.operation {
            Capability::ConfigStore => invocation_types::Capability::ConfigStore,
            Capability::PromptHistory => invocation_types::Capability::PromptHistory,
            Capability::SessionStore => invocation_types::Capability::SessionStore,
            Capability::OauthStore => invocation_types::Capability::OauthStore,
            Capability::ResultStore => invocation_types::Capability::ResultStore,
            Capability::ToolCatalog => invocation_types::Capability::ToolCatalog,
            Capability::ToolCall => invocation_types::Capability::ToolCall,
            Capability::WorkspaceInfo => invocation_types::Capability::WorkspaceInfo,
            Capability::WorkspaceExecute => invocation_types::Capability::WorkspaceExecute,
            Capability::ClipboardRead => invocation_types::Capability::ClipboardRead,
            Capability::ClipboardWrite => invocation_types::Capability::ClipboardWrite,
            Capability::UrlOpen => invocation_types::Capability::UrlOpen,
            Capability::Terminal => invocation_types::Capability::Terminal,
            Capability::OutboundHttp => invocation_types::Capability::OutboundHttp,
            Capability::WorkspaceContext => invocation_types::Capability::WorkspaceContext,
            Capability::Instructions => invocation_types::Capability::Instructions,
            Capability::Interaction => invocation_types::Capability::Interaction,
            Capability::SkillService => invocation_types::Capability::SkillService,
            Capability::MemoryService => invocation_types::Capability::MemoryService,
            Capability::WebSearch => invocation_types::Capability::WebSearch,
            Capability::WebFetch => invocation_types::Capability::WebFetch,
            Capability::McpClient => invocation_types::Capability::McpClient,
            Capability::ProviderTurn => invocation_types::Capability::ProviderTurn,
        },
        declared: state.declared,
        granted: state.granted,
        available: state.available,
    }
}

impl host_provider::HostWithStore<HostState> for HostData {
    fn models(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<Vec<String>, host_provider::ProviderError>> + Send {
        let provider = with_state(accessor, |state| state.provider.clone());
        async move {
            let provider = provider.ok_or_else(unavailable_provider_error)?;
            provider
                .models()
                .await
                .map(|models| models.into_iter().map(|model| model.to_string()).collect())
                .map_err(crate::provider_conversion::error_to_wit)
        }
    }

    fn model_catalog(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<Vec<host_provider::ModelCapabilities>, host_provider::ProviderError>> + Send {
        let provider = with_state(accessor, |state| state.provider.clone());
        async move {
            let provider = provider.ok_or_else(unavailable_provider_error)?;
            provider
                .model_catalog()
                .await
                .map(|catalog| {
                    catalog
                        .into_iter()
                        .map(crate::provider_conversion::model_capabilities_to_wit)
                        .collect()
                })
                .map_err(crate::provider_conversion::error_to_wit)
        }
    }

    fn stream_turn(
        accessor: &Accessor<HostState, Self>,
        request: host_provider::TurnRequest,
    ) -> impl Future<
        Output = Result<
            wasmtime::component::StreamReader<Result<host_provider::StreamEvent, host_provider::ProviderError>>,
            host_provider::ProviderError,
        >,
    > + Send {
        let (provider, authority) = with_state(accessor, |state| {
            (state.provider.clone(), state.store_scope.authority.clone())
        });
        async move {
            let provider = provider.ok_or_else(unavailable_provider_error)?;
            let route = provider.route();
            let producer = provider
                .stream_component_observed(request, move |stream, event| {
                    authority
                        .application(|app| app.observe(stream, route, event))
                        .map_err(|error| {
                            trogonai_harness_contracts::provider::ProviderError::Unauthorized(error.to_string())
                        })
                })
                .await
                .map_err(|error| match error {
                    crate::host_provider_service::HostProviderServiceError::Conversion(error) => {
                        host_provider::ProviderError::Malformed(error.to_string())
                    }
                    crate::host_provider_service::HostProviderServiceError::Provider(error) => {
                        crate::provider_conversion::error_to_wit(error)
                    }
                })?;
            accessor.with(|mut access| {
                wasmtime::component::StreamReader::new(&mut access, producer)
                    .map_err(|error| host_provider::ProviderError::Malformed(error.to_string()))
            })
        }
    }
}

type HostData = HasSelf<HostState>;

fn with_state<R>(accessor: &Accessor<HostState, HostData>, operation: impl FnOnce(&mut HostState) -> R) -> R {
    accessor.with(|mut access| operation(access.get()))
}

fn host_stores(accessor: &Accessor<HostState, HostData>) -> (Arc<dyn HostPolicy>, HostStores, StoreScope) {
    with_state(accessor, |state| {
        (
            Arc::clone(&state.policy),
            state.stores.clone(),
            state.store_scope.clone(),
        )
    })
}

async fn set_config(
    policy: Arc<dyn HostPolicy>,
    storage: Arc<dyn ConfigBackend>,
    scope: StoreScope,
    id: String,
    value: Vec<u8>,
) -> Result<(), config_store::ConfigError> {
    policy.config_access()?;
    storage.config_set(&scope, id, value).await
}

async fn append_history(
    policy: Arc<dyn HostPolicy>,
    storage: Arc<dyn HistoryBackend>,
    scope: StoreScope,
    timestamp_ms: i64,
    workspace_root: String,
    text: Vec<u8>,
) -> Result<prompt_history::AppendOutcome, prompt_history::HistoryError> {
    policy.history_access()?;
    storage.history_append(&scope, timestamp_ms, workspace_root, text).await
}

async fn commit_session(
    policy: Arc<dyn HostPolicy>,
    storage: Arc<dyn SessionBackend>,
    scope: StoreScope,
    id: String,
    value: Vec<u8>,
    expected_revision: Option<Vec<u8>>,
) -> Result<Vec<u8>, session_store::SessionError> {
    policy.session_access()?;
    let fresh_root =
        storage.requires_root_admission() && scope.authority.root().is_none() && expected_revision.is_none();
    if storage.requires_root_admission() && scope.authority.root().is_none() && !fresh_root {
        return Err(session_store::SessionError::NotFound);
    }
    let root = trogonai_harness_types::SessionId::new(&id).map_err(|_| session_store::SessionError::InvalidRecord)?;
    let result = storage.session_commit(&scope, id, value, expected_revision).await;
    if result.is_ok() && fresh_root {
        scope
            .admit_root(root)
            .map_err(|_| session_store::SessionError::Failed)?;
    }
    result
}

async fn commit_oauth(
    policy: Arc<dyn HostPolicy>,
    storage: Arc<dyn OauthBackend>,
    scope: StoreScope,
    provider: String,
    value: Vec<u8>,
    expected_revision: Option<Vec<u8>>,
) -> Result<Vec<u8>, oauth_store::OauthStoreError> {
    policy.oauth_access()?;
    storage.oauth_commit(&scope, provider, value, expected_revision).await
}

async fn put_result(
    policy: Arc<dyn HostPolicy>,
    storage: Arc<dyn ResultBackend>,
    scope: StoreScope,
    value: host_tools::ToolResult,
) -> Result<host_tools::SpillReference, result_store::ResultStoreError> {
    policy.result_store_access()?;
    storage.result_put(&scope, value).await
}

fn write_clipboard(state: &mut HostState, text: String) -> Result<(), clipboard::ClipboardError> {
    if text.len() > MAX_VALUE_BYTES {
        return Err(clipboard::ClipboardError::TooLarge);
    }
    state.clipboard = state.policy.clipboard_write(text)?;
    Ok(())
}

macro_rules! empty_host {
    ($($interface:path),+ $(,)?) => {
        $(impl $interface for HostState {})+
    };
}

empty_host!(
    host_tools::Host,
    result_store::Host,
    workspace::Host,
    config_store::Host,
    definitions::Host,
    session_store::Host,
    oauth_store::Host,
    clipboard::Host,
    url_opener::Host,
    terminal_host::Host,
);

impl workspace_context::Host for HostState {}
impl workspace_context::HostInstructionTurn for HostState {
    fn policy(&mut self, turn: Resource<workspace_context::InstructionTurn>) -> workspace_context::InstructionPolicy {
        self.context
            .policy(turn.rep())
            .unwrap_or(workspace_context::InstructionPolicy {
                revision: workspace_context::Revision { value: vec![0; 32] },
                enabled: false,
                filename_order: vec!["AGENTS.md".to_owned()],
                limits: workspace_context::InstructionLimits {
                    file_bytes: 0,
                    total_bytes: 0,
                    scoped_files: 0,
                    diagnostic_records: 0,
                },
            })
    }

    fn drop(&mut self, turn: Resource<workspace_context::InstructionTurn>) -> wasmtime::Result<()> {
        self.context.drop_turn(turn.rep());
        Ok(())
    }
}

impl workspace_context::HostInstructionSelection for HostState {
    fn read(
        &mut self,
        selection: Resource<workspace_context::InstructionSelection>,
    ) -> Result<workspace_context::InstructionBatch, workspace_context::ContextError> {
        self.context.read(selection.rep())
    }

    fn acknowledge(
        &mut self,
        selection: Resource<workspace_context::InstructionSelection>,
    ) -> Result<workspace_context::Revision, workspace_context::ContextError> {
        self.context.acknowledge(selection.rep())
    }

    fn drop(&mut self, selection: Resource<workspace_context::InstructionSelection>) -> wasmtime::Result<()> {
        self.context.drop_selection(selection.rep());
        Ok(())
    }
}

impl workspace_context::HostInstructionTurnWithStore<HostState> for HostData {
    fn gather_initial(
        accessor: &Accessor<HostState, Self>,
        turn: Resource<workspace_context::InstructionTurn>,
        request: workspace_context::InitialInstructionRequest,
    ) -> impl Future<Output = Result<Resource<workspace_context::InstructionSelection>, workspace_context::ContextError>>
    + Send {
        let context = with_state(accessor, |state| state.context.clone());
        async move { context.gather_initial(turn.rep(), request).await.map(Resource::new_own) }
    }

    fn select_for_targets(
        accessor: &Accessor<HostState, Self>,
        turn: Resource<workspace_context::InstructionTurn>,
        request: workspace_context::LaterInstructionRequest,
    ) -> impl Future<Output = Result<Resource<workspace_context::InstructionSelection>, workspace_context::ContextError>>
    + Send {
        let context = with_state(accessor, |state| state.context.clone());
        async move { context.select_request(turn.rep(), request).await.map(Resource::new_own) }
    }
}

impl workspace_context::HostWithStore<HostState> for HostData {
    fn open_instructions(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<Resource<workspace_context::InstructionTurn>, workspace_context::ContextError>> {
        ready(with_state(accessor, |state| {
            state.context.open().map(Resource::new_own)
        }))
    }

    fn read_turn_facts(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<workspace_context::TurnFacts, workspace_context::ContextError>> + Send {
        let context = with_state(accessor, |state| state.context.clone());
        async move { context.turn_facts().await }
    }
}

impl artifacts::Host for HostState {}

impl artifacts::HostArtifact for HostState {
    #[expect(
        clippy::expect_used,
        reason = "the guest can only hold resource handles the host created and has not dropped"
    )]
    fn info(&mut self, artifact: Resource<artifacts::Artifact>) -> artifacts::ArtifactRef {
        self.artifacts
            .info(artifact.rep())
            .expect("artifact resources are created by the host service")
    }

    fn drop(&mut self, artifact: Resource<artifacts::Artifact>) -> wasmtime::Result<()> {
        self.artifacts.drop_artifact(artifact.rep());
        Ok(())
    }
}

impl artifacts::HostScope for HostState {
    fn drop(&mut self, scope: Resource<artifacts::Scope>) -> wasmtime::Result<()> {
        self.artifacts.drop_scope(scope.rep());
        Ok(())
    }
}

impl images::Host for HostState {}

impl artifacts::HostArtifactWithStore<HostState> for HostData {
    fn read(
        accessor: &Accessor<HostState, Self>,
        artifact: Resource<artifacts::Artifact>,
        offset: u64,
        max_bytes: u32,
    ) -> Ready<Result<artifacts::ReadChunk, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.read(artifact.rep(), offset, max_bytes)
        }))
    }

    fn search_text(
        accessor: &Accessor<HostState, Self>,
        artifact: Resource<artifacts::Artifact>,
        query: String,
        start_offset: u64,
        limit: u32,
    ) -> Ready<Result<artifacts::SearchPage, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.search_text(artifact.rep(), &query, start_offset, limit)
        }))
    }
}

impl artifacts::HostScopeWithStore<HostState> for HostData {
    fn put(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        payload: artifacts::Payload,
        lifetime: artifacts::Lifetime,
    ) -> Ready<Result<artifacts::ArtifactRef, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.put(scope.rep(), payload, lifetime)
        }))
    }

    fn open(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        reference: artifacts::ArtifactRef,
    ) -> Ready<Result<Resource<artifacts::Artifact>, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.open(scope.rep(), &reference).map(Resource::new_own)
        }))
    }

    fn retain(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        reference: artifacts::ArtifactRef,
    ) -> Ready<Result<(), artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.retain(scope.rep(), &reference)
        }))
    }

    fn release(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        reference: artifacts::ArtifactRef,
    ) -> Ready<Result<(), artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.release(scope.rep(), &reference)
        }))
    }
}

impl artifacts::HostWithStore<HostState> for HostData {
    fn current_scope(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<Resource<artifacts::Scope>, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.current_scope().map(Resource::new_own)
        }))
    }
}

impl images::HostWithStore<HostState> for HostData {
    fn capture(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        source: images::ImageSource,
    ) -> Ready<Result<images::VerifiedImage, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| match source {
            images::ImageSource::Artifact(reference) => verified_image(state, scope.rep(), &reference),
            images::ImageSource::WorkspaceFile(source) => capture_workspace_file(state, scope.rep(), &source),
            images::ImageSource::Clipboard => Err(artifacts::ArtifactError::Unsupported),
        }))
    }

    fn load(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        reference: artifacts::ArtifactRef,
    ) -> Ready<Result<images::VerifiedImage, artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            verified_image(state, scope.rep(), &reference)
        }))
    }

    fn discard(
        accessor: &Accessor<HostState, Self>,
        scope: Resource<artifacts::Scope>,
        reference: artifacts::ArtifactRef,
    ) -> Ready<Result<(), artifacts::ArtifactError>> {
        ready(with_state(accessor, |state| {
            state.artifacts.release(scope.rep(), &reference)
        }))
    }
}

fn capture_workspace_file(
    state: &HostState,
    scope: u32,
    source: &images::WorkspaceFileSource,
) -> Result<images::VerifiedImage, artifacts::ArtifactError> {
    let info = state
        .policy
        .workspace_info()
        .map_err(|_| artifacts::ArtifactError::Unavailable)?
        .ok_or(artifacts::ArtifactError::Unsupported)?;
    if source.workspace.value != info.root {
        return Err(artifacts::ArtifactError::Denied);
    }
    let relative = std::path::Path::new(&source.path.value);
    if !workspace_relative(relative) {
        return Err(artifacts::ArtifactError::Denied);
    }
    let root = std::path::PathBuf::from(&info.root)
        .canonicalize()
        .map_err(|_| artifacts::ArtifactError::Unavailable)?;
    let canonical = root
        .join(relative)
        .canonicalize()
        .map_err(|_| artifacts::ArtifactError::NotFound)?;
    if !canonical.starts_with(&root) {
        return Err(artifacts::ArtifactError::Denied);
    }
    let metadata = std::fs::metadata(&canonical).map_err(|_| artifacts::ArtifactError::NotFound)?;
    if !metadata.is_file() {
        return Err(artifacts::ArtifactError::InvalidFormat);
    }
    if metadata.len() > u64::try_from(crate::artifact_service::MAX_ARTIFACT_BYTES).unwrap_or(u64::MAX) {
        return Err(artifacts::ArtifactError::TooLarge);
    }
    let bytes = std::fs::read(&canonical).map_err(|_| artifacts::ArtifactError::Failed)?;
    let (artifact, width, height) = state.artifacts.capture_image(scope, bytes)?;
    Ok(images::VerifiedImage {
        media_type: artifact.media_type.clone(),
        byte_length: artifact.byte_length,
        sha256: artifact.sha256.clone(),
        artifact,
        width,
        height,
    })
}

fn workspace_relative(path: &std::path::Path) -> bool {
    !path.as_os_str().is_empty()
        && path.is_relative()
        && path.components().all(|component| {
            matches!(
                component,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )
        })
}

fn verified_image(
    state: &HostState,
    scope: u32,
    reference: &artifacts::ArtifactRef,
) -> Result<images::VerifiedImage, artifacts::ArtifactError> {
    let (artifact, width, height) = state.artifacts.image(scope, reference)?;
    Ok(images::VerifiedImage {
        media_type: artifact.media_type.clone(),
        byte_length: artifact.byte_length,
        sha256: artifact.sha256.clone(),
        artifact,
        width,
        height,
    })
}

impl prompt_history::Host for HostState {
    fn available(&mut self) -> bool {
        self.policy.history_access().is_ok()
    }
}

impl host_tools::HostWithStore<HostState> for HostData {
    fn list_tools(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<Vec<host_tools::Definition>, host_tools::ToolError>> {
        ready(with_state(accessor, |state| state.policy.list_tools()))
    }

    fn call(
        accessor: &Accessor<HostState, Self>,
        request: host_tools::ToolCall,
    ) -> impl Future<Output = Result<host_tools::ToolResult, host_tools::ToolError>> + Send {
        with_state(accessor, |state| state.call_host_tool(request))
    }
}

impl result_store::HostWithStore<HostState> for HostData {
    fn put(
        accessor: &Accessor<HostState, Self>,
        value: host_tools::ToolResult,
    ) -> impl Future<Output = Result<host_tools::SpillReference, result_store::ResultStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        put_result(policy, stores.results, scope, value)
    }

    fn read(
        accessor: &Accessor<HostState, Self>,
        id: String,
        offset: u64,
        max_bytes: u32,
    ) -> impl Future<Output = Result<Vec<u8>, result_store::ResultStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.result_store_access()?;
            stores.results.result_read(&scope, id, offset, max_bytes).await
        }
    }

    fn remove(
        accessor: &Accessor<HostState, Self>,
        id: String,
    ) -> impl Future<Output = Result<(), result_store::ResultStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.result_store_access()?;
            stores.results.result_remove(&scope, id).await
        }
    }
}

impl workspace::HostWithStore<HostState> for HostData {
    fn info(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<Option<workspace::WorkspaceInfo>, workspace::WorkspaceError>> {
        ready(with_state(accessor, |state| state.policy.workspace_info()))
    }

    fn execute(
        accessor: &Accessor<HostState, Self>,
        command: String,
        timeout_ms: u32,
    ) -> Ready<Result<workspace::CommandResult, workspace::WorkspaceError>> {
        ready(with_state(accessor, |state| state.policy.execute(command, timeout_ms)))
    }

    fn git_programs(
        accessor: &Accessor<HostState, Self>,
        command: String,
    ) -> impl Future<Output = Result<workspace::RepositoryGitPrograms, workspace::WorkspaceError>> + Send {
        let policy = with_state(accessor, |state| Arc::clone(&state.policy));
        async move { policy.git_programs(command).await }
    }
}

impl config_store::HostWithStore<HostState> for HostData {
    fn get(
        accessor: &Accessor<HostState, Self>,
        id: String,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, config_store::ConfigError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.config_access()?;
            stores.config.config_get(&scope, id).await
        }
    }

    fn set(
        accessor: &Accessor<HostState, Self>,
        id: String,
        value: Vec<u8>,
    ) -> impl Future<Output = Result<(), config_store::ConfigError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        set_config(policy, stores.config, scope, id, value)
    }
}

impl definitions::HostWithStore<HostState> for HostData {
    fn get(
        accessor: &Accessor<HostState, Self>,
        name: String,
    ) -> impl Future<Output = Result<Option<String>, definitions::DefinitionError>> + Send {
        let source = with_state(accessor, |state| Arc::clone(&state.definitions));
        async move { crate::definitions::serve(source.as_ref(), name).await }
    }
}

impl prompt_history::HostWithStore<HostState> for HostData {
    fn recent(
        accessor: &Accessor<HostState, Self>,
        workspace_root: String,
        limit: u32,
    ) -> impl Future<Output = Result<Vec<String>, prompt_history::HistoryError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.history_access()?;
            stores.history.history_recent(&scope, workspace_root, limit).await
        }
    }

    fn append(
        accessor: &Accessor<HostState, Self>,
        timestamp_ms: i64,
        workspace_root: String,
        text: Vec<u8>,
    ) -> impl Future<Output = Result<prompt_history::AppendOutcome, prompt_history::HistoryError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        append_history(policy, stores.history, scope, timestamp_ms, workspace_root, text)
    }

    fn clear(
        accessor: &Accessor<HostState, Self>,
        workspace_root: String,
    ) -> impl Future<Output = Result<(), prompt_history::HistoryError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.history_access()?;
            stores.history.history_clear(&scope, workspace_root).await
        }
    }
}

impl session_store::HostWithStore<HostState> for HostData {
    fn load(
        accessor: &Accessor<HostState, Self>,
        id: String,
    ) -> impl Future<Output = Result<Option<types::VersionedBytes>, session_store::SessionError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.session_access()?;
            if stores.sessions.requires_root_admission() && scope.authority.root().is_none() {
                return Err(session_store::SessionError::NotFound);
            }
            stores.sessions.session_load(&scope, id).await
        }
    }

    fn commit(
        accessor: &Accessor<HostState, Self>,
        id: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> impl Future<Output = Result<Vec<u8>, session_store::SessionError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        commit_session(policy, stores.sessions, scope, id, value, expected_revision)
    }

    fn list_sessions(
        accessor: &Accessor<HostState, Self>,
    ) -> impl Future<Output = Result<Vec<session_store::SessionMetadata>, session_store::SessionError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.session_access()?;
            if stores.sessions.requires_root_admission() && scope.authority.root().is_none() {
                return Err(session_store::SessionError::NotFound);
            }
            stores.sessions.session_list(&scope).await
        }
    }

    fn remove(
        accessor: &Accessor<HostState, Self>,
        id: String,
    ) -> impl Future<Output = Result<(), session_store::SessionError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.session_access()?;
            if stores.sessions.requires_root_admission() && scope.authority.root().is_none() {
                return Err(session_store::SessionError::NotFound);
            }
            stores.sessions.session_remove(&scope, id).await
        }
    }
}

impl oauth_store::HostWithStore<HostState> for HostData {
    fn load(
        accessor: &Accessor<HostState, Self>,
        provider: String,
    ) -> impl Future<Output = Result<Option<types::VersionedBytes>, oauth_store::OauthStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.oauth_access()?;
            stores.oauth.oauth_load(&scope, provider).await
        }
    }

    fn commit(
        accessor: &Accessor<HostState, Self>,
        provider: String,
        value: Vec<u8>,
        expected_revision: Option<Vec<u8>>,
    ) -> impl Future<Output = Result<Vec<u8>, oauth_store::OauthStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        commit_oauth(policy, stores.oauth, scope, provider, value, expected_revision)
    }

    fn remove(
        accessor: &Accessor<HostState, Self>,
        provider: String,
    ) -> impl Future<Output = Result<(), oauth_store::OauthStoreError>> + Send {
        let (policy, stores, scope) = host_stores(accessor);
        async move {
            policy.oauth_access()?;
            stores.oauth.oauth_remove(&scope, provider).await
        }
    }
}

impl clipboard::HostWithStore<HostState> for HostData {
    fn read_text(accessor: &Accessor<HostState, Self>) -> Ready<Result<Option<String>, clipboard::ClipboardError>> {
        ready(with_state(accessor, |state| {
            state.policy.clipboard_read(state.clipboard.as_deref())
        }))
    }

    fn write_text(accessor: &Accessor<HostState, Self>, text: String) -> Ready<Result<(), clipboard::ClipboardError>> {
        ready(with_state(accessor, |state| write_clipboard(state, text)))
    }
}

impl script_runs::Host for HostState {
    fn available(&mut self) -> bool {
        self.script_runs.available()
    }

    fn start(
        &mut self,
        program: String,
        limits: script_runs::ScriptLimits,
    ) -> Result<Resource<script_runs::Run>, script_runs::StartError> {
        self.script_runs.start(program, &limits).map(Resource::new_own)
    }
}

impl script_runs::HostRun for HostState {
    fn cancel(&mut self, run: Resource<script_runs::Run>) {
        self.script_runs.cancel(run.rep());
    }

    fn drop(&mut self, run: Resource<script_runs::Run>) -> wasmtime::Result<()> {
        self.script_runs.close(run.rep());
        Ok(())
    }
}

impl script_runs::HostRunWithStore<HostState> for HostData {
    fn next(
        accessor: &Accessor<HostState, Self>,
        run: Resource<script_runs::Run>,
        answer: Option<script_runs::ToolAnswer>,
    ) -> impl Future<Output = Result<script_runs::ScriptStep, script_runs::RunError>> + Send {
        let runs = with_state(accessor, |state| state.script_runs.clone());
        runs.next(run.rep(), answer)
    }
}

impl language_sessions::Host for HostState {
    fn available(&mut self) -> bool {
        self.language_runs.available()
    }

    fn open(&mut self, roots: Vec<String>) -> Option<(Resource<language_sessions::Session>, u32)> {
        self.language_runs
            .open(&roots)
            .map(|(rep, deadline)| (Resource::new_own(rep), deadline))
    }
}

impl language_sessions::HostSession for HostState {
    fn drop(&mut self, session: Resource<language_sessions::Session>) -> wasmtime::Result<()> {
        // Dropping the last handle on the services stops their servers.
        self.language_runs.close(session.rep());
        Ok(())
    }
}

impl language_sessions::HostSessionWithStore<HostState> for HostData {
    fn changed(
        accessor: &Accessor<HostState, Self>,
        session: Resource<language_sessions::Session>,
        change: crate::core::trogonstack::trogonai_lsp::types::FileChange,
    ) -> impl Future<Output = ()> + Send {
        let services = with_state(accessor, |state| state.language_runs.get(session.rep()));
        let pending = services.map(|services| services.changed_owned(crate::language_service::file_change_in(change)));
        async move {
            if let Some(pending) = pending {
                pending.await;
            }
        }
    }

    fn diagnostics(
        accessor: &Accessor<HostState, Self>,
        session: Resource<language_sessions::Session>,
        request: crate::core::trogonstack::trogonai_lsp::types::DiagnosticsRequest,
    ) -> impl Future<Output = crate::core::trogonstack::trogonai_lsp::types::Report> + Send {
        let services = with_state(accessor, |state| state.language_runs.get(session.rep()));
        let (session_id, paths, view, deadline) = crate::language_service::diagnostics_request_in(request);
        let pending = services.map(|services| services.diagnostics_owned(&session_id, paths.clone(), view, deadline));
        async move {
            let report = match pending {
                Some(pending) => pending.await,
                None => trogonai_harness_host::DiagnosticsReport {
                    files: Vec::new(),
                    unavailable: paths
                        .into_iter()
                        .map(|path| (path, trogonai_harness_host::Unavailable::ServerFailed))
                        .collect(),
                },
            };
            crate::language_service::report_out(report)
        }
    }

    fn navigate(
        accessor: &Accessor<HostState, Self>,
        session: Resource<language_sessions::Session>,
        request: crate::core::trogonstack::trogonai_lsp::types::NavigationRequest,
    ) -> impl Future<Output = crate::core::trogonstack::trogonai_lsp::types::Navigation> + Send {
        let services = with_state(accessor, |state| state.language_runs.get(session.rep()));
        let query = crate::language_service::query_in(request.query);
        let deadline = std::time::Duration::from_millis(u64::from(request.deadline_millis));
        let pending = services.map(|services| services.navigate_owned(&request.session_id, &query, deadline));
        async move {
            let navigation = match pending {
                Some(pending) => pending.await,
                None => {
                    trogonai_harness_host::Navigation::Unavailable(trogonai_harness_host::Unavailable::ServerFailed)
                }
            };
            crate::language_service::navigation_out(navigation)
        }
    }

    fn shutdown(
        accessor: &Accessor<HostState, Self>,
        session: Resource<language_sessions::Session>,
    ) -> impl Future<Output = ()> + Send {
        let services = with_state(accessor, |state| state.language_runs.get(session.rep()));
        let pending = services.map(|services| services.shutdown_owned());
        async move {
            if let Some(pending) = pending {
                pending.await;
            }
        }
    }
}

impl url_opener::HostWithStore<HostState> for HostData {
    fn open(accessor: &Accessor<HostState, Self>, url: String) -> Ready<url_opener::OpenOutcome> {
        ready(with_state(accessor, |state| state.policy.open_url(url)))
    }
}

impl terminal_host::HostWithStore<HostState> for HostData {
    fn journal_granted(accessor: &Accessor<HostState, Self>) -> Ready<bool> {
        ready(with_state(accessor, |state| state.journal_authority.is_some()))
    }

    async fn run_command(
        accessor: &Accessor<HostState, Self>,
        request: host_tools::ToolCall,
    ) -> Result<
        wasmtime::component::StreamReader<Result<terminal_host::CommandEvent, host_tools::ToolError>>,
        host_tools::ToolError,
    > {
        if request.name != crate::native_host_tools::WORKSPACE_EXECUTE {
            return Err(host_tools::ToolError::Denied);
        }
        accessor.with(|mut access| {
            let limit = request.max_result_bytes;
            let call = access.get().call_host_tool(request);
            let output = crate::terminal_output::CommandOutput::new(limit, call);
            wasmtime::component::StreamReader::new(&mut access, output).map_err(|_| host_tools::ToolError::Failed)
        })
    }

    fn size(accessor: &Accessor<HostState, Self>) -> Ready<Result<types::TerminalSize, terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| state.policy.terminal_size()))
    }

    fn poll_input(
        accessor: &Accessor<HostState, Self>,
        timeout_ms: Option<u32>,
    ) -> Ready<Result<terminal_host::InputReadiness, terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| {
            state.policy.poll_terminal_input(timeout_ms)
        }))
    }

    fn set_title(
        accessor: &Accessor<HostState, Self>,
        title: String,
    ) -> Ready<Result<(), terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| state.policy.set_terminal_title(title)))
    }

    fn set_raw_mode(
        accessor: &Accessor<HostState, Self>,
        enabled: bool,
    ) -> Ready<Result<(), terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| {
            state.policy.set_terminal_raw_mode(enabled)
        }))
    }

    fn cursor_position(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<terminal_host::Cursor, terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| state.policy.cursor_position()))
    }

    fn query_background(
        accessor: &Accessor<HostState, Self>,
    ) -> Ready<Result<terminal_host::Background, terminal_host::TerminalError>> {
        ready(with_state(accessor, |state| state.policy.query_background()))
    }
}

pub(crate) fn add_core_imports(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    host_tools::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::guest_journal::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::host_mutations::add_to_linker::<_, HostData>(linker, |state| state)?;
    result_store::add_to_linker::<_, HostData>(linker, |state| state)?;
    workspace::add_to_linker::<_, HostData>(linker, |state| state)?;
    config_store::add_to_linker::<_, HostData>(linker, |state| state)?;
    definitions::add_to_linker::<_, HostData>(linker, |state| state)?;
    prompt_history::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::session_writers::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::manager_services::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::relationship_records::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::scheduler_transactions::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::authority_reads::add_to_linker::<_, HostData>(linker, |state| state)?;
    session_store::add_to_linker::<_, HostData>(linker, |state| state)?;
    clipboard::add_to_linker::<_, HostData>(linker, |state| state)?;
    url_opener::add_to_linker::<_, HostData>(linker, |state| state)?;
    script_runs::add_to_linker::<_, HostData>(linker, |state| state)?;
    language_sessions::add_to_linker::<_, HostData>(linker, |state| state)?;
    host_provider::add_to_linker::<_, HostData>(linker, |state| state)?;
    mcp_client::add_to_linker::<_, HostData>(linker, |state| state)?;
    workspace_context::add_to_linker::<_, HostData>(linker, |state| state)?;
    capability_discovery::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai_telemetry::sink::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::host_lifecycle_hooks::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::host_model_call::add_to_linker::<_, HostData>(linker, |state| state)?;
    crate::core::trogonstack::trogonai::host_contracts::add_to_linker::<_, HostData>(linker, |state| state)?;
    Ok(())
}

pub(crate) fn add_image_imports(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    artifacts::add_to_linker::<_, HostData>(linker, |state| state)?;
    images::add_to_linker::<_, HostData>(linker, |state| state)
}

pub(crate) fn add_terminal_imports(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    add_image_imports(linker)?;
    terminal_host::add_to_linker::<_, HostData>(linker, |state| state)
}

#[cfg(test)]
mod tests;
