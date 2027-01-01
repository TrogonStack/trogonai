//! The real `hosted-acp` guest over in-memory streams and a scripted route.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "hosted_acp/policy_tests.rs"]
mod policy_tests;
mod support;

use std::collections::VecDeque;
use std::num::NonZeroU64;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream, Lines};
use trogonai_harness_config::Registry;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_types::Credential;
use trogonai_harness_wasmtime_host::hosted::{HostedLimits, HostedModel, run_hosted, run_hosted_with_limits};

const KEY: &str = "secret-proxy-key";
const REGISTRY: &str = r#"{"localproxy":{"protocol":"openai-chat-completions","base_url":"http://127.0.0.1:9/v1",
    "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
    "model_metadata":{"m":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}}}"#;

#[derive(Clone, Default)]
struct Route {
    replies: Arc<Mutex<VecDeque<Vec<Result<Bytes, HttpError>>>>>,
    requests: Arc<Mutex<Vec<HttpRequest>>>,
}

#[async_trait]
impl HttpTransport for Route {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.requests.lock().unwrap().push(request);
        let chunks = self.replies.lock().unwrap().pop_front().ok_or(HttpError::Timeout)?;
        Ok(HttpResponse {
            status: 200,
            headers: [("content-type".to_owned(), "text/event-stream".to_owned())].into(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn event(delta: &Value, finish: &Value) -> Bytes {
    Bytes::from(format!(
        "data: {}\n\n",
        json!({"id":"c","object":"chat.completion.chunk","created":1,"model":"m",
            "choices":[{"index":0,"delta":delta,"finish_reason":finish}]})
    ))
}

fn says(text: &str) -> Vec<Result<Bytes, HttpError>> {
    vec![
        Ok(event(&json!({"role":"assistant","content":text}), &Value::Null)),
        Ok(event(&json!({}), &json!("stop"))),
        Ok(Bytes::from_static(b"data: [DONE]\n\n")),
    ]
}

fn calls(name: &str) -> Vec<Result<Bytes, HttpError>> {
    vec![
        Ok(event(
            &json!({"role":"assistant","tool_calls":[{"index":0,"id":"call_1","type":"function",
                "function":{"name":name,"arguments":"{\"order\":7}"}}]}),
            &Value::Null,
        )),
        Ok(event(&json!({}), &json!("tool_calls"))),
        Ok(Bytes::from_static(b"data: [DONE]\n\n")),
    ]
}

struct Client {
    input: Option<DuplexStream>,
    output: Lines<BufReader<DuplexStream>>,
    transcript: String,
    next_id: u64,
}

impl Client {
    async fn send(&mut self, frame: Value) {
        let input = self.input.as_mut().expect("open");
        input.write_all(format!("{frame}\n").as_bytes()).await.expect("sent");
    }

    async fn request(&mut self, method: &str, params: Value) -> u64 {
        self.next_id += 1;
        self.send(json!({"jsonrpc":"2.0","id":self.next_id,"method":method,"params":params}))
            .await;
        self.next_id
    }

    /// Reads to the answer to `id`, answering what the guest asks on the way.
    async fn answer(&mut self, id: u64, mut reply: impl FnMut(&str, &Value) -> Value) -> Value {
        loop {
            let line = self.output.next_line().await.expect("read").expect("a frame");
            self.transcript.push_str(&line);
            let frame: Value = serde_json::from_str(&line).expect("frame");
            match frame["method"].as_str() {
                None if frame["id"] == id => return frame,
                Some(method) if frame.get("id").is_some() => {
                    let result = reply(method, &frame["params"]);
                    self.send(json!({"jsonrpc":"2.0","id":frame["id"],"result":result}))
                        .await;
                }
                _ => {}
            }
        }
    }

    async fn open(&mut self) -> String {
        self.open_with(json!({"version":1,"maxSteps":3})).await
    }

    async fn open_with(&mut self, options: Value) -> String {
        let id = self
            .request(
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
                    "instructions":"Be brief.",
                    "tools":[{"name":"lookup","description":"Find an order.","inputSchema":{"type":"object"}}],
                    "hosted":options}}}}),
            )
            .await;
        let opened = self.answer(id, |method, _| panic!("unexpected {method}")).await;
        assert_eq!(
            opened["result"]["_meta"]["libtrogonai"]["hosted"]["version"], 1,
            "{opened}"
        );
        let id = self.request("session/new", json!({"cwd":"/","mcpServers":[]})).await;
        let session = self.answer(id, |method, _| panic!("unexpected {method}")).await;
        session["result"]["sessionId"].as_str().expect("session").to_owned()
    }

    async fn prompt(&mut self, session: &str, reply: impl FnMut(&str, &Value) -> Value) -> Value {
        let id = self
            .request(
                "session/prompt",
                json!({"sessionId":session,"prompt":[{"type":"text","text":"Where is my order?"}]}),
            )
            .await;
        self.answer(id, reply).await
    }
}

