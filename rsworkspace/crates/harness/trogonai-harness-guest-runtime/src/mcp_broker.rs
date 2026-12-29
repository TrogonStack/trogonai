//! ACP MCP adapter over the host-owned typed broker import.

use crate::constants::NOTICE_LIMIT;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::rc::Rc;

use async_trait::async_trait;
use futures_util::FutureExt;
use futures_util::future::{Either, select};
use futures_util::lock::Mutex;
use serde_json::Value;
use trogonai_harness_acp::mcp_broker::{AcpMcpBroker, EngineRequestObserver, McpToolOrigin};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::SearchDetail;
use trogonai_harness_mcp::call_result::{CallResult, CallStatus};
use trogonai_harness_mcp::runtime::{
    Access, CallMeta, DirectorySearch, DirectoryServer, DirectoryTool, DynamicToolAdmission, DynamicToolCaller,
    DynamicToolCatalog, DynamicToolDirectory, RuntimeError, SchemaPayload, SearchResult, SelectedTool,
    ToolSchemaResult, ValidationResult,
};
use trogonai_harness_mcp::server_runtime::{
    DEFAULT_MCP_SEARCH_LIMIT, MAX_MCP_SEARCH_LIMIT, MCP_TOOL_DESCRIPTION_SEARCH_BYTES, MCP_TOOL_SCHEMA_SEARCH_BYTES,
};
use trogonai_harness_text::{
    CapabilityDocument, CapabilityDomain, CapabilityKind, CapabilityRelevancePolicy, CapabilityRequest,
    LexicalPreparedQuery, prefix_by_bytes, retrieve_capabilities,
};
use trogonai_harness_types::{ContentHash, McpToolBinding, ToolImage};
use wit_bindgen::rt::async_support::{StreamResult, spawn_local, yield_async};

use crate::bindings::trogonstack::trogonai_mcp::{client, types};

mod pages;
use pages::ToolPages;

struct Selection {
    server: String,
    original_name: String,
    catalog: u64,
    connection: u64,
    auth: u64,
    tool: client::SelectedTool,
}

#[derive(Clone, Copy)]
struct Floor {
    catalog: u64,
    connection: u64,
    auth: u64,
}

struct Shared {
    floors: RefCell<BTreeMap<String, Floor>>,
    selected: RefCell<BTreeMap<String, Selection>>,
    notices: RefCell<VecDeque<String>>,
    /// Servers whose watch ended, to be watched again at the next lookup.
    unwatched: RefCell<BTreeSet<String>>,
}

impl Shared {
    fn new() -> Self {
        Self {
            floors: RefCell::new(BTreeMap::new()),
            selected: RefCell::new(BTreeMap::new()),
            notices: RefCell::new(VecDeque::new()),
            unwatched: RefCell::new(BTreeSet::new()),
        }
    }

    /// Records that `server` is no longer watched. A watch the host failed may
    /// have hidden a revocation, so what was selected under it is given up; one
    /// it merely closed leaves the host's own check at the call.
    fn watch_ended(&self, server: &str, failure: Option<&client::BrokerError>) {
        self.unwatched.borrow_mut().insert(server.to_owned());
        if let Some(error) = failure {
            self.selected
                .borrow_mut()
                .retain(|_, selection| selection.server != server);
            self.note(format!("mcp server {server} is no longer watched: {error:?}"));
        }
    }

