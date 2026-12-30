//! A launcher's hook component on a real hosted connection, with a scripted
//! loopback provider and the client's side of every callback.
#![allow(clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_util::StreamExt;
use serde_json::{Value, json};
use trogonai_harness_acp::hosted::HostedRoute;
use trogonai_harness_acp::jsonrpc::{AsyncByteSource, FrameSink, Reader};
use trogonai_harness_acp::prompt::handle_prompt::AcpPromptHandler;
use trogonai_harness_acp::server::{ServerHost, current_target_os};
use trogonai_harness_acp::wasm_sessions::{VolatileStore, WasmSessionBackend};
use trogonai_harness_cli::hook_component_selection::hosted;
use trogonai_harness_config::Registry;
use trogonai_harness_contracts::hook::{
    HandlerError, HandlerName, Hook, PreToolUseAction, PreToolUseHandler, PreToolUseInput,
};
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host_on};
use trogonai_harness_host::{CancelToken, NoEnvironment, Tracer};
use trogonai_harness_host_native::http::LoopbackTransport;
use trogonai_harness_host_native::{BlockingTimer, SystemClock, SystemEntropy};
use trogonai_harness_tooling::hooks::{HookRuntime, HookRuntimeView};
use trogonai_harness_tooling::{
    Progress, ProviderRequest, ProviderResponse, SearchProvider, SearchProviderError, WebSearchPolicy,
};
use trogonai_harness_types::Credential;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Provider, Reply};

/// Ends a hung test. It says nothing about speed.
const FRAME_WAIT: Duration = Duration::from_secs(60);
const INSTRUCTIONS: &str = "Host instructions";
const CREDENTIAL: &str = "test-only";

fn component(name: &str) -> PathBuf {
    let path = option_env!("TROGONAI_HARNESS_COMPONENTS_DIR")
        .map_or_else(
            || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../target/components"),
            PathBuf::from,
        )
        .join(name);
    path.canonicalize().unwrap_or_else(|error| {
        panic!(
            "{}: {error}; run mise run harness:component-reference-roles",
            path.display()
        )
    })
}

fn selected(name: &str) -> Result<Option<hosted::HostedHooks>, String> {
    let path = component(name);
    hosted::select(&MapEnvironment::new().with(hosted::HOSTED_VARIABLE, path.to_str().expect("UTF-8 path")))
}

struct Input {
    frames: UnboundedReceiver<Vec<u8>>,
    unread: Vec<u8>,
}

#[async_trait(?Send)]
impl AsyncByteSource for Input {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        if self.unread.is_empty() {
            self.unread = self.frames.next().await.unwrap_or_default();
        }
        let count = self.unread.len().min(destination.len());
        destination[..count].copy_from_slice(&self.unread[..count]);
        self.unread.drain(..count);
        count
    }
}

struct Output(mpsc::Sender<Value>);

impl FrameSink for Output {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        let frame = serde_json::from_str(frame).map_err(|error| error.to_string())?;
        self.0.send(frame).map_err(|error| error.to_string())
    }
}

#[derive(Default)]
struct NoSearch(WebSearchPolicy);

#[async_trait]
impl SearchProvider for NoSearch {
    fn policy(&self) -> &WebSearchPolicy {
        &self.0
    }

    async fn execute(
        &self,
        _request: ProviderRequest,
        _progress: &mut (dyn for<'p> FnMut(Progress<'p>) + Send),
    ) -> Result<ProviderResponse, SearchProviderError> {
        Err(SearchProviderError::Unavailable)
    }
}