fn approve(method: &str, params: &Value) -> Value {
    match method {
        "session/request_permission" => {
            let option = params["options"]
                .as_array()
                .and_then(|options| options.iter().find(|option| option["kind"] == "allow_once"))
                .expect("allow once");
            json!({"outcome":{"outcome":"selected","optionId":option["optionId"]}})
        }
        "_libtrogonai/before_model_call" | "_libtrogonai/before_tool_call" => json!({"messages":[]}),
        "_libtrogonai/tool_call" => json!({"toolCallId":params["toolCallId"],"content":"Shipped"}),
        _ => panic!("unexpected {method}"),
    }
}

fn model(transport: Arc<dyn HttpTransport>) -> anyhow::Result<HostedModel> {
    let registry = Registry::parse_json(REGISTRY).expect("registry");
    Ok(HostedModel::new(
        &registry.definitions[0],
        &Credential::new(KEY).expect("credential"),
        transport,
    )?)
}

fn connect() -> (Client, DuplexStream, DuplexStream) {
    let (input, guest_input) = tokio::io::duplex(1 << 16);
    let (guest_output, output) = tokio::io::duplex(1 << 16);
    let client = Client {
        input: Some(input),
        output: BufReader::new(output).lines(),
        transcript: String::new(),
        next_id: 0,
    };
    (client, guest_input, guest_output)
}

