use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, OfflineTransport, ScriptedChild,
};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::{
    Attached, Clock, Command, HttpTransport, NoEnvironment, PrivateDirHandle, ProcessError, SecretStore, Timer, Tracer,
};

use super::*;
use crate::authorization::Authorizer;
use crate::credential_store::CredentialStore;
use crate::runtime::CallOptions;
use crate::server_runtime::catalog::{McpServerConfig, McpTool, ToolCallSnapshot};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::legacy_url_registry::Waiters;
use crate::server_runtime::published_tools::{NoReservedToolNames, allocate_tool_name};
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::server_runtime::tool_send::{StdioToolCall, call_stdio_tool_once};
use crate::stdio_dispatcher::DispatcherSeams;
use crate::tool_subscription::{FinishReason, ReaderFinish};
use trogonai_harness_host::cancel::CancelToken;

const DESCRIBED_MODERN: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;

const DESCRIBED_MODERN_WATCHING: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"docs server","version":"9.1"}}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const TOOL_CALL_ANSWER: &str = r#"{"jsonrpc":"2.0","id":3,"result":{"content":[{"type":"text","text":"the file"}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A host that starts a fresh child for every attempt.
struct Runs {
    scripts: Mutex<VecDeque<ScriptedChild>>,
}

impl Runs {
    fn answering(frames: &[&[&str]]) -> Self {
        let scripts = frames
            .iter()
            .map(|run| {
                let mut child = ScriptedChild::new();
                for frame in *run {
                    child = child.saying(format!("{frame}\n"));
                }
                child
            })
            .collect();
        Self {
            scripts: Mutex::new(scripts),
        }
    }

    fn unused(&self) -> usize {
        self.scripts.lock().expect("no test holds this twice").len()
    }
}

#[async_trait::async_trait]
impl ProcessAttach for Runs {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        let child = self
            .scripts
            .lock()
            .expect("no test holds this twice")
            .pop_front()
            .unwrap_or_default();
        child.attach(command).await
    }
}

/// A host that will not start anything, and counts how often it was asked.
struct NeverStarts {
    asked: Mutex<usize>,
}

impl NeverStarts {
    fn new() -> Self {
        Self { asked: Mutex::new(0) }
    }

    fn asked(&self) -> usize {
        *self.asked.lock().expect("no test holds this twice")
    }
}

#[async_trait::async_trait]
impl ProcessAttach for NeverStarts {
    async fn attach(&self, _command: Command) -> Result<Attached, ProcessError> {
        *self.asked.lock().expect("no test holds this twice") += 1;
        Err(ProcessError::NotFound("server".to_owned()))
    }
}

struct Harness {
    http: Arc<dyn HttpTransport>,
    timer: FixedTimer,
    authorizer: Authorizer,
    store: CredentialStore,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
    diagnostic: BareProtocolDiagnostic,
}

impl Harness {
    fn offline() -> Self {
        let http = Arc::new(OfflineTransport) as Arc<dyn HttpTransport>;
        let clock = FixedClock::new();
        let home = MemoryPrivateDir::new();
        Self {
            authorizer: Authorizer::new(
                Arc::clone(&http),
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
                Arc::new(FixedEntropy::repeating([7])),
            ),
            store: CredentialStore::new(
                PrivateStore::new(home as Arc<dyn PrivateDirHandle>),
                Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
            ),
            http,
            timer: FixedTimer::on(clock),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
            diagnostic: BareProtocolDiagnostic,
        }
    }

    fn lifecycle(&self) -> CredentialLifecycle<'_> {
        CredentialLifecycle {
            authorizer: &self.authorizer,
            store: &self.store,
            waiters: &self.waiters,
            cancel: &self.cancel,
            budget: Duration::from_secs(5),
        }
    }

    fn run<'call>(
        &'call self,
        lifecycle: &'call CredentialLifecycle<'call>,
        attach: &'call dyn ProcessAttach,
    ) -> DiscoveryRun<'call, 'call> {
        DiscoveryRun {
            attach,
            seams: PostSeams {
                http: self.http.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            lifecycle,
            access: Access::Unrestricted,
            runtime_generation: 0,
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            reserved: &self.reserved,
            diagnostic: &self.diagnostic,
            reader: &NeverFinished,
            tracer: &self.tracer,
        }
    }
}

fn child_server(name: &str, required: bool, enabled: bool) -> McpServer {
    McpServer::configured(McpServerConfig {
        name: name.to_owned(),
        transport: McpTransport::Stdio,
        command: Some("server".to_owned()),
        required,
        enabled,
        ..McpServerConfig::default()
    })
}