fn host() -> ServerHost {
    let clock = Arc::new(SystemClock::new());
    let timer = Arc::new(BlockingTimer);
    let platform = memory_host_on(clock.clone(), MemoryFileSystem::new().with_directory("/")).build();
    ServerHost {
        managed_executions: Arc::new(trogonai_harness_tooling::managed_execution::Runtime::init(
            None,
            clock.clone(),
            timer.clone(),
            current_target_os(),
        )),
        clock,
        timer,
        entropy: Arc::new(SystemEntropy::open().expect("entropy")),
        files: platform.file_system(),
        environment: Arc::new(NoEnvironment),
        cancel: CancelToken::new(),
        tracer: Arc::new(Tracer::disabled()),
        home: None,
        search: Arc::new(NoSearch::default()),
        log_options: trogonai_harness_session::log::Options::default(),
        platform,
        login_shell: None,
        usage_ledger: None,
        language: None,
        contract_checker: None,
        telemetry: None,
    }
}

fn registry(url: &str) -> String {
    json!({"localproxy":{
        "protocol":"openai-chat-completions", "base_url":url,
        "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
        "model_metadata":{"pty/model":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}
    }})
    .to_string()
}

fn serve(url: &str, hooks: Option<HookRuntimeView>, input: Input, output: Output) {
    let registry = Registry::parse_json(&registry(url)).expect("registry");
    let transport = LoopbackTransport::new(registry.definitions[0].request_url()).expect("transport");
    let route = HostedRoute::new(registry, Credential::new(CREDENTIAL).expect("credential")).expect("route");
    let mut state = route.server(transport, Box::new(output), host());
    if let Some(hooks) = hooks {
        state.connection.borrow_mut().lifecycle_view = hooks;
    }
    let backend = Rc::new(WasmSessionBackend::new(VolatileStore::default()));
    futures_executor::block_on(async {
        state
            .serve_async(Reader::new(input), backend, Rc::new(AcpPromptHandler))
            .await;
        state.shutdown().await;
    });
}

struct Client {
    input: Option<UnboundedSender<Vec<u8>>>,
    frames: mpsc::Receiver<Value>,
    server: Option<JoinHandle<()>>,
    session: String,
    asked: Vec<String>,
    seen: Vec<Value>,
}

impl Client {
    /// Connects with a hook component, or without one.
    fn start(provider: &Provider, hook: Option<&str>) -> Self {
        Self::start_watched(provider, hook, HookRuntimeView::clone)
    }

    /// Connects with a hook component as `watch` presents it to the turn.
    fn start_watched(
        provider: &Provider,
        hook: Option<&str>,
        watch: impl FnOnce(&HookRuntimeView) -> HookRuntimeView,
    ) -> Self {
        let hooks = hook.map(|name| {
            selected(name)
                .expect("the component loads")
                .expect("a component is named")
        });
        let view = hooks.as_ref().map(|hooks| watch(&hooks.view()));
        let (input, frames) = unbounded();
        let (output, received) = mpsc::channel();
        let url = provider.url().to_owned();
        let server = std::thread::spawn(move || {
            let input = Input {
                frames,
                unread: Vec::new(),
            };
            serve(&url, view, input, Output(output));
            drop(hooks);
        });
        Self {
            input: Some(input),
            frames: received,
            server: Some(server),
            session: String::new(),
            asked: Vec::new(),
            seen: Vec::new(),
        }
    }

    fn open(provider: &Provider, hook: Option<&str>, tools: &[&str], steps: usize) -> Self {
        Self::start(provider, hook).opened(tools, steps)
    }

    fn opened(mut self, tools: &[&str], steps: usize) -> Self {
        let ready = self.call("initialize", manifest(tools, steps));
        assert!(ready.get("error").is_none(), "{ready}");
        let opened = self.call("session/new", json!({"cwd":"/","mcpServers":[]}));
        self.session = opened["result"]["sessionId"].as_str().expect("session").to_owned();
        self
    }

    fn send(&self, frame: &Value) {
        let mut line = frame.to_string().into_bytes();
        line.push(b'\n');
        self.input
            .as_ref()
            .expect("open")
            .unbounded_send(line)
            .expect("the server reads");
    }

    fn next(&mut self) -> Value {
        let frame = self
            .frames
            .recv_timeout(FRAME_WAIT)
            .unwrap_or_else(|error| panic!("{error} after {:#?}", self.seen));
        self.seen.push(frame.clone());
        frame
    }

