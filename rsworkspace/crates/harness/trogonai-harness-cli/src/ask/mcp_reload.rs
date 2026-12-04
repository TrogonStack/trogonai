//! Independent transport ownership during native configuration reloads.

mod constants;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak, mpsc};
use std::thread::JoinHandle;

use trogonai_harness_host::{CancelToken, Clock, Environment, HttpTransport, ProcessAttach, Timer, Tracer};
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;
use trogonai_harness_mcp::server_runtime::catalog::ServerState;
use trogonai_harness_mcp::server_runtime::runtime::{McpTransportRuntime as McpRuntime, RuntimeIdentity};
use trogonai_harness_mcp::server_runtime::server::McpServer;

use super::mcp_bridge::{LiveMcpConnect, prepare_live_mcp_runtime};
use super::mcp_seams::{AskMcpSeams, McpLeases, TransportCleanup};
use constants::RETIREMENT_CHANNEL_CAPACITY;

/// The seams a reload worker connects a replacement MCP server with.
#[derive(Clone)]
pub struct ReloadHost {
    /// Starts a child process for stdio servers.
    pub attach: Arc<dyn ProcessAttach>,
    /// Renews the credentials a remote server is reached under.
    pub authorizer: Authorizer,
    /// Where those credentials are kept between connections.
    pub credentials: CredentialStore,
    /// How long a connection may wait on a credential.
    pub credential_budget: std::time::Duration,
    /// What a catalog may be made of.
    pub limits: Limits,
    /// The version trogonai names itself by in every handshake.
    pub app_version: String,
    /// HTTP transport for connects and disconnects.
    pub http: Arc<dyn HttpTransport>,
    /// Clock the connects share.
    pub clock: Arc<dyn Clock>,
    /// Timer the connects share.
    pub timer: Arc<dyn Timer>,
    /// Environment a stdio server is started with.
    pub environment: Arc<dyn Environment>,
    /// Traces reload connects.
    pub tracer: Arc<Tracer>,
    /// Stops reload workers.
    pub cancel: CancelToken,
    /// The host a connect runs over.
    pub host: trogonai_harness_host::Host,
    /// Asks the UI to draw a frame once a worker finishes.
    pub wake_ui: Arc<dyn Fn() + Send + Sync>,
}

struct Outcome {
    server: Option<McpServer>,
    failed: bool,
}

enum DeliveryState {
    Pending(Option<mpsc::SyncSender<Option<McpServer>>>),
    Ready(Box<Outcome>),
    Consumed,
}

struct Delivery {
    state: Mutex<DeliveryState>,
    cleanup: Option<TransportCleanup>,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        if let DeliveryState::Ready(outcome) = self.state.get_mut().unwrap_or_else(std::sync::PoisonError::into_inner)
            && let Some(server) = outcome.server.take()
            && let Some(cleanup) = &self.cleanup
        {
            cleanup.close(server);
        }
    }
}

impl Delivery {
    #[cfg(test)]
    pub fn new() -> Self {
        Self {
            state: Mutex::new(DeliveryState::Pending(None)),
            cleanup: None,
        }
    }

    fn for_host(host: &ReloadHost) -> Self {
        Self {
            state: Mutex::new(DeliveryState::Pending(None)),
            cleanup: Some(TransportCleanup::new(
                Arc::clone(&host.http),
                Arc::clone(&host.clock),
                Arc::clone(&host.timer),
            )),
        }
    }

    fn redirect(&self) -> Result<mpsc::Receiver<Option<McpServer>>, String> {
        let (send, receive) = mpsc::sync_channel(RETIREMENT_CHANNEL_CAPACITY);
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match &mut *state {
            DeliveryState::Pending(slot) => {
                if slot.is_some() {
                    return Err("MCP transport retirement already has an owner".to_owned());
                }
                *slot = Some(send);
            }
            DeliveryState::Ready(outcome) => {
                let _ = send.send(outcome.server.take());
            }
            DeliveryState::Consumed => {
                let _ = send.send(None);
            }
        }
        Ok(receive)
    }

