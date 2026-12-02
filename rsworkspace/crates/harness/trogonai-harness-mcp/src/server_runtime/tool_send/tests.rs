use futures_executor::block_on;
use serde_json::Value;
use trogonai_harness_host::Command;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};

use super::*;
use crate::access_policy::{ServerIdentity, ToolIdentity, View};
use crate::contract::McpTransport;
use crate::feature_cache::{CacheKeyInput, CacheScope, Capability, build_cache_key, digest};
use crate::runtime::Access;
use crate::runtime::{LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};
use crate::server_runtime::catalog::McpServerConfig;

const ANSWER: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"content":[{"type":"text","text":"ok"}]}}"#;

struct Fixture {
    timer: FixedTimer,
    snapshot: ToolCallSnapshot,
}

impl Fixture {
    fn new() -> Self {
        Self {
            timer: FixedTimer::on(FixedClock::new()),
            snapshot: snapshot(),
        }
    }

    fn call(&self) -> StdioToolCall<'_> {
        StdioToolCall {
            snapshot: &self.snapshot,
            arguments_json: "{\n  \"path\": \"README.md\"\n}",
            max_frame_bytes: 64 * 1024,
            app_version: "1.2.3",
            seams: DispatcherSeams {
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            deadline_ms: 60_000,
            runtime_generation: 0,
            retiring: None,
            catalog_invalidated: false,
            host: None,
            options: CallOptions {
                requests: None,
                cancel_flag: None,
                progress: None,
                input_responder: None,
                continuation: None,
                access: Access::Unrestricted,
                meta: crate::runtime::CallMeta::default(),
            },
        }
    }
}

fn snapshot() -> ToolCallSnapshot {
    ToolCallSnapshot {
        server_name: "docs".to_owned(),
        original_name: "read".to_owned(),
        prefixed_name: "docs__read".to_owned(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        cache_key: build_cache_key(CacheKeyInput {
            server_identity: "docs",
            protocol_version: "2025-06-18",
            capability: Capability::ToolsList,
            normalized_arguments: "{}",
            scope: CacheScope::Public,
            auth_identity: digest(b""),
        }),
        connection_generation: 1,
        catalog_generation: 1,
        stdio_generation: Some(1),
    }
}

fn server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server
}

fn dispatcher(child: &ScriptedChild) -> Dispatcher {
    block_on(Dispatcher::start(child, Command::new("server"), 7, 64 * 1024)).expect("the scripted child starts")
}

#[test]
fn a_call_the_server_answers_comes_back_with_what_it_said() {
    let fixture = Fixture::new();
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let mut dispatcher = dispatcher(&child);
    let server = server();

    let outcome = block_on(call_stdio_tool_once(&server, &mut dispatcher, fixture.call()));

    assert_eq!(outcome.generation, 7);
    assert_eq!(outcome.protocol, StdioProtocol::Modern);
    assert_eq!(outcome.response.as_deref(), Some(ANSWER));
    assert!(outcome.failure.is_none());
    assert!(outcome.connection_running);
    assert!(outcome.request_started);
    assert!(outcome.counters.is_none());
}

#[test]
fn a_recovered_connection_cannot_send_under_the_previous_leased_authority() {
    struct LeasedView(View);

    #[async_trait::async_trait(?Send)]
    impl LiveViewProvider for LeasedView {
        async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
            Ok(ResolvedLiveView {
                authority_generation: 1,
                action_authority_generation: 0,
                view: self.0.clone(),
            })
        }
    }

    let fixture = Fixture::new();
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let mut dispatcher = dispatcher(&child);
    let mut server = server();
    let captured = View {
        runtime_generation: 1,
        owner_id: "child".to_owned(),
        parent_id: "parent".to_owned(),
        features_visible: false,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: server.config.name.clone(),
            source: server.config.source,
            scope: server.config.scope,
            connection_generation: server.connection_generation,
            catalog_generation: server.catalog_generation,
            auth_generation: server.auth_generation,
        }],
        tools: vec![ToolIdentity {
            name: fixture.snapshot.prefixed_name.clone(),
            server_name: server.config.name.clone(),
        }],
    };
    let live = LeasedView(captured.clone());
    let mut call = fixture.call();
    call.runtime_generation = 1;
    call.options.access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 1,
        action_authority_generation: 0,
        live: &live,
    });
    server.connection_generation += 1;

    let outcome = block_on(call_stdio_tool_once(&server, &mut dispatcher, call));

    assert_eq!(outcome.failure, Some(RequestError::PrecommitRefused));
    assert!(!outcome.request_started);
    assert!(child.written().is_empty());
}