    /// Answers the turn's requests until `reached` reports.
    fn answer_until_reached(&mut self, reached: &mpsc::Receiver<()>) {
        let started = Instant::now();
        while reached.try_recv().is_err() {
            assert!(
                started.elapsed() < FRAME_WAIT,
                "the hook was never called after {:#?}",
                self.seen
            );
            let Ok(frame) = self.frames.recv_timeout(Duration::from_millis(10)) else {
                continue;
            };
            self.seen.push(frame.clone());
            assert_ne!(frame["id"], "prompt", "the turn ended first: {:#?}", self.seen);
            if let (Some(method), Some(id)) = (frame["method"].as_str(), frame.get("id")) {
                self.send(&json!({"jsonrpc":"2.0","id":id,"result":allow(method, &frame["params"])}));
            }
        }
    }

    fn call(&mut self, method: &str, params: Value) -> Value {
        self.send(&json!({"jsonrpc":"2.0","id":method,"method":method,"params":params}));
        self.answer_until(method, |method, _| panic!("unexpected {method}"))
    }

    fn begin_prompt(&self, text: &str) {
        self.send(
            &json!({"jsonrpc":"2.0","id":"prompt","method":"session/prompt","params":{
                "sessionId":self.session,"prompt":[{"type":"text","text":text}]
            }}),
        );
    }

    /// Runs the turn, allowing everything it asks.
    fn prompt(&mut self) -> Value {
        self.begin_prompt("Go.");
        self.answer_until("prompt", allow)
    }

    fn answer_until(&mut self, id: &str, mut answer: impl FnMut(&str, &Value) -> Value) -> Value {
        loop {
            let frame = self.next();
            let Some(method) = frame["method"].as_str() else {
                if frame["id"] == id {
                    return frame;
                }
                continue;
            };
            if frame.get("id").is_some() {
                self.asked.push(method.to_owned());
                let result = answer(method, &frame["params"]);
                self.send(&json!({"jsonrpc":"2.0","id":frame["id"],"result":result}));
            }
        }
    }

    fn times_asked(&self, method: &str) -> usize {
        self.asked.iter().filter(|asked| *asked == method).count()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.input.take();
        if let Some(server) = self.server.take()
            && server.join().is_err()
            && !std::thread::panicking()
        {
            panic!("the hosted server panicked");
        }
    }
}

fn manifest(tools: &[&str], steps: usize) -> Value {
    let tools: Vec<_> = tools
        .iter()
        .map(|name| json!({"name":name,"description":"A tool.","inputSchema":{"type":"object"}}))
        .collect();
    json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
        "tools":tools,"instructions":INSTRUCTIONS,
        "hosted":{"version":1,"maxSteps":steps,"reconcileTools":true}
    }}}})
}

fn allow(method: &str, params: &Value) -> Value {
    match method {
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "session/request_permission" => {
            let options = params["options"].as_array().expect("options");
            let once = options.iter().find(|option| option["kind"] == "allow_once");
            json!({"outcome":{"outcome":"selected","optionId":once.expect("one call")["optionId"]}})
        }
        "_libtrogonai/tool_call" => json!({"toolCallId":params["toolCallId"],"content":"Done"}),
        _ => panic!("unexpected {method}"),
    }
}

fn tool(name: &'static str) -> Reply {
    Reply::Tool {
        id: "call",
        name,
        arguments: json!({"to":"Ahmed"}),
    }
}