    fn floor_mut(&self, server: &str) -> std::cell::RefMut<'_, Floor> {
        if !self.floors.borrow().contains_key(server) {
            self.floors.borrow_mut().insert(
                server.to_owned(),
                Floor {
                    catalog: 0,
                    connection: 0,
                    auth: 0,
                },
            );
        }
        std::cell::RefMut::map(self.floors.borrow_mut(), |floors| {
            floors.get_mut(server).expect("floor inserted")
        })
    }

    fn note(&self, text: String) {
        let mut notices = self.notices.borrow_mut();
        if notices.len() == NOTICE_LIMIT {
            notices.pop_front();
        }
        notices.push_back(text);
    }

    fn apply(&self, server_id: &str, event: client::ChangeEvent) {
        if event.server.value != server_id {
            return;
        }
        let mut floor = self.floor_mut(server_id);
        match event.value {
            client::Change::Catalog(_) => {
                floor.catalog = floor.catalog.max(event.catalog_generation);
                self.note(format!("mcp server {server_id} catalog changed"));
            }
            client::Change::Authentication(_) => {
                floor.auth = floor.auth.max(event.auth_generation);
                self.note(format!("mcp server {server_id} authentication changed"));
            }
            client::Change::State(_) => {
                floor.connection = floor.connection.max(event.connection_generation.saturating_add(1));
                self.note(format!("mcp server {server_id} connection changed"));
            }
            client::Change::Invalidated => {
                floor.catalog = floor.catalog.max(event.catalog_generation.saturating_add(1));
                floor.connection = floor.connection.max(event.connection_generation.saturating_add(1));
                floor.auth = floor.auth.max(event.auth_generation.saturating_add(1));
                self.note(format!("mcp server {server_id} revoked"));
            }
            client::Change::ResourceUpdated(uri) => {
                self.note(format!("mcp resource updated: {uri}"));
            }
        }
        drop(floor);
        self.selected
            .borrow_mut()
            .retain(|_, selection| selection.server != server_id || self.fresh(selection));
    }

    fn fresh(&self, selection: &Selection) -> bool {
        let floors = self.floors.borrow();
        let Some(floor) = floors.get(&selection.server) else {
            return true;
        };
        selection.catalog >= floor.catalog && selection.connection >= floor.connection && selection.auth >= floor.auth
    }
}

/// The host's MCP broker, seen from the guest: it searches the host's catalogue,
/// admits and calls tools through the host, and keeps one catalogue watch open
/// for as long as it lives. The guest holds no connection of its own.
pub struct WitMcpBroker {
    broker: RefCell<Option<client::Broker>>,
    shared: Rc<Shared>,
    subscribed: Cell<bool>,
    subscribed_servers: Mutex<BTreeSet<String>>,
    watch_cancel: CancelToken,
}

impl Default for WitMcpBroker {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WitMcpBroker {
    fn drop(&mut self) {
        self.watch_cancel.cancel();
    }
}

impl WitMcpBroker {
    /// A broker that opens the host's broker on first use.
    pub fn new() -> Self {
        Self {
            broker: RefCell::new(None),
            shared: Rc::new(Shared::new()),
            subscribed: Cell::new(false),
            subscribed_servers: Mutex::new(BTreeSet::new()),
            watch_cancel: CancelToken::new(),
        }
    }

    /// Holds `tool` again unless `error` says the host no longer honours it.
    fn hold_unless_revoked(&self, tool: client::SelectedTool, error: Option<&client::BrokerError>) {
        if !error.is_some_and(revokes_selection) {
            self.hold(tool);
        }
    }

    fn hold(&self, tool: client::SelectedTool) {
        let info = tool.describe();
        self.shared.selected.borrow_mut().insert(
            info.advertised_name.clone(),
            Selection {
                server: info.server.value,
                original_name: info.definition.name,
                catalog: info.catalog_generation,
                connection: info.connection_generation,
                auth: info.auth_generation,
                tool,
            },
        );
    }

    fn contains_fresh(&self, name: &str) -> bool {
        let mut selected = self.shared.selected.borrow_mut();
        let fresh = selected.get(name).is_some_and(|selection| self.shared.fresh(selection));
        if !fresh {
            selected.remove(name);
        }
        fresh
    }

    fn take_fresh(&self, name: &str) -> Result<client::SelectedTool, RuntimeError> {
        if !self.contains_fresh(name) {
            return Err(RuntimeError::failed("MCP selection disappeared"));
        }
        self.shared
            .selected
            .borrow_mut()
            .remove(name)
            .map(|selection| selection.tool)
            .ok_or_else(|| RuntimeError::failed("MCP selection disappeared"))
    }

