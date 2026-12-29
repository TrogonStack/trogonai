//! One explicitly granted local server, owned for the lifetime of this world.
//! Stdio protocol state stays on its owner future. Only the broker handle enters Wasmtime.

mod catalog;
mod constants;
#[cfg(test)]
mod tests;

use std::cell::{Cell, RefCell};
use std::io::Read as _;
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, ensure};
use serde::Deserialize;
use serde_json::Value;
use trogonai_harness_host::{Environment as _, process::Command};
use trogonai_harness_host_native::{BlockingTimer, NativeProcessAttach, ProcessEnvironment, SystemClock};
use trogonai_harness_mcp::config_file::{is_valid_env_name, is_valid_server_name};
use trogonai_harness_mcp::features::tools;
use trogonai_harness_mcp::protocol_negotiation::{
    LegacyInitializeObservation, LegacyStdioVersion, Protocol, classify_legacy_initialize_response,
};
use trogonai_harness_mcp::runtime::CallMeta;
use trogonai_harness_mcp::server_runtime::{handshake, limits, requests};
use trogonai_harness_mcp::stdio_dispatcher::{Dispatcher, DispatcherSeams, RequestOptions, Routes};
use trogonai_harness_mcp::{NotificationSink, schema};
use trogonai_harness_wasmtime_host::HostState;
use trogonai_harness_wasmtime_host::mcp_broker::{
    BrokerReply, BrokerRequest, McpBrokerHandle, McpBrokerOwner, OwnerChangeEvent, OwnerOperationEvent,
};
use trogonai_harness_wasmtime_host::mcp_client_component::trogonstack::trogonai_mcp::{
    client::{self, BrokerError as Error},
    types,
};
use trogonai_harness_wasmtime_host::mcp_conversion::tool_result_to_wit;
use trogonai_harness_wasmtime_host::mcp_events::{EventSink, StreamCancellation};

use catalog::Catalog;
use constants::{CALL_BYTES, CAPACITY, CONFIG_BYTES, MAX_WATCHES, STARTUP};
use limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES as DISCOVERY_BYTES;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Grant {
    name: String,
    program: String,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    pass_env: Vec<String>,
}

fn read_grant(path: &Path) -> anyhow::Result<(String, Command)> {
    ensure!(
        path.is_absolute() && path.is_file(),
        "expected an absolute MCP configuration file"
    );
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(CONFIG_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= CONFIG_BYTES, "MCP configuration exceeds 64 KiB");
    let grant: Grant = serde_json::from_slice(&bytes).map_err(|_| anyhow::anyhow!("invalid MCP configuration"))?;
    ensure!(is_valid_server_name(&grant.name), "invalid MCP server name");
    ensure!(
        Path::new(&grant.program).is_absolute(),
        "expected an absolute MCP program"
    );
    let mut environment = std::collections::BTreeMap::new();
    for key in grant.pass_env {
        ensure!(is_valid_env_name(&key), "invalid MCP environment binding");
        let value = ProcessEnvironment
            .var(&key)
            .filter(|v| !v.is_empty())
            .context("missing MCP environment binding")?;
        environment.insert(key, value);
    }
    let mut command = Command::new(grant.program).with_only(environment).ending_detached();
    command.args = grant.args;
    Ok((grant.name, command))
}

pub(super) async fn run<T>(
    path: Option<&Path>,
    state: HostState,
    guest: impl AsyncFnOnce(HostState) -> T,
) -> anyhow::Result<T> {
    let Some(path) = path else {
        return Ok(guest(state).await);
    };
    let (name, command) = read_grant(path)?;
    serve(name, command, async |handle| guest(state.with_mcp_broker(handle)).await).await
}

async fn serve<T>(name: String, command: Command, guest: impl AsyncFnOnce(McpBrokerHandle) -> T) -> anyhow::Result<T> {
    let generation = limits::allocate_runtime_generation().get();
    let dispatcher = Dispatcher::start(&NativeProcessAttach, command, generation, DISCOVERY_BYTES).await?;
    let server = Server {
        dispatcher,
        clock: SystemClock::new(),
        name,
        generation,
        catalog_generation: Cell::new(1),
        watches: RefCell::new(Vec::new()),
    };
    let result = async {
        let identity = tokio::time::timeout(STARTUP, server.initialize())
            .await
            .context("MCP startup timed out")??;
        let capacity = NonZeroUsize::new(CAPACITY).context("empty MCP queue")?;
        let (handle, owner) = McpBrokerHandle::channel(capacity, capacity);
        let mut running = std::pin::pin!(guest(handle));
        Ok(tokio::select! {
            output = &mut running => output,
            () = server.listen(owner, identity) => running.await,
        })
    }
    .await;
    server.dispatcher.shutdown(server.seams()).await;
    result
}