/// Runs `turn` against the guest, then closes the connection and waits for it.
async fn serve(component: &str, route: &Route, turn: impl AsyncFnOnce(&mut Client)) -> anyhow::Result<()> {
    let model = model(Arc::new(route.clone()))?;
    let component = support::required_component(component);
    let (mut client, guest_input, guest_output) = connect();
    let served =
        tokio::spawn(async move { run_hosted(&component, REGISTRY.into(), model, guest_input, guest_output).await });
    tokio::time::timeout(support::HANG_GUARD, turn(&mut client))
        .await
        .expect("the turn finishes");
    client.input = None;
    assert!(
        !client.transcript.contains(KEY),
        "the credential reached the connection"
    );
    tokio::time::timeout(support::HANG_GUARD, served)
        .await
        .expect("the guest ends with its input")
        .expect("no panic")
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn a_guest_turn_uses_client_tools_and_the_host_held_credential() {
    let route = Route::default();
    route
        .replies
        .lock()
        .unwrap()
        .extend([calls("lookup"), says("It shipped.")]);
    serve("trogonai-hosted-acp.wasm", &route, async |client| {
        let session = client.open().await;
        let mut asked = Vec::new();
        let ended = client
            .prompt(&session, |method, params| {
                asked.push(method.to_owned());
                approve(method, params)
            })
            .await;
        assert_eq!(ended["result"]["stopReason"], "end_turn", "{ended}");
        assert_eq!(
            asked,
            [
                "_libtrogonai/before_model_call",
                "session/request_permission",
                "_libtrogonai/before_tool_call",
                "_libtrogonai/tool_call",
                "_libtrogonai/before_model_call",
            ]
        );
        assert!(client.transcript.contains("It shipped."));
    })
    .await
    .expect("served");
    let requests = route.requests.lock().unwrap();
    assert_eq!(requests.len(), 2);
    for request in requests.iter() {
        assert_eq!(request.url, "http://127.0.0.1:9/v1/chat/completions");
        assert_eq!(request.headers["authorization"], format!("Bearer {KEY}"));
    }
    let second = String::from_utf8_lossy(requests[1].body.as_ref().expect("body")).into_owned();
    assert!(second.contains("Shipped"), "{second}");
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn transport_failures_keep_their_meaning_across_the_boundary() {
    let cut = vec![
        Ok(event(&json!({"role":"assistant","content":"partial"}), &Value::Null)),
        Err(HttpError::Transport {
            message: "reset".to_owned(),
            possibly_delivered: true,
        }),
    ];
    for (reply, code) in [(None, "PROVIDER_TIMEOUT"), (Some(cut), "PROVIDER_OUTCOME_UNKNOWN")] {
        let route = Route::default();
        route.replies.lock().unwrap().extend(reply);
        serve("trogonai-hosted-acp.wasm", &route, async |client| {
            let session = client.open().await;
            let ended = client.prompt(&session, approve).await;
            assert_eq!(ended["error"]["data"]["code"], code, "{ended}");
        })
        .await
        .expect("served");
        assert_eq!(route.requests.lock().unwrap().len(), 1, "{code}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn a_component_that_asks_for_the_network_is_refused() {
    let route = Route::default();
    let refused = serve("trogonai-otlp-exporter.wasm", &route, async |_| {})
        .await
        .expect_err("the exporter imports HTTP");
    assert!(format!("{refused:#}").contains("wasi:http/"), "{refused:#}");
    assert!(route.requests.lock().unwrap().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn exhausted_guest_fuel_cannot_reach_the_provider() {
    let route = Arc::new(Route::default());
    let component = support::required_component("trogonai-hosted-acp.wasm");
    let (_client, input, output) = connect();
    let limits = HostedLimits {
        fuel: NonZeroU64::MIN,
        ..HostedLimits::default()
    };
    let guest = run_hosted_with_limits(
        &component,
        REGISTRY.into(),
        model(route.clone()).unwrap(),
        input,
        output,
        limits,
    );
    let failure = tokio::time::timeout(support::HANG_GUARD, guest)
        .await
        .expect("the budget stops the guest")
        .expect_err("one fuel unit is insufficient");
    assert_eq!(failure.to_string(), "hosted guest fuel exhausted");
    assert!(route.requests.lock().unwrap().is_empty());
}

struct BlockedRoute {
    started: tokio::sync::Notify,
    completed: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
}

#[async_trait]
impl HttpTransport for BlockedRoute {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        let guard = self.completed.lock().unwrap().take().expect("only one approved POST");
        self.started.notify_one();
        std::future::pending::<()>().await;
        drop(guard);
        Err(HttpError::Timeout)
    }
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn a_deadline_drops_an_approved_but_blocked_model_call() {
    blocked_model_call(Stop::Deadline).await;
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(trogonai_skip_component_tests, ignore = "component tests are skipped")]
async fn cancelling_the_guest_drops_an_approved_but_blocked_model_call() {
    blocked_model_call(Stop::Supervisor).await;
}

enum Stop {
    Deadline,
    Supervisor,
}

async fn blocked_model_call(stop: Stop) {
    let (sender, mut closed) = tokio::sync::oneshot::channel();
    let route = Arc::new(BlockedRoute {
        started: tokio::sync::Notify::new(),
        completed: Mutex::new(Some(sender)),
    });
    let component = support::required_component("trogonai-hosted-acp.wasm");
    let (mut client, input, output) = connect();
    let limits = HostedLimits {
        timeout: Duration::from_secs(5),
        ..HostedLimits::default()
    };
    let model = model(route.clone()).unwrap();
    let guest =
        tokio::spawn(
            async move { run_hosted_with_limits(&component, REGISTRY.into(), model, input, output, limits).await },
        );
    tokio::time::timeout(support::HANG_GUARD, async {
        let session = client.open().await;
        tokio::select! {
            () = route.started.notified() => {},
            reply = client.prompt(&session, approve) => panic!("unexpected completion: {reply}"),
        }
        match stop {
            Stop::Deadline => {
                let failure = guest.await.expect("no panic").expect_err("blocked model must time out");
                assert_eq!(failure.to_string(), "hosted guest deadline exceeded");
            }
            Stop::Supervisor => {
                guest.abort();
                assert!(
                    guest
                        .await
                        .expect_err("the supervisor cancelled the task")
                        .is_cancelled()
                );
            }
        }
        assert_eq!(
            closed.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Closed)
        );
        assert!(client.output.next_line().await.unwrap().is_none(), "no late response");
    })
    .await
    .expect("stopping the guest must release the host");
}