/// The hosted turn a tool call runs in when nothing hooks it.
fn assert_dispatched(provider: &Provider, client: &mut Client) {
    let response = client.prompt();
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(client.times_asked("_libtrogonai/tool_call"), 1);
    assert_eq!(provider.requests()[0]["messages"][0]["content"], INSTRUCTIONS);
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-hook.wasm"
)]
fn a_hook_can_deny_a_call_and_nothing_else() {
    // Each name selects what the reference guard does. `send` is rewritten.
    for name in ["send", "block", "fail", "trap", "invalid", "spin"] {
        let provider = Provider::hosted(vec![tool(name), Reply::Text("Finished.")]);
        let mut client = Client::open(&provider, Some("trogonai-reference-hook.wasm"), &[name], 3);
        let response = client.prompt();
        assert_eq!(response["result"]["stopReason"], "end_turn", "{name}: {response}");
        assert_eq!(
            client.times_asked("session/request_permission"),
            0,
            "{name}: a denied call must not be offered for approval"
        );
        assert_eq!(client.times_asked("_libtrogonai/before_tool_call"), 0, "{name}");
        assert_eq!(client.times_asked("_libtrogonai/tool_call"), 0, "{name}");
        assert_eq!(client.times_asked("_libtrogonai/before_model_call"), 2, "{name}");
        let outcome = &response["result"]["_meta"]["libtrogonai"]["hosted"]["toolBatches"][0][0]["outcome"];
        assert_eq!(*outcome, "not_dispatched", "{name}: {response}");
        assert!(!provider.requests()[1].to_string().contains("stages"), "{name}");
    }
    let provider = Provider::hosted(vec![tool("block"), Reply::Text("Finished.")]);
    assert_dispatched(&provider, &mut Client::open(&provider, None, &["block"], 3));
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-hook.wasm"
)]
fn a_continuation_spends_the_step_limit_and_needs_its_own_approval() {
    let hook = Some("trogonai-reference-hook.wasm");

    let provider = Provider::hosted(vec![Reply::Text("continue"), Reply::Text("continue")]);
    let mut client = Client::open(&provider, hook, &[], 5);
    let response = client.prompt();
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(provider.request_count(), 2, "a turn continues once");
    assert_eq!(client.times_asked("_libtrogonai/before_model_call"), 2);
    let continued = provider.requests()[1]["messages"].to_string();
    assert_eq!(continued.matches("first context").count(), 1, "{continued}");
    client.begin_prompt("Again.");
    let again = client.answer_until("prompt", |method, _| panic!("unexpected {method}"));
    assert_eq!(again["error"]["code"], -32602, "{again}");

    let provider = Provider::hosted(vec![Reply::Text("continue")]);
    let mut client = Client::open(&provider, hook, &[], 1);
    let response = client.prompt();
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(provider.request_count(), 1, "the client's limit holds");

    let provider = Provider::hosted(vec![Reply::Text("continue")]);
    let mut client = Client::open(&provider, hook, &[], 5);
    client.begin_prompt("Go.");
    let mut approvals = 0;
    let response = client.answer_until("prompt", |method, params| {
        assert_eq!(method, "_libtrogonai/before_model_call");
        approvals += 1;
        if approvals == 1 {
            allow(method, params)
        } else {
            json!({})
        }
    });
    assert_eq!(response["result"]["stopReason"], "refusal", "{response}");
    assert_eq!(provider.request_count(), 1, "an unapproved continuation is not sent");
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-hook.wasm"
)]
fn cancelling_ends_a_turn_whose_hook_never_answers() {
    let provider = Provider::hosted(vec![tool("spin")]);
    let (entered, reached) = mpsc::channel();
    let (answered, returned) = mpsc::channel();
    let watch = |hooks: &HookRuntimeView| {
        let mut watched = HookRuntime::new(Arc::new(Tracer::disabled()));
        watched
            .register_pre_tool_use(Arc::new(Watched {
                name: HandlerName::new("watched").expect("name"),
                hooks: hooks.clone(),
                entered,
                answered,
            }))
            .expect("registered");
        watched.freeze()
    };
    let mut client = Client::start_watched(&provider, Some("trogonai-reference-hook.wasm"), watch).opened(&["spin"], 3);
    client.begin_prompt("Go.");
    client.answer_until_reached(&reached);
    assert!(
        returned.try_recv().is_err(),
        "the hook answered before the cancellation"
    );
    client.send(&json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":client.session}}));
    let response = client.answer_until("prompt", |method, _| panic!("unexpected {method}"));
    assert_eq!(response["result"]["stopReason"], "cancelled", "{response}");
    assert_eq!(provider.request_count(), 1);
}

/// Reports when the component's guard is called and when it answers.
struct Watched {
    name: HandlerName,
    hooks: HookRuntimeView,
    entered: mpsc::Sender<()>,
    answered: mpsc::Sender<()>,
}

impl Hook for Watched {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PreToolUseHandler for Watched {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        let _ = self.entered.send(());
        let action = self.hooks.run_pre_tool_use(input).await;
        let _ = self.answered.send(());
        action.map_err(|error| HandlerError::Failed {
            message: error.to_string(),
        })
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-hook.wasm"
)]
fn a_request_preparer_reaches_the_instructions_and_never_the_credential() {
    let provider = Provider::hosted(vec![Reply::Text("Finished.")]);
    let mut client = Client::open(&provider, Some("trogonai-reference-hook.wasm"), &[], 1);
    let response = client.prompt();
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    let sent = &provider.requests()[0];
    assert_eq!(
        sent["messages"][0]["content"],
        format!("{INSTRUCTIONS} +first"),
        "{sent}"
    );
    assert!(!sent.to_string().contains(CREDENTIAL));
}

#[test]
fn a_client_cannot_name_a_hook() {
    let path = "/nonexistent/client-hook.wasm";
    for member in ["hookComponent", "hooks", "lifecycleHooks"] {
        let provider = Provider::hosted(Vec::new());
        let mut client = Client::start(&provider, None);
        let mut offered = manifest(&[], 1);
        offered["clientCapabilities"]["_meta"]["libtrogonai"]["hosted"][member] = json!(path);
        let refused = client.call("initialize", offered);
        assert!(refused.get("error").is_some(), "{member}: {refused}");
    }

    let provider = Provider::hosted(vec![tool("block"), Reply::Text("Finished.")]);
    let mut client = Client::open(&provider, None, &["block"], 3);
    let prompt_hooks = json!({"cwd":"/","mcpServers":[],"_meta":{"trogonai":{"promptHooks":{"hooks":[
        {"server":"any","tool":"any","points":["turn_start"]}
    ]}}}});
    assert!(client.call("session/new", prompt_hooks.clone()).get("error").is_some());
    assert_dispatched(&provider, &mut client);

    let provider = Provider::hosted(Vec::new());
    let mut client = Client::start(&provider, None);
    client.call("initialize", manifest(&[], 1));
    let refused = client.call("session/new", prompt_hooks);
    assert_eq!(refused["error"]["code"], -32602, "{refused}");
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-provider.wasm"
)]
fn a_component_of_another_role_is_refused() {
    let Err(reason) = selected("trogonai-reference-provider.wasm") else {
        panic!("a provider is not a hook");
    };
    assert!(reason.starts_with(hosted::HOSTED_VARIABLE), "{reason}");
}