    fn complete(&self, mut outcome: Outcome) -> Option<McpServer> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let orphan = match &mut *state {
            DeliveryState::Pending(Some(send)) => send.send(outcome.server.take()).err().and_then(|error| error.0),
            DeliveryState::Pending(None) => None,
            DeliveryState::Ready(_) | DeliveryState::Consumed => {
                unreachable!("one worker completes each delivery")
            }
        };
        *state = DeliveryState::Ready(Box::new(outcome));
        orphan
    }

    pub fn take(&self) -> Option<Outcome> {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !matches!(*state, DeliveryState::Ready(_)) {
            return None;
        }
        match std::mem::replace(&mut *state, DeliveryState::Consumed) {
            DeliveryState::Ready(outcome) => Some(*outcome),
            _ => unreachable!("the ready state was checked"),
        }
    }
}

struct ReloadInputs {
    previous: Option<mpsc::Receiver<Option<McpServer>>>,
    replacement: Option<McpServer>,
    identity: RuntimeIdentity,
}

struct RetryJob {
    inputs: Arc<Mutex<Option<ReloadInputs>>>,
    host: ReloadHost,
}

struct Job {
    authority: Option<u64>,
    delivery: Arc<Delivery>,
    join: Option<JoinHandle<()>>,
    cancel: CancelToken,
    retry: Option<RetryJob>,
}

impl Drop for Job {
    fn drop(&mut self) {
        if let Some(retry) = self.retry.take()
            && let Some(mut inputs) = retry
                .inputs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take()
            && let Some(previous) = inputs.previous.take()
            && let Ok(Some(server)) = previous.try_recv()
        {
            futures_executor::block_on(close_server(server, &retry.host));
        }
    }
}

async fn close_server(mut server: McpServer, host: &ReloadHost) {
    server.mark_retiring();
    server
        .disconnect_immediate(trogonai_harness_mcp::streamable_http::PostSeams {
            http: host.http.as_ref(),
            clock: host.clock.as_ref(),
            timer: host.timer.as_ref(),
        })
        .await;
}

fn spawn_job(
    previous: Option<mpsc::Receiver<Option<McpServer>>>,
    replacement: Option<McpServer>,
    identity: RuntimeIdentity,
    host: ReloadHost,
) -> Result<Job, String> {
    spawn_job_using(previous, replacement, identity, host, |work| {
        std::thread::Builder::new()
            .name("trogonai-mcp-reload".to_owned())
            .spawn(work)
    })
}

fn spawn_job_using(
    previous: Option<mpsc::Receiver<Option<McpServer>>>,
    replacement: Option<McpServer>,
    identity: RuntimeIdentity,
    host: ReloadHost,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>,
) -> Result<Job, String> {
    let delivery = Arc::new(Delivery::for_host(&host));
    let inputs = Arc::new(Mutex::new(Some(ReloadInputs {
        previous,
        replacement,
        identity,
    })));
    Ok(start_job(inputs, host, delivery, spawn))
}