struct Server {
    dispatcher: Dispatcher,
    clock: SystemClock,
    name: String,
    generation: u64,
    catalog_generation: Cell<u64>,
    watches: RefCell<Vec<EventSink<Result<OwnerChangeEvent, Error>>>>,
}

impl NotificationSink for Server {
    fn notify(&self, notification: &Value) {
        if notification["method"] == "notifications/tools/list_changed" {
            self.invalidate();
        }
    }
}

impl Server {
    fn invalidate(&self) {
        let next = self.catalog_generation.get().saturating_add(1);
        self.catalog_generation.set(next);
        self.watches.borrow_mut().retain(|sink| {
            sink.try_send(Ok(OwnerChangeEvent {
                server: client::ServerId {
                    value: self.name.clone(),
                },
                connection_generation: self.generation,
                catalog_generation: next,
                auth_generation: self.generation,
                value: client::Change::Catalog(client::CatalogKind::Tools),
            }))
            .is_ok()
        });
    }

    fn seams(&self) -> DispatcherSeams<'_> {
        DispatcherSeams {
            clock: &self.clock,
            timer: &BlockingTimer,
        }
    }

    fn routes(&self) -> Routes<'_> {
        Routes {
            notifications: Some(self),
            ..Routes::default()
        }
    }

    async fn request(
        &self,
        limit: usize,
        cancelled: Option<&AtomicBool>,
        build: impl FnOnce(u64) -> String,
    ) -> Result<String, Error> {
        let id = self.dispatcher.reserve_request_id().map_err(|_| Error::Unavailable)?;
        let body = build(id);
        let mut options = RequestOptions::new(id, &body, limit);
        options.routes = self.routes();
        options.control.cancel_flag = cancelled;
        self.dispatcher
            .request(self.seams(), options)
            .await
            .map_err(|_| Error::Unavailable)
    }

    async fn initialize(&self) -> anyhow::Result<client::ConfiguredServer> {
        let version = LegacyStdioVersion::V20251125;
        let answer = self
            .request(DISCOVERY_BYTES, None, |id| {
                requests::build_legacy_initialize_request(
                    id,
                    version.string(),
                    version.wire(),
                    Default::default(),
                    env!("CARGO_PKG_VERSION"),
                )
            })
            .await
            .map_err(|_| anyhow::anyhow!("MCP initialization failed"))?;
        let response: Value = serde_json::from_str(&answer)?;
        ensure!(
            matches!(
                classify_legacy_initialize_response(&response, version),
                Ok(LegacyInitializeObservation::Accepted(_))
            ),
            "MCP server refused initialization"
        );
        let announced = handshake::parse_server_capabilities(&response)?;
        ensure!(
            response["result"]["capabilities"]["tools"].is_object(),
            "MCP server did not grant tools"
        );
        let info = handshake::parse_server_identity(&answer)?.map(|identity| types::ServerInfo {
            name: identity.name,
            version: identity.version,
            instructions: None,
        });
        self.dispatcher
            .send_notification(
                self.seams(),
                r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                STARTUP,
            )
            .await?;
        Ok(client::ConfiguredServer {
            id: client::ServerId {
                value: self.name.clone(),
            },
            state: client::ServerState::Ready,
            authentication: client::AuthenticationState::Ready,
            info,
            capabilities: types::Capabilities {
                tools: true,
                tools_list_changed: announced.tools_list_changed,
                resources: false,
                resource_templates: false,
                prompts: false,
                completion: false,
                elicitation_form: false,
                elicitation_url: false,
                resources_list_changed: false,
                prompts_list_changed: false,
                resources_subscribe: false,
            },
        })
    }

    async fn listen(&self, mut owner: McpBrokerOwner, identity: client::ConfiguredServer) {
        let mut catalog = Catalog::default();
        while self.dispatcher.is_running() {
            let envelope = tokio::select! {
                biased;
                frame = self.dispatcher.pump(self.seams(), self.routes()) => {
                    if frame.is_err() { break; }
                    tokio::task::yield_now().await;
                    continue;
                }
                command = owner.recv() => match command { Some(command) => command, None => break },
            };
            let (request, reply) = envelope.into_parts();
            if reply.is_closed() {
                continue;
            }
            let response = match request {
                BrokerRequest::Configured => Ok(BrokerReply::Configured(vec![identity.clone()])),
                BrokerRequest::Watch { server, filter, events }
                    if server.value == self.name
                        && filter.resource_uris.is_empty()
                        && filter.catalogs.contains(&client::CatalogKind::Tools) =>
                {
                    let mut watches = self.watches.borrow_mut();
                    watches.retain(|watch| !watch.cancellation().is_cancelled());
                    if watches.len() < MAX_WATCHES {
                        watches.push(events);
                        Ok(BrokerReply::Accepted)
                    } else {
                        Err(Error::Overflow)
                    }
                }
                BrokerRequest::Call {
                    selection,
                    arguments_json,
                    operation,
                    meta,
                    events,
                } if operation.server.as_str() == self.name => {
                    if reply.send(Ok(BrokerReply::Accepted)).is_err() {
                        continue;
                    }
                    let cancel = events.cancellation();
                    let result = self.call(&mut catalog, selection, arguments_json, meta, cancel).await;
                    if events.try_send(result).is_err() {
                        let _ = events.try_send(Err(Error::Overflow));
                    }
                    continue;
                }
                other => catalog.answer(self, other).await,
            };
            let _ = reply.send(response);
        }
        for watcher in self.watches.borrow_mut().drain(..) {
            let _ = watcher.try_send(Err(Error::Unavailable));
        }
    }

    async fn call(
        &self,
        catalog: &mut Catalog,
        selection: trogonai_harness_wasmtime_host::mcp_broker::SelectionId,
        arguments: String,
        meta: client::CallMeta,
        cancel: StreamCancellation,
    ) -> Result<OwnerOperationEvent, Error> {
        let flag = AtomicBool::new(false);
        let run = async {
            catalog.refresh(self, true, Some(&flag)).await?;
            let tool = catalog.resolve(selection)?;
            if !matches!(validate(tool, &arguments), client::Validation::Valid) {
                return Err(Error::Denied);
            }
            let arguments = serde_json::from_str::<Value>(&arguments)
                .map_err(|_| Error::Denied)?
                .to_string();
            let answer = self
                .request(CALL_BYTES, Some(&flag), |request_id| {
                    requests::build_tool_call_request(&requests::ToolCallRequest {
                        request_id,
                        original_name: &tool.original_name,
                        arguments_json: &arguments,
                        protocol: Protocol::Legacy,
                        app_version: env!("CARGO_PKG_VERSION"),
                        meta: CallMeta {
                            traceparent: meta.traceparent.as_deref(),
                            idempotency_key: meta.idempotency_key.as_deref(),
                        },
                        ..Default::default()
                    })
                })
                .await?;
            let outcome = tools::parse_call_outcome(
                &answer,
                tools::Protocol::Legacy,
                tool.output_schema_json.as_deref(),
                CALL_BYTES,
                &tools::Limits::default(),
            )
            .map_err(|_| Error::Unavailable)?;
            let tools::CallOutcome::Complete(result) = outcome else {
                return Err(Error::Unavailable);
            };
            let result = tool_result_to_wit(&result).map_err(|_| Error::Unavailable)?;
            Ok(OwnerOperationEvent::Completed(client::Response::Tool(result)))
        };
        tokio::pin!(run);
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                flag.store(true,Ordering::SeqCst);
                let _ = run.await;
                Err(Error::Cancelled)
            }
            result = &mut run => result,
        }
    }
}

fn validate(tool: &trogonai_harness_mcp::server_runtime::catalog::McpTool, arguments: &str) -> client::Validation {
    if tools::validate_arguments(arguments, &tools::Limits::default()).is_err() {
        return client::Validation::Invalid("expected a bounded argument object".into());
    }
    match schema::validate_text(&tool.input_schema_json, arguments, &schema::Limits::default()) {
        Ok(schema::Outcome::Valid) => client::Validation::Valid,
        Ok(schema::Outcome::Invalid(_)) => {
            client::Validation::Invalid("arguments do not match the selected schema".into())
        }
        _ => client::Validation::Unavailable,
    }
}