/// The shipped binary, with nothing in its environment but the launch.
fn launch(url: &str, home: &Path) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .env_clear()
        .arg("hosted-acp")
        .current_dir(home)
        .env("HOME", home)
        .env("TROGONAI_HOSTED_PROVIDER", registry(url))
        .env("TROGONAI_HOSTED_PROXY_KEY", CREDENTIAL);
    command
}

#[test]
fn the_launch_variable_keeps_its_name() {
    assert_eq!(hosted::HOSTED_VARIABLE, "TROGONAI_HOSTED_HOOK_COMPONENT");
}

#[test]
fn a_launch_with_an_unusable_hook_ends_before_it_reads_or_calls_anything() {
    let home = tempfile::tempdir().expect("home");
    let files = tempfile::tempdir().expect("files");
    let garbage = files.path().join("garbage.wasm");
    std::fs::write(&garbage, b"not a component").expect("write");
    let missing = files.path().join("missing.wasm");
    let proxy = TcpListener::bind("127.0.0.1:0").expect("proxy");
    proxy.set_nonblocking(true).expect("nonblocking");
    let url = format!("http://{}/v1", proxy.local_addr().expect("address"));
    for hook in [Path::new(""), Path::new("relative.wasm"), &missing, &garbage] {
        // Stdin is empty, so a launch that ignored the variable would succeed.
        let ended = launch(&url, home.path())
            .env(hosted::HOSTED_VARIABLE, hook)
            .stdin(Stdio::null())
            .output()
            .expect("launch");
        let reason = String::from_utf8_lossy(&ended.stderr);
        assert!(!ended.status.success(), "{}: {reason}", hook.display());
        assert!(ended.stdout.is_empty(), "{}", hook.display());
        assert!(reason.contains(hosted::HOSTED_VARIABLE), "{reason}");
        assert!(!reason.contains(CREDENTIAL), "{reason}");
    }
    assert!(proxy.accept().is_err(), "a refused launch reached the provider");
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
fn a_turn_in_a_component_refuses_a_missing_hook_before_opening_the_guest() {
    let home = tempfile::tempdir().expect("home");
    let ended = launch("http://127.0.0.1:1/v1", home.path())
        .env("TROGONAI_HOSTED_COMPONENT", "/nonexistent/guest.wasm")
        .env(hosted::HOSTED_VARIABLE, "/nonexistent/hook.wasm")
        .stdin(Stdio::null())
        .output()
        .expect("launch");
    let reason = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success(), "{reason}");
    assert!(reason.contains(hosted::HOSTED_VARIABLE), "{reason}");
}