fn seeded_tool(prefixed_name: String) -> McpTool {
    McpTool {
        server_name: "notes".to_owned(),
        original_name: "read".to_owned(),
        prefixed_name,
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: String::new(),
        server_instructions: None,
    }
}

#[test]
fn a_disabled_server_is_left_alone() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, false));

    let subscriptions = block_on(runtime.connect_all(harness.run(&lifecycle, &host)));

    assert_eq!(subscriptions.len(), 1);
    assert!(subscriptions[0].is_none());
    assert_eq!(runtime.servers[0].state, ServerState::Disabled);
    assert_eq!(host.asked(), 0);
    assert_eq!(runtime.discovery, DiscoveryState::Complete);
}

#[test]
fn an_optional_server_waits_while_the_required_one_connects() {
    let host = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", true, true));
    runtime.servers.push(child_server("notes", false, true));

    block_on(runtime.connect_required_for_ask(harness.run(&lifecycle, &host)));

    assert_eq!(runtime.servers[0].state, ServerState::Ready);
    assert_eq!(runtime.servers[1].state, ServerState::Disconnected);
    assert_eq!(host.unused(), 0);
}

#[test]
fn the_servers_left_dormant_come_up_once() {
    let host = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG], &[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", true, true));
    runtime.servers.push(child_server("notes", false, true));

    block_on(runtime.connect_required_for_ask(harness.run(&lifecycle, &host)));
    let first = block_on(runtime.connect_deferred_for_ask(harness.run(&lifecycle, &host)))
        .expect("the runtime is not retiring");
    let second = block_on(runtime.connect_deferred_for_ask(harness.run(&lifecycle, &host)))
        .expect("the runtime is not retiring");

    assert!(matches!(first, DeferredPass::Ran(_)));
    assert!(matches!(second, DeferredPass::AlreadyDone));
    assert_eq!(runtime.servers[1].state, ServerState::Ready);
    assert_eq!(host.unused(), 0);
}

#[test]
fn a_pass_that_is_already_under_way_is_not_started_again() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));
    runtime.deferred_discovery = DiscoveryState::Loading;

    let pass = block_on(runtime.connect_deferred_for_ask(harness.run(&lifecycle, &host)))
        .expect("the runtime is not retiring");

    assert!(matches!(pass, DeferredPass::UnderWay));
    assert_eq!(host.asked(), 0);
}

#[test]
fn a_runtime_on_its_way_out_brings_nothing_up() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));
    runtime.retiring().store(true, Ordering::SeqCst);

    let halted = block_on(runtime.connect_deferred_for_ask(harness.run(&lifecycle, &host)))
        .expect_err("a retiring runtime takes no more work");

    assert_eq!(halted, DeferredHaltedError::RuntimeRetired);
    assert_eq!(host.asked(), 0);
}

#[test]
fn a_child_that_will_not_start_is_restarted_and_then_left_failed() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));

    block_on(runtime.connect_all(harness.run(&lifecycle, &host)));

    let server = &runtime.servers[0];
    assert_eq!(server.state, ServerState::Failed);
    assert!(server.connection.last_error.is_some());
    assert_eq!(server.restart_attempts, server.config.restart_limit);
    assert_eq!(host.asked(), usize::from(server.config.restart_limit) + 1);
}

#[test]
fn a_child_that_will_not_start_is_not_started_again_before_its_backoff_is_over() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));
    let before = harness.timer.clock().elapsed();

    block_on(runtime.connect_all(harness.run(&lifecycle, &host)));

    assert!(harness.timer.clock().elapsed() - before >= Duration::from_secs(1));
}

#[test]
fn a_child_given_no_time_at_all_is_not_retried_after_the_budget_is_spent() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));

    block_on(runtime.run_discovery(harness.run(&lifecycle, &host), Some(0)));

    let server = &runtime.servers[0];
    assert_eq!(
        server.restart_attempts, 0,
        "a budget already spent on the first attempt is not spent again on a retry"
    );
    assert_eq!(host.asked(), 0, "the child was never even started");
    assert!(server.connection.last_error.is_some());
}

#[test]
fn a_second_ladder_exit_does_not_overwrite_the_first_one_explained() {
    let host = Runs::answering(&[&["first attempt banner"], &["second attempt banner"]]);
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));

    block_on(runtime.connect_all(harness.run(&lifecycle, &host)));

    let server = &runtime.servers[0];
    assert_eq!(
        server.restart_attempts, 1,
        "a restart was spent reaching the second, unkept attempt"
    );
    let message = server
        .connection
        .last_error
        .as_deref()
        .expect("the ladder's exit leaves a reason behind");
    assert!(
        message.contains("first attempt banner"),
        "the first attempt's explanation is what is kept: {message}"
    );
    assert!(
        !message.contains("second attempt banner"),
        "a later, less specific exit does not overwrite it: {message}"
    );
}