    fn drain_notices(&self, progress: &mut dyn for<'a> FnMut(&'a str)) {
        let notes: Vec<String> = self.shared.notices.borrow_mut().drain(..).collect();
        for note in notes {
            progress(&note);
        }
    }

    fn watching(&self) -> bool {
        self.subscribed.get() && self.shared.unwatched.borrow().is_empty()
    }

    async fn ensure_subscribed(&self, broker: &client::Broker) -> Result<(), RuntimeError> {
        if self.watching() {
            return Ok(());
        }
        let mut subscribed_servers = self.subscribed_servers.lock().await;
        if self.watching() {
            return Ok(());
        }
        self.subscribed.set(false);
        for server in std::mem::take(&mut *self.shared.unwatched.borrow_mut()) {
            subscribed_servers.remove(&server);
        }
        let servers = broker.configured().await.map_err(broker_error)?;
        for server in servers {
            if subscribed_servers.contains(&server.id.value) {
                continue;
            }
            let stream = broker
                .watch(
                    server.id.clone(),
                    client::WatchFilter {
                        catalogs: vec![
                            client::CatalogKind::Tools,
                            client::CatalogKind::Resources,
                            client::CatalogKind::Templates,
                            client::CatalogKind::Prompts,
                        ],
                        resource_uris: Vec::new(),
                    },
                )
                .await
                .map_err(broker_error)?;
            subscribed_servers.insert(server.id.value.clone());
            let shared = Rc::clone(&self.shared);
            let cancel = self.watch_cancel.clone();
            let server_id = server.id.value;
            spawn_local(async move {
                let mut stream = stream;
                loop {
                    let read = Box::pin(stream.read(Vec::with_capacity(8)).fuse());
                    let cancelled = Box::pin(cancel.cancelled().fuse());
                    let (status, events) = match select(read, cancelled).await {
                        Either::Left((result, _)) => result,
                        Either::Right(_) => return,
                    };
                    for event in events {
                        match event {
                            Ok(event) => shared.apply(&server_id, event),
                            Err(error) => {
                                shared.watch_ended(&server_id, Some(&error));
                                return;
                            }
                        }
                    }
                    if !matches!(status, StreamResult::Complete(_)) {
                        shared.watch_ended(&server_id, None);
                        return;
                    }
                }
            });
        }
        self.subscribed.set(true);
        Ok(())
    }

    async fn take_broker(&self) -> Result<client::Broker, RuntimeError> {
        if let Some(broker) = self.broker.borrow_mut().take() {
            return Ok(broker);
        }
        client::open().await.map_err(broker_error)
    }

    fn retain_broker(&self, broker: client::Broker) {
        *self.broker.borrow_mut() = Some(broker);
    }

    async fn ensure_selected(&self, name: &str) -> Result<bool, RuntimeError> {
        self.ensure_selected_pass(name, false).await
    }

    async fn ensure_selected_pass(&self, name: &str, rescanned: bool) -> Result<bool, RuntimeError> {
        if self.contains_fresh(name) {
            return Ok(true);
        }

        let broker = self.take_broker().await?;
        if let Err(error) = self.ensure_subscribed(&broker).await {
            self.retain_broker(broker);
            return Err(error);
        }
        let configured = broker.configured().await.map_err(broker_error);
        let configured = match configured {
            Ok(configured) => configured,
            Err(error) => {
                self.retain_broker(broker);
                return Err(error);
            }
        };

        let mut failure = None;
        for server in configured {
            if !server.capabilities.tools {
                continue;
            }
            match select_advertised(&broker, &server.id, name).await {
                Ok(None) => {}
                Ok(Some(selected)) => {
                    self.hold(selected);
                    self.retain_broker(broker);
                    yield_async().await;
                    if self.contains_fresh(name) {
                        return Ok(true);
                    }
                    if rescanned {
                        return Ok(false);
                    }
                    return Box::pin(self.ensure_selected_pass(name, true)).await;
                }
                Err(error) => {
                    failure.get_or_insert(error);
                }
            }
        }
        self.retain_broker(broker);
        // One server that cannot answer does not hide another's tool, but the
        // tool is not known to be absent while any server went unasked.
        failure.map_or(Ok(false), Err)
    }