/// Runs one turn in the binary, and returns its answer and what it asked.
fn run_binary(mut command: Command, tool: &str) -> (Value, Vec<String>) {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("launch");
    let mut input = child.stdin.take().expect("stdin");
    let output = child.stdout.take().expect("stdout");
    let (sender, frames) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let frame: Value = serde_json::from_str(&line).expect("a JSON frame");
            if sender.send(frame).is_err() {
                break;
            }
        }
    });
    let mut seen = Vec::new();
    let mut call = |method: &str, params: Value| exchange(&mut input, &frames, &mut seen, method, params);
    let ready = call("initialize", manifest(&[tool], 3));
    assert!(ready.get("error").is_none(), "{ready}");
    let opened = call("session/new", json!({"cwd":"/","mcpServers":[]}));
    let session = opened["result"]["sessionId"].clone();
    let response = call(
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":"Go."}]}),
    );
    drop(input);
    assert!(child.wait().expect("the binary ends").success());
    let asked = seen
        .iter()
        .filter(|frame| frame.get("id").is_some())
        .filter_map(|frame| frame["method"].as_str().map(str::to_owned))
        .collect();
    (response, asked)
}

fn exchange(
    input: &mut impl Write,
    frames: &mpsc::Receiver<Value>,
    seen: &mut Vec<Value>,
    method: &str,
    params: Value,
) -> Value {
    writeln!(
        input,
        "{}",
        json!({"jsonrpc":"2.0","id":method,"method":method,"params":params})
    )
    .expect("sent");
    loop {
        let frame = frames
            .recv_timeout(if method == "initialize" {
                Duration::from_secs(180)
            } else {
                FRAME_WAIT
            })
            .unwrap_or_else(|error| panic!("{error} after {seen:#?}"));
        seen.push(frame.clone());
        let Some(request) = frame["method"].as_str() else {
            if frame["id"] == method {
                return frame;
            }
            continue;
        };
        if frame.get("id").is_some() {
            let result = allow(request, &frame["params"]);
            writeln!(input, "{}", json!({"jsonrpc":"2.0","id":frame["id"],"result":result})).expect("answered");
        }
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs target/components/trogonai-reference-hook.wasm"
)]
fn the_binary_runs_the_launchers_hook_and_ignores_the_ambient_one() {
    let hook = component("trogonai-reference-hook.wasm");
    for (variable, denied) in [
        (hosted::HOSTED_VARIABLE, true),
        ("TROGONAI_AGENT_HOOK_COMPONENT", false),
    ] {
        let home = tempfile::tempdir().expect("home");
        let provider = Provider::hosted(vec![tool("block"), Reply::Text("Finished.")]);
        let mut command = launch(provider.url(), home.path());
        command.env(variable, &hook);
        let (response, asked) = run_binary(command, "block");
        assert_eq!(response["result"]["stopReason"], "end_turn", "{variable}: {response}");
        assert_eq!(
            !asked.iter().any(|method| method == "_libtrogonai/tool_call"),
            denied,
            "{variable}: {asked:?}"
        );
        assert_eq!(provider.request_count(), 2, "{variable}");
        assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0, "{variable}");
    }
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs the hosted ACP and reference hook components"
)]
fn a_hosted_guest_cannot_silently_omit_a_selected_hook() {
    let home = tempfile::tempdir().expect("home");
    let guest = home.path().join("no-hooks.wasm");
    std::fs::write(&guest, b"\0asm\x0d\0\x01\0").expect("empty component");
    let ended = launch("http://127.0.0.1:1/v1", home.path())
        .env("TROGONAI_HOSTED_COMPONENT", guest)
        .env(hosted::HOSTED_VARIABLE, component("trogonai-reference-hook.wasm"))
        .stdin(Stdio::null())
        .output()
        .expect("launch");
    let reason = String::from_utf8_lossy(&ended.stderr);
    assert!(!ended.status.success());
    assert!(ended.stdout.is_empty());
    assert!(reason.contains("does not import lifecycle hooks"), "{reason}");
    assert!(!reason.contains(CREDENTIAL));
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs the hosted ACP and reference hook components"
)]
fn a_hosted_guest_runs_the_selected_hook_before_approval_and_on_stop() {
    let home = tempfile::tempdir().expect("home");
    let provider = Provider::hosted(vec![tool("send"), Reply::Text("continue"), Reply::Text("Finished.")]);
    let mut command = launch(provider.url(), home.path());
    command
        .env("TROGONAI_HOSTED_COMPONENT", component("trogonai-hosted-acp.wasm"))
        .env(hosted::HOSTED_VARIABLE, component("trogonai-reference-hook.wasm"));
    let (response, asked) = run_binary(command, "send");
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(
        response["result"]["_meta"]["libtrogonai"]["hosted"]["toolBatches"][0][0]["outcome"],
        "not_dispatched"
    );
    assert_eq!(asked, ["_libtrogonai/before_model_call"; 3]);
    let requests = provider.requests();
    assert_eq!(requests.len(), 3);
    assert!(requests[0]["messages"].to_string().contains("+first"));
    assert!(!requests[1].to_string().contains("stages"));
    assert_eq!(requests[2]["messages"].to_string().matches("first context").count(), 1);
    assert!(!response.to_string().contains(CREDENTIAL));
    assert_eq!(std::fs::read_dir(home.path()).expect("home").count(), 0);
}

#[test]
#[cfg_attr(
    trogonai_missing_check_tool,
    ignore = "needs the hosted ACP and reference hook components"
)]
fn a_hosted_guest_keeps_a_failed_guard_closed() {
    let home = tempfile::tempdir().expect("home");
    let provider = Provider::hosted(vec![tool("fail"), Reply::Text("Finished.")]);
    let mut command = launch(provider.url(), home.path());
    command
        .env("TROGONAI_HOSTED_COMPONENT", component("trogonai-hosted-acp.wasm"))
        .env(hosted::HOSTED_VARIABLE, component("trogonai-reference-hook.wasm"));
    let (response, asked) = run_binary(command, "fail");
    assert_eq!(response["result"]["stopReason"], "end_turn", "{response}");
    assert_eq!(asked, ["_libtrogonai/before_model_call"; 2]);
    assert_eq!(provider.request_count(), 2);
}