#[test]
fn the_request_names_the_tool_the_server_knows_and_carries_its_arguments() {
    let fixture = Fixture::new();
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let mut dispatcher = dispatcher(&child);
    let server = server();

    block_on(call_stdio_tool_once(&server, &mut dispatcher, fixture.call()));

    let written = child.written().concat();
    let frame = String::from_utf8(written).expect("the request is text");
    let request: Value = serde_json::from_str(frame.trim_end()).expect("the request is well-formed JSON");
    assert_eq!(request["method"], "tools/call");
    assert_eq!(request["params"]["name"], "read");
    assert_eq!(request["params"]["arguments"]["path"], "README.md");
    assert!(
        !frame.trim_end().contains('\n'),
        "the arguments are compacted onto the one frame"
    );
}

#[test]
fn a_call_that_wants_progress_asks_for_it_under_the_id_it_was_issued() {
    let fixture = Fixture::new();
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let mut dispatcher = dispatcher(&child);
    let server = server();
    let heard = Heard;
    let mut call = fixture.call();
    call.options.progress = Some(&heard);

    block_on(call_stdio_tool_once(&server, &mut dispatcher, call));

    let frame = String::from_utf8(child.written().concat()).expect("the request is text");
    let request: Value = serde_json::from_str(frame.trim_end()).expect("the request is well-formed JSON");
    assert_eq!(request["params"]["_meta"]["progressToken"], 0);
}

#[test]
fn a_call_on_a_connection_that_has_stopped_never_starts() {
    let fixture = Fixture::new();
    let child = ScriptedChild::new();
    let mut dispatcher = dispatcher(&child);
    let server = server();
    block_on(dispatcher.shutdown_forced(fixture.call().seams));

    let outcome = block_on(call_stdio_tool_once(&server, &mut dispatcher, fixture.call()));

    assert!(outcome.response.is_none());
    assert!(matches!(outcome.failure, Some(RequestError::ConnectionClosed)));
    assert!(!outcome.connection_running);
    assert!(!outcome.request_started);
    assert!(child.written().is_empty());
}

#[test]
fn a_call_nobody_was_asked_anything_from_owes_nobody_a_run() {
    let fixture = Fixture::new();
    let child = ScriptedChild::new().saying(format!("{ANSWER}\n"));
    let mut dispatcher = dispatcher(&child);
    let server = server();

    let mut outcome = block_on(call_stdio_tool_once(&server, &mut dispatcher, fixture.call()));
    outcome.finish_legacy(&server, fixture.call(), ContinuationTerminal::Completed);

    assert!(outcome.counters.is_none());
}

struct Heard;

impl ProgressSink for Heard {
    fn report(&self, _update: &Progress) {}
}

/// A stdio server that answers the second of two tool calls first, and
/// the first only when told to.
///
/// It holds the first reply until it has read the second request, so a
/// transport that will not write a request until the previous reply is in
/// never gets past the first call.
#[derive(Clone, Default)]
struct HoldingServer {
    state: std::sync::Arc<std::sync::Mutex<HoldingState>>,
}

#[derive(Default)]
struct HoldingState {
    journal: Vec<String>,
    unread: Vec<u8>,
    received: Vec<u64>,
    outbox: std::collections::VecDeque<Outgoing>,
    waker: Option<std::task::Waker>,
    /// Whether the second reply comes right behind a progress report
    /// for the same call.
    reports_progress: bool,
}

enum Outgoing {
    Progress(u64),
    Reply(u64),
}

impl HoldingServer {
    fn reporting_progress() -> Self {
        let server = Self::default();
        server.state.lock().expect("server poisoned").reports_progress = true;
        server
    }

    fn journal(&self) -> Vec<String> {
        self.state.lock().expect("server poisoned").journal.clone()
    }

    /// Lets the held first reply go.
    fn release_first(&self) {
        let mut state = self.state.lock().expect("server poisoned");
        let first = state.received[0];
        state.outbox.push_back(Outgoing::Reply(first));
        if let Some(waker) = state.waker.take() {
            waker.wake();
        }
    }
}

#[async_trait::async_trait]
impl trogonai_harness_host::ProcessAttach for HoldingServer {
    async fn attach(
        &self,
        _command: Command,
    ) -> Result<trogonai_harness_host::Attached, trogonai_harness_host::process::ProcessError> {
        Ok(trogonai_harness_host::Attached {
            process: Box::new(self.clone()),
            output: Box::pin(HoldingOutput(self.clone())),
        })
    }
}

