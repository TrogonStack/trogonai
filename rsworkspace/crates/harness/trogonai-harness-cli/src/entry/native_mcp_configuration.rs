//! Native profile and workspace authority loaded from the same saved choices.

mod constants;

use std::sync::Arc;

use trogonai_harness_config::settings_store::{Store, StoreHost};
use trogonai_harness_mcp::config_runtime::{ChoiceLoadInput, load_transport_runtime as load_runtime};
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::server_runtime::runtime::McpTransportRuntime as McpRuntime;

use super::{LoadMcpRuntimeError, LoadMcpRuntimeFn, Machine, ProfileSeams};
use constants::READ_RESULT_CHANNEL_CAPACITY;

/// Builds the loader that reads MCP server configuration from the profile and workspace.
pub fn loader(machine: &Machine, profile: &ProfileSeams) -> LoadMcpRuntimeFn {
    let files = Arc::clone(&machine.files);
    let environment = Arc::clone(&machine.environment);
    let workspace = machine.working_directory.clone();
    let selected = profile.selected_profile().clone();
    let handle = Arc::clone(&profile.handle);
    let store_host = StoreHost::new(
        Arc::clone(&machine.clock),
        Arc::clone(&machine.timer),
        Arc::clone(&machine.entropy),
    );
    Arc::new(move |capabilities: Capabilities| {
        let files = Arc::clone(&files);
        let environment = Arc::clone(&environment);
        let workspace = workspace.clone();
        let selected = selected.clone();
        let handle = Arc::clone(&handle);
        let store_host = store_host.clone();
        let configured = std::thread::spawn(move || {
            futures_executor::block_on(async {
                let choices = match Store::from_profile(
                    handle.as_ref(),
                    &selected,
                    trogonai_harness_config::OpenMode::ReadOnly,
                    store_host,
                )
                .await
                {
                    Ok(store) => {
                        trogonai_harness_config::project_mcp::load_project_mcp_choices_from_store(&store, &workspace)
                            .await
                            .ok()
                    }
                    Err(_) => None,
                };
                let mut diagnostics = choices
                    .as_ref()
                    .map(|loaded| loaded.diagnostics.clone())
                    .unwrap_or_default();
                let choices = choices.map_or(ChoiceLoadInput::Unavailable, |loaded| {
                    ChoiceLoadInput::Loaded(trogonai_harness_mcp::project_config::ProjectMcpChoiceLoad {
                        choices: loaded.choices,
                        diagnostics: Vec::new(),
                    })
                });
                let profile_path = selected.mcp_config();
                let runtime = load_runtime(
                    files.as_ref(),
                    environment.as_ref(),
                    Some(&profile_path),
                    &workspace,
                    choices,
                    capabilities,
                )
                .await
                .map_err(|error| LoadMcpRuntimeError {
                    message: error.to_string(),
                })?;
                let runtime = runtime.or_else(|| (!diagnostics.is_empty()).then(|| McpRuntime::new(capabilities)));
                Ok::<_, LoadMcpRuntimeError>(runtime.map(|runtime| {
                    diagnostics.extend(runtime.workspace_diagnostics);
                    let configs = runtime
                        .servers
                        .into_iter()
                        .map(|server| server.config)
                        .collect::<Vec<_>>();
                    (configs, diagnostics)
                }))
            })
        })
        .join()
        .map_err(|_| LoadMcpRuntimeError {
            message: "MCP configuration loader panicked".to_owned(),
        })??;
        let Some((configs, diagnostics)) = configured else {
            return Ok(None);
        };
        let mut runtime = McpRuntime::new(capabilities);
        runtime.servers = trogonai_harness_mcp::server_runtime::roster::servers_from_configs(configs)
            .map_err(|error| LoadMcpRuntimeError {
                message: error.to_string(),
            })?
            .unwrap_or_default();
        runtime.workspace_diagnostics = diagnostics;
        Ok(Some(runtime))
    })
}

type Configuration = (
    Vec<trogonai_harness_mcp::contract::ServerConfig>,
    Vec<trogonai_harness_mcp::project_config::WorkspaceDiagnostic>,
);

struct ReadTask {
    receive: std::sync::mpsc::Receiver<Result<Option<Configuration>, LoadMcpRuntimeError>>,
    join: std::thread::JoinHandle<()>,
}