fn start_job(
    inputs: Arc<Mutex<Option<ReloadInputs>>>,
    host: ReloadHost,
    delivery: Arc<Delivery>,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<JoinHandle<()>>,
) -> Job {
    let authority = inputs
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .and_then(|inputs| inputs.replacement.as_ref())
        .map(|server| server.authority.id());
    let cancel = host.cancel.clone();
    let completed = Arc::clone(&delivery);
    let worker_inputs = Arc::clone(&inputs);
    let worker_host = host.clone();
    let join = spawn(Box::new(move || {
        let host = worker_host;
        let ReloadInputs {
            previous,
            replacement,
            identity,
        } = worker_inputs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the started worker owns its inputs");
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            futures_executor::block_on(async {
                if let Some(previous) = previous {
                    match previous.recv() {
                        Ok(Some(server)) => close_server(server, &host).await,
                        Ok(None) => {}
                        Err(_) => {
                            return Outcome {
                                server: replacement,
                                failed: true,
                            };
                        }
                    }
                }
                let Some(server) = replacement else {
                    return Outcome {
                        server: None,
                        failed: false,
                    };
                };
                if server.authority.retiring().load(std::sync::atomic::Ordering::Acquire) {
                    return Outcome {
                        server: Some(server),
                        failed: false,
                    };
                }
                let mut runtime = identity.with_transport(server);
                let leases = Arc::new(McpLeases::default());
                let seams = AskMcpSeams {
                    leases,
                    attach: Arc::clone(&host.attach),
                    authorizer: host.authorizer.clone(),
                    credentials: host
                        .credentials
                        .clone()
                        .with_publication(runtime.credential_publication()),
                    credential_budget: host.credential_budget,
                    limits: host.limits,
                    app_version: host.app_version.clone(),
                    http: Arc::clone(&host.http),
                    clock: Arc::clone(&host.clock),
                    timer: Arc::clone(&host.timer),
                };
                let failed = prepare_live_mcp_runtime(
                    &mut runtime,
                    LiveMcpConnect {
                        seams: &seams,
                        cancel: &host.cancel,
                        environment: host.environment.as_ref(),
                        host: &host.host,
                        clock: host.clock.as_ref(),
                        timer: host.timer.as_ref(),
                        tracer: host.tracer.as_ref(),
                        app_version: &host.app_version,
                    },
                )
                .await
                .is_err();
                Outcome {
                    server: runtime.servers.pop(),
                    failed,
                }
            })
        }))
        .unwrap_or(Outcome {
            server: None,
            failed: true,
        });
        if let Some(orphan) = completed.complete(outcome) {
            futures_executor::block_on(close_server(orphan, &host));
        }
        (host.wake_ui)();
    }));
    let (join, retry) = match join {
        Ok(join) => (Some(join), None),
        Err(_) => {
            let mut guard = inputs.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.as_ref().is_some_and(|inputs| inputs.previous.is_some()) {
                drop(guard);
                (None, Some(RetryJob { inputs, host }))
            } else {
                let pending = guard.take().expect("a refused worker retains its inputs");
                drop(guard);
                if let Some(server) = delivery.complete(Outcome {
                    server: pending.replacement,
                    failed: true,
                }) {
                    futures_executor::block_on(close_server(server, &host));
                }
                (None, None)
            }
        }
    };
    Job {
        authority,
        delivery,
        join,
        cancel,
        retry,
    }
}

struct OwnerReload {
    owner: Weak<Mutex<Option<McpRuntime>>>,
    jobs: Vec<Job>,
    last: HashMap<u64, Arc<Delivery>>,
    pending: Option<Option<McpRuntime>>,
    active: bool,
    report: bool,
    remove_runtime: bool,
    host: ReloadHost,
}

/// How one finished reload turned out.
pub struct ReloadCompletion {
    /// Generation of the runtime left in the cell, or `None` when there is none.
    pub generation: Option<u64>,
    /// Whether a required server failed.
    pub failed: bool,
    /// Whether the completion should be reported to the person.
    pub report: bool,
}

/// Reconnects changed MCP servers on worker threads while the previous runtime stays published.
#[derive(Default)]
pub struct ReloadCoordinator {
    owners: Vec<OwnerReload>,
}