    async fn selected_advertisement(&self, name: &str) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        if !self.ensure_selected(name).await? {
            return Ok(None);
        }
        let selected = self.take_fresh(name)?;
        let info = selected.describe();
        let advertisement = selected.advertise().await;
        self.hold_unless_revoked(selected, advertisement.as_ref().err());
        let payload = advertisement_payload(advertisement.map_err(broker_error)?, binding(&info)?);
        Ok(Some(payload))
    }

    async fn call_inner(
        &self,
        name: &str,
        arguments_json: &str,
        meta: CallMeta<'_>,
        cancel: &CancelToken,
        progress: &mut dyn for<'a> FnMut(&'a str),
        requests: Option<&dyn EngineRequestObserver>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        if !self.ensure_selected(name).await? {
            return Ok(None);
        }
        self.drain_notices(progress);
        let selected = self.take_fresh(name)?;
        let stream = selected
            .call(
                arguments_json.to_owned(),
                client::CallMeta {
                    traceparent: meta.traceparent.map(str::to_owned),
                    idempotency_key: meta.idempotency_key.map(str::to_owned),
                },
            )
            .await;
        let mut stream = match stream {
            Ok(stream) => stream,
            Err(error) => {
                self.hold_unless_revoked(selected, Some(&error));
                return Err(broker_error(error));
            }
        };
        let mut answer = None;
        loop {
            let read = Box::pin(stream.read(Vec::with_capacity(8)).fuse());
            let cancelled = Box::pin(cancel.cancelled().fuse());
            let (status, events) = match select(read, cancelled).await {
                Either::Left((result, _)) => result,
                Either::Right(_) => return Err(RuntimeError::failed("MCP call cancelled")),
            };
            self.drain_notices(progress);
            for event in events {
                match event.map_err(broker_error)? {
                    client::OperationEvent::Completed(client::Response::Tool(result)) => {
                        answer = Some(call_result(result));
                    }
                    client::OperationEvent::Completed(_) => {
                        return Err(RuntimeError::failed("MCP tool call returned another feature"));
                    }
                    client::OperationEvent::InputRequired(pending) => {
                        for request in pending.requests() {
                            progress(&format!("mcp input required: {}", request.message));
                        }
                        pending.cancel();
                        return Err(RuntimeError::failed(
                            "MCP tool call requires interaction the session cancelled",
                        ));
                    }
                    client::OperationEvent::EngineRequest(handle) => {
                        if let Some(requests) = requests {
                            requests.engine_request(handle);
                        }
                    }
                    client::OperationEvent::Progress(event) => progress(&progress_text(&event)),
                    client::OperationEvent::InputProgress(event) => {
                        progress(&input_progress_text(&event));
                    }
                }
            }
            if !matches!(status, StreamResult::Complete(_)) {
                break;
            }
        }
        self.hold(selected);
        answer
            .map(Some)
            .ok_or_else(|| RuntimeError::failed("MCP tool call ended without a result"))
    }
}

#[async_trait(?Send)]
impl DynamicToolCatalog for WitMcpBroker {
    fn read_cancellation(&self) -> trogonai_harness_mcp::runtime::CatalogReadCancellation {
        trogonai_harness_mcp::runtime::CatalogReadCancellation::DropSafe
    }