#[test]
fn a_pass_that_was_given_up_on_stops_where_it_is() {
    let host = NeverStarts::new();
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", false, true));
    let cancel = AtomicBool::new(true);

    let subscriptions = block_on(runtime.connect_all_cancellable(harness.run(&lifecycle, &host), &cancel));

    assert_eq!(subscriptions.len(), 1);
    assert!(subscriptions[0].is_none());
    assert_eq!(runtime.servers[0].state, ServerState::Disconnected);
    assert_eq!(host.asked(), 0);
}

#[test]
fn a_name_a_dormant_server_holds_is_not_taken_from_it() {
    let held = allocate_tool_name(
        "docs",
        "read",
        &NoReservedToolNames,
        &mut HashSet::new(),
        &mut HashMap::new(),
    );
    let host = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", true, true));
    let mut dormant = child_server("notes", false, true);
    dormant.connection.tool_catalog.tools.push(seeded_tool(held.clone()));
    runtime.servers.push(dormant);

    block_on(runtime.connect_required_for_ask(harness.run(&lifecycle, &host)));

    let published = &runtime.servers[0].connection.tool_catalog.tools;
    assert_eq!(published.len(), 1);
    assert_ne!(published[0].prefixed_name, held);
}

#[test]
fn where_a_pass_has_got_to_is_reported() {
    let mut runtime = McpRuntime::new(Capabilities::default());
    assert_eq!(runtime.check_discovery(None), Ok(DiscoveryWait::Finished));

    runtime.discovery = DiscoveryState::Loading;
    assert_eq!(runtime.check_discovery(None), Ok(DiscoveryWait::StillRunning));

    let cancel = AtomicBool::new(true);
    assert_eq!(
        runtime.check_discovery(Some(&cancel)),
        Err(DiscoveryHaltedError::Cancelled)
    );

    runtime.retiring().store(true, Ordering::SeqCst);
    assert_eq!(
        runtime.check_discovery(None),
        Err(DiscoveryHaltedError::RuntimeUnavailable)
    );
}

/// Builds the call the tool call and cancellation stages send, differing
/// only in whether a cancel flag is already tripped.
fn docs_call<'call>(
    snapshot: &'call ToolCallSnapshot,
    seams: DispatcherSeams<'call>,
    cancel_flag: Option<&'call AtomicBool>,
) -> StdioToolCall<'call> {
    StdioToolCall {
        snapshot,
        arguments_json: "{}",
        max_frame_bytes: 64 * 1024,
        app_version: "1.2.3",
        seams,
        deadline_ms: 60_000,
        runtime_generation: 0,
        retiring: None,
        catalog_invalidated: false,
        host: None,
        options: CallOptions {
            requests: None,
            cancel_flag,
            progress: None,
            input_responder: None,
            continuation: None,
            access: Access::Unrestricted,
            meta: crate::runtime::CallMeta::default(),
        },
    }
}