impl ReloadCoordinator {
    fn owner_index(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> Option<usize> {
        self.owners.iter().position(|state| {
            state
                .owner
                .upgrade()
                .is_some_and(|current| Arc::ptr_eq(&current, owner))
        })
    }

    /// Whether a reload is still running for `owner`.
    pub fn pending(&self, owner: &Arc<Mutex<Option<McpRuntime>>>) -> bool {
        self.owner_index(owner).is_some_and(|index| self.owners[index].active)
    }

    /// Sets whether `owner`'s running reload is reported when it completes.
    pub fn report(&mut self, owner: &Arc<Mutex<Option<McpRuntime>>>, report: bool) {
        if let Some(index) = self.owner_index(owner) {
            self.owners[index].report = report;
        }
    }

    /// Starts reloading `owner` toward `candidate`, or toward no runtime when it is `None`.
    pub fn begin(&mut self, owner: &Arc<Mutex<Option<McpRuntime>>>, candidate: Option<McpRuntime>, host: ReloadHost) {
        let index = self.owner_index(owner).unwrap_or_else(|| {
            self.owners.push(OwnerReload {
                owner: Arc::downgrade(owner),
                jobs: Vec::new(),
                last: HashMap::new(),
                pending: None,
                active: false,
                report: true,
                remove_runtime: false,
                host: host.clone(),
            });
            self.owners.len() - 1
        });
        let state = &mut self.owners[index];
        state.remove_runtime = candidate.is_none();
        state.pending = Some(candidate);
        state.active = true;
        state.report = true;
        state.host = host;
    }

    /// Cancels `owner`'s reload workers and waits for them until `deadline`.
    pub fn shutdown(&mut self, owner: &Arc<Mutex<Option<McpRuntime>>>, deadline: std::time::Instant) {
        let Some(index) = self.owner_index(owner) else {
            return;
        };
        let mut state = self.owners.remove(index);
        for job in &state.jobs {
            job.cancel.cancel();
        }
        while state
            .jobs
            .iter()
            .any(|job| job.join.as_ref().is_some_and(|join| !join.is_finished()))
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        for job in &mut state.jobs {
            if job.join.as_ref().is_some_and(JoinHandle::is_finished) {
                let _ = job.join.take().expect("the completed worker retains its handle").join();
            }
        }
    }

    /// Advances `owner`'s reload, returning its completion once every worker has finished.
    pub fn poll(
        &mut self,
        owner: &Arc<Mutex<Option<McpRuntime>>>,
        seams: &AskMcpSeams,
    ) -> Result<Option<ReloadCompletion>, String> {
        let Some(index) = self.owner_index(owner) else {
            return Ok(None);
        };
        let state = &mut self.owners[index];
        if !state.active {
            if !seams.has_retired_servers() {
                return Ok(None);
            }
            state.active = true;
            state.report = false;
        }
        let mut current = owner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if current.is_none() && seams.has_whole_lease(owner) {
            return Ok(None);
        }
        let mut remaining = Vec::new();
        for mut job in std::mem::take(&mut state.jobs) {
            if let Some(retry) = job.retry.take() {
                job = start_job(retry.inputs, retry.host, Arc::clone(&job.delivery), |work| {
                    std::thread::Builder::new()
                        .name("trogonai-mcp-reload".to_owned())
                        .spawn(work)
                });
            }
            let Some(mut outcome) = job.delivery.take() else {
                remaining.push(job);
                continue;
            };
            if let Some(authority) = job.authority {
                state.last.remove(&authority);
            }
            let slot = current.as_mut().and_then(|runtime| {
                runtime
                    .servers
                    .iter_mut()
                    .find(|slot| Some(slot.authority.id()) == job.authority && slot.connecting)
            });
            match (slot, outcome.server.take()) {
                (Some(slot), Some(mut server)) => {
                    server.connecting = false;
                    if outcome.failed && server.state != ServerState::Failed {
                        server.fail("MCP startup worker could not finish");
                    }
                    *slot = server;
                }
                (Some(slot), None) if outcome.failed => {
                    slot.connecting = false;
                    slot.fail("MCP startup worker stopped before publication");
                    slot.authority.retire();
                }
                (_, Some(server)) => {
                    let receiver = immediate_previous(Some(server));
                    let close = spawn_job(
                        Some(receiver),
                        None,
                        current.as_ref().map(McpRuntime::identity).unwrap_or_else(|| {
                            McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default()).identity()
                        }),
                        state.host.clone(),
                    )?;
                    remaining.push(close);
                }
                _ => {}
            }
            if job.join.as_ref().is_some_and(JoinHandle::is_finished) {
                let _ = job
                    .join
                    .take()
                    .expect("the finished worker still has its handle")
                    .join();
            }
        }
        state.jobs = remaining;
        if state.pending.is_some() {
            if current.is_none() && seams.has_whole_lease(owner) {
                return Ok(None);
            }
            let candidate = state.pending.take().expect("pending was checked");
            if current.is_none() && candidate.is_some() {
                *current = Some(McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities {
                    form: true,
                    url: true,
                }));
            }
            if let Some(runtime) = current.as_mut() {
                let elicitation = candidate
                    .as_ref()
                    .map(McpRuntime::elicitation)
                    .unwrap_or(trogonai_harness_mcp::elicitation::Capabilities { form: true, url: true });
                let (configs, diagnostics) = candidate
                    .map(|candidate| {
                        (
                            candidate.servers.into_iter().map(|server| server.config).collect(),
                            candidate.workspace_diagnostics,
                        )
                    })
                    .unwrap_or_default();
                let update = runtime
                    .reconcile_configuration(configs, diagnostics, elicitation)
                    .ok_or_else(|| "MCP runtime is retiring".to_owned())?;
                let identity = runtime.identity();
                let mut retired: HashMap<_, _> = update
                    .retired
                    .into_iter()
                    .map(|server| (server.config.name.clone(), server))
                    .collect();
                let mut replacements: HashMap<_, _> = update
                    .starting
                    .into_iter()
                    .map(|server| (server.config.name.clone(), server))
                    .collect();
                let mut names: Vec<_> = retired.keys().chain(replacements.keys()).cloned().collect();
                names.sort();
                names.dedup();
                for name in names {
                    if !replacements.contains_key(&name)
                        && retired.get(&name).is_some_and(|server| {
                            !server.leased
                                && !server.connecting
                                && matches!(
                                    server.connection.transport,
                                    trogonai_harness_mcp::server_runtime::server::ServerTransport::Detached
                                )
                        })
                    {
                        retired.remove(&name);
                        continue;
                    }
                    let previous = if let Some(server) = retired.remove(&name) {
                        if server.leased {
                            Some(seams.redirect_server_retirement(server.authority.id()))
                        } else if server.connecting {
                            if seams.has_authority_lease(server.authority.id()) {
                                Some(seams.redirect_server_retirement(server.authority.id()))
                            } else if let Some(delivery) = state.last.remove(&server.authority.id()) {
                                Some(delivery.redirect()?)
                            } else {
                                Some(immediate_previous(Some(server)))
                            }
                        } else {
                            Some(immediate_previous(Some(server)))
                        }
                    } else {
                        None
                    };
                    let job = spawn_job(
                        previous,
                        replacements.remove(&name),
                        identity.clone(),
                        state.host.clone(),
                    )?;
                    if let Some(authority) = job.authority {
                        state.last.insert(authority, Arc::clone(&job.delivery));
                    }
                    state.jobs.push(job);
                }
            }
        }
        for server in seams.take_retired_servers() {
            if let Some(server) = seams.deliver_retired_server(server) {
                let identity = current.as_ref().map(McpRuntime::identity).unwrap_or_else(|| {
                    McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default()).identity()
                });
                let job = spawn_job(
                    Some(immediate_previous(Some(server))),
                    None,
                    identity,
                    state.host.clone(),
                )?;
                state.jobs.push(job);
            }
        }
        if !state.jobs.is_empty() {
            return Ok(None);
        }
        let failed = current.as_ref().is_some_and(|runtime| {
            runtime
                .servers
                .iter()
                .any(|server| server.config.required && server.state == ServerState::Failed)
        });
        if state.remove_runtime
            && current.as_ref().is_some_and(|runtime| runtime.servers.is_empty())
            && let Some(runtime) = current.take()
        {
            runtime.signal_retirement();
        }
        let generation = current.as_ref().map(|runtime| runtime.generation().get());
        state.active = false;
        Ok(Some(ReloadCompletion {
            generation,
            failed,
            report: state.report,
        }))
    }
}

fn immediate_previous(server: Option<McpServer>) -> mpsc::Receiver<Option<McpServer>> {
    let (send, receive) = mpsc::sync_channel(RETIREMENT_CHANNEL_CAPACITY);
    let _ = send.send(server);
    receive
}

#[cfg(test)]
mod tests;