    async fn search(
        &self,
        query: &str,
        limit: usize,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<SearchResult, RuntimeError> {
        require_unscoped(access)?;
        let broker = self.take_broker().await?;
        if let Err(error) = self.ensure_subscribed(&broker).await {
            self.retain_broker(broker);
            return Err(error);
        }
        let search = Box::pin(
            broker
                .search_tools(query.to_owned(), u32::try_from(limit).unwrap_or(u32::MAX))
                .fuse(),
        );
        let result = if let Some(cancel) = cancel {
            match select(search, Box::pin(cancel.cancelled().fuse())).await {
                Either::Left((answer, _)) => answer.map_err(broker_error),
                Either::Right(_) => Err(RuntimeError::failed("MCP search cancelled")),
            }
        } else {
            search.await.map_err(broker_error)
        };
        self.retain_broker(broker);
        let result = result?;
        let mut selected_tools = Vec::with_capacity(result.selected_tools.len());
        for selected in result.selected_tools {
            let info = selected.describe();
            let binding = binding(&info)?;
            let advertisement = selected.advertise().await.map_err(broker_error)?;
            let schema = advertisement_payload(advertisement, binding);
            if let ToolSchemaResult::Selected(payload) = schema {
                selected_tools.push(SelectedTool {
                    name: info.advertised_name.clone(),
                    schema_json: payload.model_output,
                    mcp_binding: payload.binding,
                });
            }
            self.hold(selected);
        }
        Ok(SearchResult {
            model_output: result.model_output,
            notice: result.notice,
            selected_tools,
        })
    }

    async fn nearest(&self, name: &str, access: Access<'_>) -> Vec<String> {
        trogonai_harness_mcp::runtime::nearest_tools(self, name, access).await
    }

    async fn schema_for(
        &self,
        name: &str,
        access: Access<'_>,
        cancel: Option<&CancelToken>,
    ) -> Result<Option<ToolSchemaResult>, RuntimeError> {
        require_unscoped(access)?;
        if cancel.is_some_and(CancelToken::is_cancelled) {
            return Err(RuntimeError::failed("MCP selection cancelled"));
        }
        self.selected_advertisement(name).await
    }
}

#[async_trait(?Send)]
impl DynamicToolAdmission for WitMcpBroker {
    async fn has(&self, name: &str, access: Access<'_>) -> bool {
        require_unscoped(access).is_ok() && self.ensure_selected(name).await.unwrap_or(false)
    }

    async fn validate(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        if require_unscoped(access).is_err() || !self.ensure_selected(name).await? {
            return Ok(ValidationResult::NotAvailable);
        }
        let selected = self.take_fresh(name)?;
        let result = selected.validate(arguments_json.to_owned()).await;
        self.hold_unless_revoked(selected, result.as_ref().err());
        Ok(match result.map_err(broker_error)? {
            client::Validation::Valid => ValidationResult::Valid,
            client::Validation::Invalid(reason) => ValidationResult::Invalid(reason),
            client::Validation::Unavailable => ValidationResult::NotAvailable,
        })
    }
}

#[async_trait(?Send)]
impl DynamicToolCaller for WitMcpBroker {
    async fn call(&self, name: &str, arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.call_with_meta(name, arguments_json, Access::Unrestricted, CallMeta::default())
            .await
    }

    async fn call_with_meta(
        &self,
        name: &str,
        arguments_json: &str,
        access: Access<'_>,
        meta: CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        match access {
            Access::Unrestricted => {
                self.call_inner(name, arguments_json, meta, &CancelToken::new(), &mut |_| {}, None)
                    .await
            }
            Access::Disabled | Access::Scoped(_) => self.call_with_access(name, arguments_json, access).await,
        }
    }
}

#[async_trait(?Send)]
impl AcpMcpBroker for WitMcpBroker {
    async fn call_cancellable(
        &self,
        name: &str,
        arguments_json: &str,
        meta: CallMeta<'_>,
        cancel: &CancelToken,
        progress: &mut dyn for<'a> FnMut(&'a str),
        requests: Option<&dyn EngineRequestObserver>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        self.call_inner(name, arguments_json, meta, cancel, progress, requests)
            .await
    }

    fn origin(&self, name: &str) -> Option<McpToolOrigin> {
        let selected = self.shared.selected.borrow();
        let selection = selected.get(name)?;
        Some(McpToolOrigin {
            server: selection.server.clone(),
            tool: selection.original_name.clone(),
        })
    }
}

/// One server's tools, as the broker lists them.
struct ListedServer {
    server: client::ConfiguredServer,
    tools: Vec<types::McpTool>,
}