/// A read task carries no runtime authority until the UI publishes its result.
#[derive(Default)]
pub struct OnUse {
    task: Option<ReadTask>,
    next: Option<LoadMcpRuntimeFn>,
    discard: bool,
    /// The prompt turn a configuration read was last requested for.
    pub prompt: Option<trogonai_harness_types::TurnId>,
    /// `/mcp` commands waiting for the configuration read to finish.
    pub commands: std::collections::VecDeque<String>,
    last_failure: Option<String>,
    /// A just-added HTTP server and its authority, held until it can be checked for sign-in.
    pub added: Option<(
        trogonai_harness_mcp::command_provider::AddedHttpServer,
        trogonai_harness_mcp::server_runtime::server::ServerAuthority,
    )>,
}

impl OnUse {
    /// Starts a configuration read on a background thread, or queues `load` if one is running.
    pub fn request(&mut self, load: LoadMcpRuntimeFn) {
        if self.task.is_some() {
            self.next = Some(load);
            return;
        }
        let (send, receive) = std::sync::mpsc::sync_channel(READ_RESULT_CHANNEL_CAPACITY);
        let join = std::thread::spawn(move || {
            let result = load(super::INTERACTIVE_ELICITATION).map(|runtime| {
                runtime.map(|runtime| {
                    (
                        runtime.servers.into_iter().map(|server| server.config).collect(),
                        runtime.workspace_diagnostics,
                    )
                })
            });
            let _ = send.send(result);
        });
        self.task = Some(ReadTask { receive, join });
    }

    /// Whether a configuration read is still in flight.
    pub fn pending(&self) -> bool {
        self.task.is_some()
    }

    /// Discards the result of the read in flight and drops any queued one.
    pub fn invalidate(&mut self) {
        self.discard = self.task.is_some();
        self.next = None;
    }

    /// The finished read's runtime, or `None` while it runs or when its result was discarded.
    pub fn take(&mut self) -> Option<Result<Option<McpRuntime>, String>> {
        if !self.task.as_ref()?.join.is_finished() {
            return None;
        }
        let task = self.task.take().expect("the completed task still owns its result");
        let result = match task.receive.try_recv() {
            Ok(result) => result.map_err(|error| error.to_string()).and_then(|configured| {
                configured
                    .map(|(configs, diagnostics)| {
                        if diagnostics.iter().any(|diagnostic| {
                            diagnostic.server_name.is_none()
                                && matches!(diagnostic.cause,
                        trogonai_harness_mcp::project_config::WorkspaceDiagnosticCause::InvalidJson
                        | trogonai_harness_mcp::project_config::WorkspaceDiagnosticCause::RootMustBeObject
                        | trogonai_harness_mcp::project_config::WorkspaceDiagnosticCause::ServersMustBeObject
                        | trogonai_harness_mcp::project_config::WorkspaceDiagnosticCause::InvalidEntry)
                        }) {
                            return Err("workspace MCP configuration is invalid".to_owned());
                        }
                        let mut runtime = McpRuntime::new(super::INTERACTIVE_ELICITATION);
                        runtime.servers = trogonai_harness_mcp::server_runtime::roster::servers_from_configs(configs)
                            .map_err(|error| error.to_string())?
                            .unwrap_or_default();
                        runtime.workspace_diagnostics = diagnostics;
                        Ok(runtime)
                    })
                    .transpose()
            }),
            Err(_) => Err("MCP configuration reader stopped".to_owned()),
        };
        let _ = task.join.join();
        let next = self.next.take();
        let discard = std::mem::take(&mut self.discard) || next.is_some();
        if let Some(load) = next {
            self.request(load);
        }
        if discard { None } else { Some(result) }
    }

    /// Records `failure` and returns whether it differs from the last one, so a repeat is reported once.
    pub fn report_failure(&mut self, failure: &str) -> bool {
        if self.last_failure.as_deref() == Some(failure) {
            return false;
        }
        self.last_failure = Some(failure.to_owned());
        true
    }

    /// Clears the last recorded failure after a successful read.
    pub fn succeeded(&mut self) {
        self.last_failure = None;
    }
}