#[async_trait::async_trait]
impl trogonai_harness_host::AttachedProcess for HoldingServer {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), trogonai_harness_host::process::ProcessError> {
        let mut state = self.state.lock().expect("server poisoned");
        state.unread.extend_from_slice(bytes);
        while let Some(end) = state.unread.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = state.unread.drain(..=end).collect();
            let request: Value = serde_json::from_slice(&line).expect("the client writes JSON lines");
            if request["method"] != "tools/call" {
                continue;
            }
            let id = request["id"].as_u64().expect("a tool call carries an id");
            state.journal.push(format!("received {id}"));
            state.received.push(id);
            if state.received.len() == 2 {
                if state.reports_progress {
                    state.outbox.push_back(Outgoing::Progress(id));
                }
                state.outbox.push_back(Outgoing::Reply(id));
                if let Some(waker) = state.waker.take() {
                    waker.wake();
                }
            }
        }
        Ok(())
    }

    async fn close_input(&mut self) {}

    async fn terminate(&mut self) {}

    async fn reap(&mut self) -> Option<trogonai_harness_host::process::ExitStatus> {
        None
    }
}

struct HoldingOutput(HoldingServer);

impl futures_util::Stream for HoldingOutput {
    type Item = Result<bytes::Bytes, trogonai_harness_host::process::ProcessError>;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let mut state = self.0.state.lock().expect("server poisoned");
        let Some(outgoing) = state.outbox.pop_front() else {
            state.waker = Some(context.waker().clone());
            return std::task::Poll::Pending;
        };
        let frame = match outgoing {
            Outgoing::Progress(id) => {
                state.journal.push(format!("progress {id}"));
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\",\
                         \"params\":{{\"progressToken\":{id},\"progress\":0.5}}}}\n"
                )
            }
            Outgoing::Reply(id) => {
                state.journal.push(format!("replied {id}"));
                format!(
                    "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":\
                         [{{\"type\":\"text\",\"text\":\"echo {id}\"}}]}}}}\n"
                )
            }
        };
        std::task::Poll::Ready(Some(Ok(bytes::Bytes::from(frame))))
    }
}

#[test]
fn a_second_call_to_one_server_is_written_while_the_first_reply_is_held() {
    let fixture = Fixture::new();
    let holding = HoldingServer::default();
    let dispatcher =
        block_on(Dispatcher::start(&holding, Command::new("server"), 7, 64 * 1024)).expect("the fixture starts");
    let server = server();
    let settled = std::cell::RefCell::new(Vec::new());
    let mut first_handle = dispatcher.share();
    let mut second_handle = dispatcher.share();

    let first = async {
        let outcome = call_stdio_tool_once(&server, &mut first_handle, fixture.call()).await;
        settled.borrow_mut().push("first");
        outcome
    };
    let second = async {
        let outcome = call_stdio_tool_once(&server, &mut second_handle, fixture.call()).await;
        settled.borrow_mut().push("second");
        holding.release_first();
        outcome
    };
    let (first, second) = block_on(futures_util::future::join(first, second));

    assert_eq!(
        holding.journal(),
        ["received 0", "received 1", "replied 1", "replied 0"]
    );
    assert_eq!(*settled.borrow(), ["second", "first"]);
    assert!(
        first.response.as_deref().is_some_and(|reply| reply.contains("echo 0")),
        "the first call gets its own reply: {first:?}"
    );
    assert!(
        second.response.as_deref().is_some_and(|reply| reply.contains("echo 1")),
        "the second call gets its own reply: {second:?}"
    );
    assert_eq!(dispatcher.pending_request_count(), 0);
}

#[derive(Default)]
struct Recorded(std::sync::Mutex<Vec<f64>>);

impl ProgressSink for Recorded {
    fn report(&self, update: &Progress) {
        self.0.lock().expect("recorded poisoned").push(update.progress);
    }
}

#[test]
fn progress_for_a_call_answered_while_another_reads_still_reaches_that_call() {
    let fixture = Fixture::new();
    let holding = HoldingServer::reporting_progress();
    let dispatcher =
        block_on(Dispatcher::start(&holding, Command::new("server"), 7, 64 * 1024)).expect("the fixture starts");
    let server = server();
    let first_progress = Recorded::default();
    let second_progress = Recorded::default();
    let mut first_handle = dispatcher.share();
    let mut second_handle = dispatcher.share();
    let mut first_call = fixture.call();
    first_call.options.progress = Some(&first_progress);
    let mut second_call = fixture.call();
    second_call.options.progress = Some(&second_progress);

    let first = async { call_stdio_tool_once(&server, &mut first_handle, first_call).await };
    let second = async {
        let outcome = call_stdio_tool_once(&server, &mut second_handle, second_call).await;
        holding.release_first();
        outcome
    };
    let (first, second) = block_on(futures_util::future::join(first, second));

    assert_eq!(
        holding.journal(),
        ["received 0", "received 1", "progress 1", "replied 1", "replied 0"]
    );
    assert!(first.response.is_some() && second.response.is_some());
    assert_eq!(*second_progress.0.lock().expect("recorded poisoned"), [0.5]);
    assert!(first_progress.0.lock().expect("recorded poisoned").is_empty());
}