impl WitMcpBroker {
    /// Every server with tools, or only `only`, with all of its tools.
    ///
    /// Listing selects nothing, so browsing leaves the model's tools as they
    /// were.
    async fn listed(&self, only: Option<&str>) -> Result<Vec<ListedServer>, RuntimeError> {
        let broker = self.take_broker().await?;
        let listed = self.list_with(&broker, only).await;
        self.retain_broker(broker);
        listed
    }

    async fn list_with(&self, broker: &client::Broker, only: Option<&str>) -> Result<Vec<ListedServer>, RuntimeError> {
        self.ensure_subscribed(broker).await?;
        let mut listed = Vec::new();
        let mut failure = None;
        for server in broker.configured().await.map_err(broker_error)? {
            if !server.capabilities.tools || only.is_some_and(|only| only != server.id.value) {
                continue;
            }
            match list_every_tool(broker, &server.id).await {
                Ok(tools) => listed.push(ListedServer { server, tools }),
                Err(error) => {
                    self.shared
                        .note(format!("mcp server {} could not list its tools", server.id.value));
                    failure.get_or_insert(error);
                }
            }
        }
        match failure {
            Some(error) if listed.is_empty() => Err(error),
            _ => Ok(listed),
        }
    }

    /// The name a program calls `tool` by, which only the host can say.
    ///
    /// The selection that tells it is dropped at once, so nothing stays held.
    async fn advertised_name(&self, server: &client::ServerId, tool: &str) -> Option<String> {
        let broker = self.take_broker().await.ok()?;
        let selected = broker.select_tool(server.clone(), tool.to_owned()).await;
        self.retain_broker(broker);
        Some(selected.ok()??.describe().advertised_name)
    }
}

/// The catalogue as a program browses it.
///
/// `servers` and `search` hold no selection, so browsing never changes which
/// tools the model has. `describe` keeps the one selection it needs to read a
/// tool's definition, as the broker's own lookups do, so a call that follows
/// does not select it again.
#[async_trait(?Send)]
impl DynamicToolDirectory for WitMcpBroker {
    async fn servers(&self, access: Access<'_>) -> Result<Vec<DirectoryServer>, RuntimeError> {
        require_unscoped(access)?;
        Ok(self
            .listed(None)
            .await?
            .into_iter()
            .map(|listed| DirectoryServer {
                description: listed
                    .server
                    .info
                    .and_then(|info| info.instructions)
                    .and_then(|text| text.lines().next().map(str::to_owned))
                    .filter(|line| !line.is_empty()),
                server: listed.server.id.value,
                tools: listed.tools.len(),
            })
            .collect())
    }

    async fn search(
        &self,
        search: DirectorySearch<'_>,
        access: Access<'_>,
    ) -> Result<Vec<DirectoryTool>, RuntimeError> {
        require_unscoped(access)?;
        let listed = self.listed(search.server).await?;
        let candidates: Vec<(&ListedServer, &types::McpTool)> = listed
            .iter()
            .flat_map(|server| server.tools.iter().map(move |tool| (server, tool)))
            .collect();
        // Ranked the way the native catalogue ranks the same tools.
        let documents: Vec<CapabilityDocument> = candidates
            .iter()
            .map(|(server, tool)| {
                CapabilityDocument::new(
                    [&tool.name, &tool.name],
                    &tool.name,
                    [
                        &server.server.id.value,
                        &tool.name,
                        &tool.name,
                        tool.title.as_deref().unwrap_or(""),
                    ],
                    &[],
                    [
                        prefix_by_bytes(&tool.description, MCP_TOOL_DESCRIPTION_SEARCH_BYTES),
                        prefix_by_bytes(&tool.input_schema_json, MCP_TOOL_SCHEMA_SEARCH_BYTES),
                        "",
                    ],
                )
            })
            .collect();
        let limit = if search.limit == 0 {
            DEFAULT_MCP_SEARCH_LIMIT
        } else {
            search.limit
        }
        .min(MAX_MCP_SEARCH_LIMIT);
        let Ok(query) = LexicalPreparedQuery::prepare(search.text) else {
            return Ok(Vec::new());
        };
        let request = CapabilityRequest {
            query: &query,
            kind: CapabilityKind::Mcp,
            server: search.server,
            limit,
            cursor: None,
            relevance_policy: CapabilityRelevancePolicy::Compatible,
        };
        let Ok(page) = retrieve_capabilities(&request, CapabilityDomain::Mcp, &documents) else {
            return Ok(Vec::new());
        };
        let mut found = Vec::with_capacity(page.matches.len());
        for matched in page.matches {
            let (server, tool) = candidates[matched.document_index];
            let Some(name) = self.advertised_name(&server.server.id, &tool.name).await else {
                continue;
            };
            found.push(DirectoryTool {
                name,
                server: server.server.id.value.clone(),
                description: tool.description.clone(),
                input_schema_json: (search.detail == SearchDetail::Schema).then(|| tool.input_schema_json.clone()),
            });
        }
        Ok(found)
    }