#[test]
fn discovery_catalog_update_cancel_and_shutdown_run_as_one_lifecycle() {
    let host = Runs::answering(&[
        &[DESCRIBED_MODERN_WATCHING, CATALOG, TOOL_CALL_ANSWER],
        &[DESCRIBED_MODERN, CATALOG],
    ]);
    let harness = Harness::offline();
    let lifecycle = harness.lifecycle();
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers.push(child_server("docs", true, true));
    runtime.servers.push(child_server("notes", false, true));
    runtime.servers.push(child_server("wiki", false, false));

    let required_subscriptions = block_on(runtime.connect_required_for_ask(harness.run(&lifecycle, &host)));

    assert_eq!(runtime.servers[0].state, ServerState::Ready);
    assert_eq!(runtime.servers[1].state, ServerState::Disconnected);
    assert_eq!(runtime.servers[2].state, ServerState::Disabled);
    assert_eq!(
        runtime.servers[0].connection.tool_catalog.tools.len(),
        1,
        "required discovery publishes the first catalog"
    );

    // docs announced listChanged, so discovery opened a real subscription
    // on it; the id it was given (2) is only reachable if the discover
    // (0) and tools/list (1) requests really ran first on this connection.
    assert_eq!(required_subscriptions.len(), 3);
    let docs_subscription = required_subscriptions[0]
        .as_ref()
        .expect("a server announcing listChanged opens a subscription on discovery");
    assert_eq!(docs_subscription.identity().request_id, 2);
    assert!(
        !docs_subscription.is_finished(),
        "a freshly opened subscription has not been told to stop"
    );
    assert_eq!(docs_subscription.finish_reason(), FinishReason::Running);
    assert!(required_subscriptions[1].is_none(), "notes has not connected yet");
    assert!(required_subscriptions[2].is_none(), "wiki is disabled");

    let pass = block_on(runtime.connect_deferred_for_ask(harness.run(&lifecycle, &host)))
        .expect("the runtime is not retiring");
    let deferred_subscriptions = match pass {
        DeferredPass::Ran(subscriptions) => subscriptions,
        other => panic!("deferred discovery ran a fresh pass, got {other:?}"),
    };
    assert_eq!(runtime.servers[1].state, ServerState::Ready);
    assert_eq!(
        runtime.servers[1].connection.tool_catalog.tools.len(),
        1,
        "deferred discovery updates the catalog without replacing the first server"
    );
    assert_eq!(runtime.servers[0].connection.tool_catalog.tools.len(), 1);
    assert!(
        deferred_subscriptions[1].is_none(),
        "notes announced no changes, so deferred discovery opens nothing to watch"
    );

    // A real call against the catalog discovery just published, over the
    // same connection discovery left attached.
    let tool = runtime.servers[0].connection.tool_catalog.tools[0].clone();
    let snapshot = ToolCallSnapshot::of(&runtime.servers[0], &tool)
        .expect("a server that has just published a catalog can be called against it");

    let mut transport = std::mem::take(&mut runtime.servers[0].connection.transport);
    let ServerTransport::Stdio(ref mut dispatcher) = transport else {
        panic!("docs is connected over stdio");
    };
    let seams = DispatcherSeams {
        clock: harness.timer.clock(),
        timer: &harness.timer,
    };
    let outcome = block_on(call_stdio_tool_once(
        &runtime.servers[0],
        dispatcher,
        docs_call(&snapshot, seams, None),
    ));
    runtime.servers[0].connection.transport = transport;

    assert_eq!(outcome.response.as_deref(), Some(TOOL_CALL_ANSWER));
    assert!(outcome.failure.is_none());
    assert!(outcome.request_started);
    assert!(
        outcome.connection_running,
        "a real answer leaves the connection open for what comes next"
    );

    // A caller that has already given up is answered with Cancelled and
    // never puts a request on the wire, the same rule feature calls use.
    let cancel = AtomicBool::new(true);
    let mut transport = std::mem::take(&mut runtime.servers[0].connection.transport);
    let ServerTransport::Stdio(ref mut dispatcher) = transport else {
        panic!("docs is connected over stdio");
    };
    let cancelled_call = block_on(call_stdio_tool_once(
        &runtime.servers[0],
        dispatcher,
        docs_call(&snapshot, seams, Some(&cancel)),
    ));
    runtime.servers[0].connection.transport = transport;

    assert!(
        matches!(cancelled_call.failure, Some(RequestError::Cancelled)),
        "a caller who cancelled before dispatch is told the call was cancelled"
    );
    assert!(
        !cancelled_call.request_started,
        "a cancelled call never puts its bytes on the pipe"
    );

    let discovery_cancel = AtomicBool::new(true);
    let cancelled_pass = block_on(runtime.connect_all_cancellable(harness.run(&lifecycle, &host), &discovery_cancel));
    assert!(
        cancelled_pass.is_empty(),
        "a completed runtime does not start another pass when cancelled"
    );
    assert_eq!(host.unused(), 0);

    let waiters = Waiters::new();
    let retirement = runtime.retire(&waiters, &harness.tracer);
    assert!(retirement.finished());
    assert!(runtime.retiring().load(Ordering::Acquire));

    // Change subscriptions belong to whoever drives them, not the
    // runtime, so retiring must not reach into one a caller is holding.
    assert!(
        !docs_subscription.stop_requested(),
        "retiring the runtime leaves a subscription the caller holds untouched"
    );

    block_on(runtime.close(
        &NoLegacyUrlWaiters,
        PostSeams {
            http: harness.http.as_ref(),
            clock: harness.timer.clock(),
            timer: &harness.timer,
        },
    ));

    assert!(runtime.servers.is_empty());
    assert!(runtime.discovery_cancelled().load(Ordering::Acquire));
    assert!(
        runtime.acquire_use(&harness.tracer).is_none(),
        "shutdown leaves no lease for a later caller to strand"
    );
    assert!(
        !docs_subscription.is_finished(),
        "closing the runtime does not silently finish a subscription it never owned"
    );
}