    async fn describe(&self, name: &str, access: Access<'_>) -> Result<Option<DirectoryTool>, RuntimeError> {
        require_unscoped(access)?;
        if !self.ensure_selected(name).await? {
            return Ok(None);
        }
        let selected = self.take_fresh(name)?;
        let info = selected.describe();
        self.hold(selected);
        Ok(Some(DirectoryTool {
            name: info.advertised_name,
            server: info.server.value,
            description: info.definition.description,
            input_schema_json: Some(info.definition.input_schema_json),
        }))
    }
}

/// The broker cannot check a captured view, so only unscoped access reaches it,
/// for browsing as for calling.
fn require_unscoped(access: Access<'_>) -> Result<(), RuntimeError> {
    match access {
        Access::Unrestricted => Ok(()),
        Access::Disabled | Access::Scoped(_) => Err(RuntimeError::failed("McpAccessDenied")),
    }
}

/// Whether the host's `error` means a retained selection will never work again.
const fn revokes_selection(error: &client::BrokerError) -> bool {
    matches!(error, client::BrokerError::Stale | client::BrokerError::Denied)
}

/// The tool `server` advertises as `name`, selected.
async fn select_advertised(
    broker: &client::Broker,
    server: &client::ServerId,
    name: &str,
) -> Result<Option<client::SelectedTool>, RuntimeError> {
    let mut pages = ToolPages::default();
    let mut cursor = None;
    loop {
        let page = broker.list_tools(server.clone(), cursor).await.map_err(broker_error)?;
        cursor = pages.turn(page.tools.len(), page.next_cursor)?;
        for tool in page.tools {
            let selected = broker
                .select_tool(server.clone(), tool.name)
                .await
                .map_err(broker_error)?;
            if let Some(selected) = selected.filter(|selected| selected.describe().advertised_name == name) {
                return Ok(Some(selected));
            }
        }
        if cursor.is_none() {
            return Ok(None);
        }
    }
}

/// Every tool `server` lists.
async fn list_every_tool(
    broker: &client::Broker,
    server: &client::ServerId,
) -> Result<Vec<types::McpTool>, RuntimeError> {
    let mut pages = ToolPages::default();
    let mut tools = Vec::new();
    let mut cursor = None;
    loop {
        let page = broker.list_tools(server.clone(), cursor).await.map_err(broker_error)?;
        cursor = pages.turn(page.tools.len(), page.next_cursor)?;
        tools.extend(page.tools);
        if cursor.is_none() {
            return Ok(tools);
        }
    }
}

fn progress_text(event: &types::ProgressEvent) -> String {
    match &event.message {
        Some(message) if !message.is_empty() => message.clone(),
        _ => format!("mcp progress {}: {}", event.token, event.progress),
    }
}

fn input_progress_text(event: &client::InputProgress) -> String {
    let phase = match event.phase {
        client::InputPhase::AwaitingConsent => "awaiting consent",
        client::InputPhase::AwaitingCompletion => "awaiting completion",
        client::InputPhase::Completed => "completed",
        client::InputPhase::Cancelled => "cancelled",
    };
    if event.id == "url" {
        format!("mcp url {phase}")
    } else {
        format!("mcp input {} {phase}", event.id)
    }
}

fn broker_error(error: client::BrokerError) -> RuntimeError {
    RuntimeError::failed(format!("MCP broker error: {error:?}"))
}

fn binding(info: &client::SelectedToolInfo) -> Result<McpToolBinding, RuntimeError> {
    let digest: [u8; 32] = info
        .definition_digest
        .as_slice()
        .try_into()
        .map_err(|_| RuntimeError::failed("MCP tool definition digest is invalid"))?;
    Ok(McpToolBinding {
        runtime_generation: info.runtime_generation,
        connection_generation: info.connection_generation,
        catalog_generation: info.catalog_generation,
        auth_generation: info.auth_generation,
        authority_id: info.authority_id,
        definition_digest: ContentHash::from_bytes(digest),
    })
}

fn advertisement_payload(advertisement: client::Advertisement, binding: McpToolBinding) -> ToolSchemaResult {
    match advertisement {
        client::Advertisement::Selected(payload) => ToolSchemaResult::Selected(SchemaPayload {
            model_output: payload.model_output,
            notice: payload.notice,
            binding: Some(binding),
        }),
        client::Advertisement::Rejected(payload) => ToolSchemaResult::Rejected(SchemaPayload {
            model_output: payload.model_output,
            notice: payload.notice,
            binding: Some(binding),
        }),
    }
}

fn call_result(result: types::ToolCallResult) -> CallResult {
    let mut text = Vec::new();
    let mut images = Vec::new();
    for content in result.content {
        match content.value {
            types::ContentValue::Text(value) => text.push(value),
            types::ContentValue::Image(image) => images.push(ToolImage {
                data: trogonai_harness_text::base64::encode(&image.data),
                mime_type: image.media_type,
            }),
            types::ContentValue::Audio(audio) => text.push(
                Value::from_iter([
                    ("type", Value::from("audio")),
                    ("mimeType", Value::from(audio.media_type)),
                    ("delivery", Value::from("audio content was not sent to the model")),
                ])
                .to_string(),
            ),
            types::ContentValue::ResourceLink(link) => text.push(
                Value::from_iter([
                    ("type", Value::from("resource_link")),
                    ("uri", Value::from(link.uri)),
                    ("name", Value::from(link.name)),
                    ("title", Value::from(link.title)),
                    ("description", Value::from(link.description)),
                    ("mimeType", Value::from(link.mime_type)),
                    ("size", Value::from(link.size)),
                ])
                .to_string(),
            ),
            types::ContentValue::Embedded(resource) => {
                let content = match resource.data {
                    types::ResourceData::Text(value) => ("text", Value::from(value)),
                    types::ResourceData::Blob(_) => (
                        "delivery",
                        Value::from("binary resource content was not sent to the model"),
                    ),
                };
                let described = Value::from_iter([
                    ("uri", Value::from(resource.uri)),
                    ("mimeType", Value::from(resource.media_type)),
                    content,
                ]);
                text.push(Value::from_iter([("type", Value::from("resource")), ("resource", described)]).to_string());
            }
        }
    }
    // A server repeats its structured result as text for clients that read only
    // text, so it is needed only when that text is missing.
    if text.iter().all(String::is_empty)
        && let Some(structured) = result.structured_json
    {
        text.push(structured);
    }
    CallResult {
        model_output: text.join("\n"),
        images,
        status: match result.status {
            types::CallStatus::Success if result.is_error => CallStatus::ToolFailure,
            types::CallStatus::Success => CallStatus::Success,
            types::CallStatus::ToolFailure => CallStatus::ToolFailure,
            types::CallStatus::ProtocolFailure => CallStatus::ProtocolFailure,
            types::CallStatus::InputRequired => CallStatus::InputRequired,
        },
        input_required: None,
        durable_text: None,
    }
}

#[cfg(test)]
mod tests;
