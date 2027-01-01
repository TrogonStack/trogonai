use std::sync::atomic::Ordering;

use super::*;
use crate::fixture::{Collected, server_host};
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt::host_tools::{ActiveToolSet, ActiveToolsError};
use crate::prompt_seam::{PromptHandler, PromptRequest, TerminalOutcome};
use crate::server::dispatch;
use crate::session_backend::{NoSessionBackend, SessionBackend};
use crate::subagent_backend::{SubagentBackendFactory, SubagentBackendFamily};
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_agent::subagent_execution::tool_host_runtime::runtime::{ChildSessionStart, RuntimeBackend};
use trogonai_harness_host::memory::{ScriptedReply, ScriptedSandbox, ScriptedTransport};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_tools::FileInfoTool;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::contract::TaskContract;

// The fixture's advancing timer expires the gateway deadline on its first poll.
struct PendingTimer;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for PendingTimer {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::pending().await
    }
}

#[derive(Clone)]
struct Proxy(Arc<ScriptedTransport>);

#[async_trait::async_trait]
impl HttpTransport for Proxy {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.0.send(request).await
    }
}

struct Turn {
    server: ServerState<HostedTransport<Proxy>>,
    frames: Collected,
    proxy: Arc<ScriptedTransport>,
}

impl Turn {
    fn start(window: usize, options: Value, script: ScriptedTransport) -> Self {
        Self::with_policy(window, options, script, None)
    }

    fn with_policy(
        window: usize,
        options: Value,
        script: ScriptedTransport,
        policy: Option<Arc<dyn HostedPolicy>>,
    ) -> Self {
        let protocol = if options["jsonResponses"] == true {
            "openai-responses"
        } else {
            "openai-chat-completions"
        };
        Self::start_with_protocol(Some(window), options, script, protocol, policy)
    }

    fn start_with_protocol(
        window: Option<usize>,
        options: Value,
        script: ScriptedTransport,
        protocol: &str,
        policy: Option<Arc<dyn HostedPolicy>>,
    ) -> Self {
        Self::with_lookup(
            window,
            options,
            script,
            protocol,
            policy,
            json!({"name":"lookup","description":"Lookup","inputSchema":{"type":"object"}}),
        )
    }

    fn with_lookup(
        window: Option<usize>,
        options: Value,
        script: ScriptedTransport,
        protocol: &str,
        policy: Option<Arc<dyn HostedPolicy>>,
        lookup: Value,
    ) -> Self {
        let mut metadata = json!({"max_output_tokens":256,"supports_tool_use":true});
        if let Some(window) = window {
            metadata["context_window"] = json!(window);
        }
        let registry = Registry::parse_json(
            &json!({"localproxy":{
                "protocol":protocol,"base_url":"http://127.0.0.1:8123/v1",
                "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
                "model_metadata":{"hosted-model":metadata}
            }})
            .to_string(),
        )
        .unwrap();
        let mut route = HostedRoute::new(registry, Credential::new("fixture").unwrap()).unwrap();
        if let Some(policy) = policy {
            route = route.with_policy(policy);
        }
        let frames = Collected::default();
        let proxy = Arc::new(script);
        let mut host = server_host();
        host.timer = Arc::new(PendingTimer);
        let mut server = route.server(Proxy(proxy.clone()), Box::new(frames.clone()), host);
        let backend: Rc<dyn SessionBackend<_>> = Rc::new(NoSessionBackend);
        let handler: Rc<dyn PromptHandler<_>> = Rc::new(AcpPromptHandler);
        let mut request = |id, method: &str, params| {
            let message = jsonrpc::Message {
                id: Some(jsonrpc::RequestId::Integer(id)),
                method: method.to_owned(),
                params: Some(params),
                ..Default::default()
            };
            block_on(dispatch(&mut server, &message, &backend, &handler)).unwrap();
        };
        request(
            1,
            "initialize",
            json!({"protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
                "instructions":"Keep these instructions.",
                "tools":[lookup],
                "hosted":options
            }}}}),
        );
        let init: Value = serde_json::from_str(&frames.frames()[0]).unwrap();
        assert!(
            init["result"]["_meta"]["libtrogonai"]["hosted"]["features"]
                .as_array()
                .unwrap()
                .contains(&json!("autoFitContext"))
        );
        request(2, "session/new", json!({"cwd":"/","mcpServers":[]}));
        let session: Value = serde_json::from_str(&frames.frames()[1]).unwrap();
        request(
            3,
            "session/prompt",
            json!({"sessionId":session["result"]["sessionId"],
            "prompt":[{"type":"text","text":"Current question"}]}),
        );
        server.reap_active_prompt_if_ready().unwrap();
        Self { server, frames, proxy }
    }

    fn has_approval(&self) -> bool {
        self.server
            .connection
            .borrow()
            .hosted
            .as_ref()
            .unwrap()
            .requests
            .approved
            .load(Ordering::SeqCst)
    }

    fn last(&self) -> Value {
        serde_json::from_str(self.frames.frames().last().unwrap()).unwrap()
    }

    fn answer(&mut self, method: &str, call: u64, response: Value) -> u64 {
        assert_eq!(self.last()["params"]["call"], call, "{}", self.last());
        self.respond(method, response)
    }

    fn respond(&mut self, method: &str, response: Value) -> u64 {
        let request = self.last();
        assert_eq!(request["method"], method, "{request}");
        let id = request["id"].as_u64().unwrap();
        assert!(self.server.outbound.deliver(id, Some(response), None));
        self.server.reap_active_prompt_if_ready().unwrap();
        id
    }

    fn approve(&mut self, call: u64) -> u64 {
        self.answer("_libtrogonai/before_model_call", call, json!({"messages":[]}))
    }

    fn body(&self, index: usize) -> Value {
        serde_json::from_slice(self.proxy.sent()[index].body.as_deref().unwrap()).unwrap()
    }
}

fn assert_refusal(protocol: &str, reply: ScriptedReply, expected: &str) {
    let mut turn = Turn::start_with_protocol(
        Some(4096),
        json!({"version":1,"maxSteps":1}),
        ScriptedTransport::new().answering(reply),
        protocol,
        None,
    );
    turn.approve(1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert_eq!(turn.last()["error"]["data"]["code"], expected);
}

#[test]
fn hosted_refusal_recognizes_only_explicit_billing_errors_on_messages_402() {
    let billing = br#"{"type":"error","error":{"type":"billing_error","message":"Billing issue."}}"#;
    let other = br#"{"type":"error","error":{"type":"other","message":"billing_error"}}"#;
    assert_refusal(
        "anthropic-messages",
        ScriptedReply::new(402).body(billing),
        "PROVIDER_QUOTA_EXHAUSTED",
    );
    assert_refusal(
        "anthropic-messages",
        ScriptedReply::new(402).body(other),
        "PROVIDER_HTTP_ERROR",
    );
}

#[test]
fn hosted_refusal_requires_a_complete_quota_body_at_the_byte_limit() {
    let mut quota = br#"{"error":{"code":"insufficient_quota"}}"#.to_vec();
    quota.resize(64 * 1024, b' ');
    // A long retry window ends the turn without waiting on the fixture's pending timer.
    let refusal = ScriptedReply::new(429).header("retry-after", "3600");
    let complete = refusal.clone().body(&quota);
    let oversized = refusal.chunks([quota.into(), " ".into()]);
    assert_refusal("openai-chat-completions", complete.clone(), "PROVIDER_QUOTA_EXHAUSTED");
    assert_refusal("openai-chat-completions", oversized, "PROVIDER_RATE_LIMITED");
    assert_refusal(
        "openai-chat-completions",
        complete.failing_body(HttpError::StreamStalled),
        "PROVIDER_RATE_LIMITED",
    );
}

fn completion(delta: Value, finish: &str) -> ScriptedReply {
    let stream = format!(
        "data: {}\n\ndata: {}\n\ndata: [DONE]\n\n",
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}]}),
        json!({"choices":[{"index":0,"delta":{},"finish_reason":finish}]})
    );
    ScriptedReply::new(200)
        .header("content-type", "text/event-stream")
        .body(stream.as_bytes())
}

fn success() -> ScriptedReply {
    completion(json!({"content":"Done."}), "stop")
}

fn overflow() -> ScriptedReply {
    ScriptedReply::new(400).body(br#"{"error":{"code":"context_length_exceeded"}}"#)
}

fn options() -> Value {
    json!({"version":1,"maxSteps":1,"autoFitContext":true,"exportHistory":true,"history":[
        {"role":"user","text":"Old question"},
        {"role":"assistant","text":"Old answer"},
        {"role":"user","text":"Latest lookup"},
        {"role":"assistant","toolCalls":[{"id":"check","name":"lookup","input":{}}]},
        {"role":"tool","toolCallId":"check","name":"lookup","text":"Located"},
        {"role":"assistant","text":"Latest answer"}
    ]})
}

#[test]
fn hosted_fitting_keeps_complete_recent_exchanges_and_exports_the_full_transcript() {
    let mut settings = options();
    settings["history"][0]["text"] = json!("old ".repeat(5000));
    let mut turn = Turn::start(4096, settings.clone(), ScriptedTransport::new().answering(success()));
    turn.approve(1);
    let reply = turn.last();
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let metadata = &reply["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 2);
    assert_eq!(metadata["history"][0], settings["history"][0]);
    assert_eq!(metadata["history"][6]["text"], "Current question");
    assert_eq!(metadata["history"][7]["text"], "Done.");
    let body = turn.body(0);
    let messages = body["messages"].as_array().unwrap();
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("Keep these instructions.")
    );
    assert_eq!(messages[1]["content"], "Latest lookup");
    assert_eq!(messages[2]["tool_calls"][0]["id"], "check");
    assert_eq!(messages[3]["tool_call_id"], "check");
    assert_eq!(messages[4]["content"], "Latest answer");
    assert_eq!(messages[5]["content"], "Current question");
}

#[test]
fn hosted_overflow_renews_admission_and_keeps_corrections_in_arrival_order() {
    let mut settings = options();
    settings["trackCorrections"] = json!(true);
    settings["callUsage"] = json!(true);
    let mut turn = Turn::start(
        4096,
        settings,
        ScriptedTransport::new().answering(overflow()).answering(success()),
    );
    assert!(turn.proxy.sent().is_empty());
    assert_eq!(turn.last()["params"]["step"], 1);
    let first = json!({"id":"one","text":"First correction"});
    let second = json!({"id":"two","text":"Second correction"});
    let stale = turn.answer("_libtrogonai/before_model_call", 1, json!({"messages":[first]}));
    assert_eq!(turn.proxy.sent().len(), 1);
    assert!(!turn.server.outbound.deliver(stale, Some(json!({"messages":[]})), None));
    assert_eq!(turn.last()["params"]["step"], 1);
    assert_eq!(turn.proxy.sent().len(), 1);
    let fresh = turn.answer("_libtrogonai/before_model_call", 2, json!({"messages":[first,second]}));
    assert_ne!(stale, fresh);
    assert_eq!(turn.proxy.sent().len(), 2);
    assert!(turn.body(0).to_string().contains("Old question"));
    let retry = turn.body(1);
    let contents: Vec<_> = retry["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["content"].as_str().unwrap())
        .collect();
    assert!(contents[0].contains("Keep these instructions."));
    assert_eq!(
        contents[1..],
        ["Current question", "First correction", "Second correction"]
    );
    assert_eq!(turn.last()["params"]["receivedMessageIds"], json!(["one", "two"]));
    turn.answer("_libtrogonai/after_model_call", 2, json!({"messages":[]}));
    assert_eq!(turn.last()["result"]["stopReason"], "end_turn");
    assert!(turn.server.outbound.pending_ids().is_empty());
    assert!(!turn.has_approval());
    assert_eq!(turn.proxy.sent().len(), 2);
    let metadata = &turn.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 6);
    assert_eq!(metadata["calls"].as_array().unwrap().len(), 1);
    assert_eq!(metadata["calls"][0]["step"], 1);
    assert_eq!(metadata["calls"][0]["call"], 2);
    assert_eq!(metadata["calls"][0]["attempt"], 2);
    assert_eq!(metadata["history"][0]["text"], "Old question");
    assert_eq!(metadata["history"][9]["text"], "Done.");
}

#[test]
fn hosted_overflow_needs_a_new_valid_approval_and_stops_after_one_retry() {
    let script = || {
        ScriptedTransport::new()
            .answering(ScriptedReply::new(413))
            .answering(overflow())
    };
    let mut refused = Turn::start(4096, options(), script());
    refused.approve(1);
    refused.answer("_libtrogonai/before_model_call", 2, json!({}));
    assert_eq!(refused.last()["result"]["stopReason"], "refusal");
    assert_eq!(refused.proxy.sent().len(), 1);

    let mut exhausted = Turn::start(4096, options(), script());
    exhausted.approve(1);
    exhausted.approve(2);
    assert_eq!(exhausted.proxy.sent().len(), 2);
    assert_eq!(exhausted.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
}

#[test]
fn hosted_fitting_never_replays_uncertain_outcomes_stream_errors_or_unrelated_refusals() {
    let interrupted = ScriptedReply::new(200).header("content-type","text/event-stream")
        .body(b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"}}]}\n\ndata: {\"error\":{\"message\":\"context_length_exceeded\"}}\n\n");
    for script in [
        ScriptedTransport::new().answering(ScriptedReply::new(400).body(b"invalid tool schema")),
        ScriptedTransport::new().answering(ScriptedReply::new(504).body(b"context_length_exceeded")),
        ScriptedTransport::new().answering(interrupted),
        ScriptedTransport::new().refusing(HttpError::Transport {
            message: "context_length_exceeded".to_owned(),
            possibly_delivered: true,
        }),
        ScriptedTransport::new().refusing(HttpError::InvalidRequest("context_length_exceeded".to_owned())),
    ] {
        let mut turn = Turn::start(4096, options(), script);
        turn.approve(1);
        assert_eq!(turn.proxy.sent().len(), 1);
        assert_eq!(turn.last()["id"], 3, "{}", turn.last());
        assert!(turn.last().get("error").is_some(), "{}", turn.last());
    }
}

#[test]
fn hosted_history_is_whole_by_default_and_an_oversized_live_suffix_is_never_clipped() {
    let mut settings = options();
    settings.as_object_mut().unwrap().remove("autoFitContext");
    let mut turn = Turn::start(4096, settings.clone(), ScriptedTransport::new().answering(overflow()));
    turn.approve(1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert_eq!(turn.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    settings["history"][0]["text"] = json!("old ".repeat(5000));
    let mut over = Turn::start(4096, settings, ScriptedTransport::new());
    over.approve(1);
    assert!(over.proxy.sent().is_empty());
    assert_eq!(over.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");

    let mut live = Turn::start(4096, options(), ScriptedTransport::new());
    live.answer(
        "_libtrogonai/before_model_call",
        1,
        json!({"messages":["correction ".repeat(5000)]}),
    );
    assert!(live.proxy.sent().is_empty());
    assert!(!live.has_approval());
    assert_eq!(live.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
}

#[test]
fn hosted_overflow_cannot_discard_unanswered_history_or_retry_a_request_without_reducible_history() {
    let mut settings = options();
    settings["history"] = json!([{"role":"user","text":"Pending question"}]);
    let mut turn = Turn::start(4096, settings, ScriptedTransport::new().answering(overflow()));
    turn.approve(1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert!(turn.body(0).to_string().contains("Pending question"));
    assert_eq!(turn.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
}

fn tool_request() -> ScriptedReply {
    completion(
        json!({"tool_calls":[{
            "index":0,"id":"live","type":"function","function":{"name":"lookup","arguments":"{}"}
        }]}),
        "tool_calls",
    )
}

fn answer_tool(turn: &mut Turn) {
    let permission = turn.last();
    let option = permission["params"]["options"]
        .as_array()
        .expect("permission options")
        .iter()
        .find(|option| option["kind"] == "allow_once")
        .expect("one dispatch");
    turn.respond(
        "session/request_permission",
        json!({"outcome":{"outcome":"selected","optionId":option["optionId"]}}),
    );
    turn.respond("_libtrogonai/before_tool_call", json!({"messages":[]}));
    turn.respond(
        "_libtrogonai/tool_call",
        json!({"toolCallId":"live","content":"Completed"}),
    );
}

#[test]
fn hosted_overflow_after_a_live_tool_does_not_repeat_the_model_or_dispatch() {
    let mut settings = options();
    settings["history"][0]["text"] = json!("old ".repeat(5000));
    settings["maxSteps"] = json!(2);
    settings["reconcileTools"] = json!(true);
    let mut turn = Turn::start(
        4096,
        settings,
        ScriptedTransport::new().answering(tool_request()).answering(overflow()),
    );
    turn.approve(1);
    answer_tool(&mut turn);
    turn.approve(2);
    assert_eq!(turn.proxy.sent().len(), 2);
    assert!(turn.body(1).to_string().contains("Completed"));
    let failure = &turn.last()["error"]["data"];
    assert_eq!(failure["code"], "CONTEXT_CAPACITY_EXCEEDED");
    assert_eq!(failure["hosted"]["omittedHistoryMessages"], 2);
    assert_eq!(failure["hosted"]["toolBatches"][0][0]["outcome"], "succeeded");
}

#[test]
fn hosted_context_retry_cannot_reuse_a_responses_storage_grant() {
    let mut settings = options();
    settings["jsonResponses"] = json!(true);
    settings["responseScope"] = json!("turn");
    let answer = ScriptedReply::json(
        r#"{"id":"resp_ok","status":"completed","output":[{"type":"message","role":"assistant","id":"msg_ok","content":[{"type":"output_text","text":"Done."}]}]}"#,
    );
    let mut turn = Turn::start(
        4096,
        settings,
        ScriptedTransport::new().answering(overflow()).answering(answer),
    );
    turn.answer(
        "_libtrogonai/before_model_call",
        1,
        json!({"messages":[],"responses":{"store":true,"expiresAt":4102444800_u64}}),
    );
    assert_eq!(turn.body(0)["store"], true);
    turn.approve(2);
    assert_eq!(turn.body(1)["store"], false);
    assert!(turn.body(1).get("previous_response_id").is_none());
    assert_eq!(turn.last()["result"]["stopReason"], "end_turn");
}

#[test]
fn hosted_context_retry_at_max_steps_has_two_approvals_two_posts_and_one_tool_dispatch() {
    let mut settings = options();
    settings["maxSteps"] = json!(1);
    settings["reconcileTools"] = json!(true);
    let mut turn = Turn::start(
        4096,
        settings,
        ScriptedTransport::new().answering(overflow()).answering(tool_request()),
    );
    assert!(turn.proxy.sent().is_empty());
    let first = turn.approve(1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert!(!turn.has_approval());
    let retry = turn.approve(2);
    assert!(!turn.has_approval());
    assert_ne!(first, retry);
    assert_eq!(turn.proxy.sent().len(), 2);
    answer_tool(&mut turn);
    let result = &turn.last()["result"];
    assert_eq!(result["stopReason"], "max_turn_requests");
    let hosted = &result["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(
        hosted["toolBatches"],
        json!([[{"toolCallId":"live","name":"lookup","outcome":"succeeded"}]])
    );
    assert_eq!(hosted["history"][8]["text"], "Completed");
    assert!(turn.server.outbound.pending_ids().is_empty());
    assert!(!turn.has_approval());
    assert_eq!(turn.proxy.sent().len(), 2);
    let callbacks: Vec<_> = turn
        .frames
        .frames()
        .iter()
        .map(|frame| serde_json::from_str::<Value>(frame).unwrap())
        .filter(|frame| frame.get("id").is_some())
        .filter_map(|frame| frame["method"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(
        callbacks,
        [
            "_libtrogonai/before_model_call",
            "_libtrogonai/before_model_call",
            "session/request_permission",
            "_libtrogonai/before_tool_call",
            "_libtrogonai/tool_call",
        ]
    );
}

struct Advisor {
    budget: Option<u64>,
    recovery: RecoveryAdvice,
    offered: Mutex<Vec<(u16, u32)>>,
}

impl HostedPolicy for Advisor {
    fn history_budget(&self, _: u64, _: u32) -> Option<u64> {
        self.budget
    }

    fn recover_overflow(&self, status: u16, removable: u32) -> RecoveryAdvice {
        self.offered.lock().unwrap().push((status, removable));
        self.recovery
    }
}

fn advisor(budget: Option<u64>, recovery: RecoveryAdvice) -> Arc<Advisor> {
    Arc::new(Advisor {
        budget,
        recovery,
        offered: Mutex::default(),
    })
}

#[test]
fn hosted_policy_cannot_enable_fitting_or_widen_the_native_budget() {
    for budget in [None, Some(u64::MAX)] {
        let policy = advisor(budget, RecoveryAdvice::RetryShorter);
        let mut denied = Turn::with_policy(4096, options(), ScriptedTransport::new(), Some(policy.clone()));
        denied.approve(1);
        assert!(!denied.has_approval());
        assert!(denied.proxy.sent().is_empty());
        assert_eq!(denied.last()["result"]["stopReason"], "refusal");

        let mut whole = options();
        whole["autoFitContext"] = json!(false);
        let mut turn = Turn::with_policy(
            4096,
            whole,
            ScriptedTransport::new().answering(overflow()),
            Some(policy.clone()),
        );
        turn.approve(1);
        assert_eq!(turn.proxy.sent().len(), 1);
        assert!(turn.body(0).to_string().contains("Old question"));
        assert!(policy.offered.lock().unwrap().is_empty());
    }
}

#[test]
fn hosted_policy_zero_budget_keeps_unanswered_input_corrections_and_full_export() {
    let mut settings = options();
    settings["history"][4]["isError"] = json!(false);
    settings["history"]
        .as_array_mut()
        .unwrap()
        .push(json!({"role":"user","text":"Pending"}));
    let policy = advisor(Some(0), RecoveryAdvice::RetryShorter);
    let mut turn = Turn::with_policy(
        4096,
        settings.clone(),
        ScriptedTransport::new().answering(success()),
        Some(policy),
    );
    turn.answer("_libtrogonai/before_model_call", 1, json!({"messages":["Correction"]}));
    let body = turn.body(0);
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4);
    assert_eq!(messages[1]["content"], "Pending");
    assert_eq!(messages[2]["content"], "Current question");
    assert_eq!(messages[3]["content"], "Correction");
    let metadata = &turn.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 6);
    assert_eq!(
        &metadata["history"].as_array().unwrap()[..7],
        settings["history"].as_array().unwrap()
    );
}

#[test]
fn hosted_policy_sees_only_confirmed_opening_overflow_and_cannot_repeat_an_effect() {
    let policy = advisor(Some(2048), RecoveryAdvice::Stop);
    let mut denied = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new().answering(overflow()),
        Some(policy.clone()),
    );
    denied.approve(1);
    assert_eq!(denied.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    assert_eq!(denied.proxy.sent().len(), 1);
    assert_eq!(*policy.offered.lock().unwrap(), [(400, 6)]);

    let policy = advisor(Some(2048), RecoveryAdvice::RetryShorter);
    let mut uncertain = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new().refusing(HttpError::Transport {
            message: "context_length_exceeded".to_owned(),
            possibly_delivered: true,
        }),
        Some(policy.clone()),
    );
    uncertain.approve(1);
    assert_eq!(uncertain.proxy.sent().len(), 1);
    assert_eq!(uncertain.last()["error"]["data"]["code"], "PROVIDER_OUTCOME_UNKNOWN");

    let mut settings = options();
    settings["maxSteps"] = json!(2);
    let mut acted = Turn::with_policy(
        4096,
        settings,
        ScriptedTransport::new().answering(tool_request()).answering(overflow()),
        Some(policy.clone()),
    );
    acted.approve(1);
    answer_tool(&mut acted);
    acted.approve(2);
    assert_eq!(acted.proxy.sent().len(), 2);
    assert_eq!(acted.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    assert!(policy.offered.lock().unwrap().is_empty());
}

#[test]
fn hosted_policy_cannot_reuse_a_responses_parent_after_shedding_its_prefix() {
    let mut settings = options();
    settings["jsonResponses"] = json!(true);
    settings["responseScope"] = json!("turn");
    settings["history"] = json!([]);
    let script = || {
        ScriptedTransport::new().answering(ScriptedReply::json(
        r#"{"id":"resp_ok","status":"completed","store":true,"output":[{"type":"message","role":"assistant","id":"msg_ok","phase":"final_answer","content":[{"type":"output_text","text":"Done."}]}]}"#,
    ))
    };
    let policy = advisor(Some(2048), RecoveryAdvice::RetryShorter);
    let mut opening = Turn::with_policy(4096, settings.clone(), script(), Some(policy));
    opening.answer(
        "_libtrogonai/before_model_call",
        1,
        json!({"messages":[],"responses":{"store":true,"expiresAt":4102444800_u64}}),
    );
    let metadata = &opening.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["history"][1]["phase"], "final_answer");
    assert_eq!(metadata["responseCheckpoint"]["responseId"], "resp_ok");
    settings["history"] = metadata["history"].clone();
    let grant = json!({"messages":[],"responses":{"store":false,"parent":metadata["responseCheckpoint"]}});

    let mut whole = Turn::start(4096, settings.clone(), script());
    whole.answer("_libtrogonai/before_model_call", 1, grant.clone());
    assert_eq!(whole.body(0)["previous_response_id"], "resp_ok");

    let policy = advisor(Some(0), RecoveryAdvice::RetryShorter);
    let mut compact = Turn::with_policy(4096, settings, script(), Some(policy.clone()));
    compact.answer("_libtrogonai/before_model_call", 1, grant);
    assert_eq!(compact.last()["error"]["data"]["code"], "PROVIDER_INVALID_REQUEST");
    assert!(compact.proxy.sent().is_empty());
    assert!(policy.offered.lock().unwrap().is_empty());
}

type FitHandler = Box<dyn Fn(&FitInput) -> FitDecision + Send + Sync>;
type OverflowHandler = Box<dyn Fn(&OverflowInput) -> OverflowDecision + Send + Sync>;

struct ContextAdvisor {
    capabilities: PolicyCapabilities,
    fit: FitHandler,
    overflow: OverflowHandler,
    seen_fit: Mutex<Vec<FitInput>>,
    seen_overflow: Mutex<Vec<OverflowInput>>,
}

impl ContextAdvisor {
    fn new(
        excerpts: bool,
        fit: impl Fn(&FitInput) -> FitDecision + Send + Sync + 'static,
        overflow: impl Fn(&OverflowInput) -> OverflowDecision + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            capabilities: PolicyCapabilities {
                structured_context: true,
                excerpts,
            },
            fit: Box::new(fit),
            overflow: Box::new(overflow),
            seen_fit: Mutex::default(),
            seen_overflow: Mutex::default(),
        })
    }
}

impl HostedPolicy for ContextAdvisor {
    fn history_budget(&self, _: u64, _: u32) -> Option<u64> {
        panic!("structured policy should not fall through to legacy history_budget");
    }

    fn recover_overflow(&self, _: u16, _: u32) -> RecoveryAdvice {
        panic!("structured policy should not fall through to legacy recover_overflow");
    }

    fn capabilities(&self) -> PolicyCapabilities {
        self.capabilities
    }

    fn plan_fit(&self, input: &FitInput) -> Option<FitDecision> {
        self.seen_fit.lock().unwrap().push(input.clone());
        Some((self.fit)(input))
    }

    fn plan_overflow(&self, input: &OverflowInput) -> Option<OverflowDecision> {
        self.seen_overflow.lock().unwrap().push(input.clone());
        Some((self.overflow)(input))
    }
}

fn three_exchange_options() -> Value {
    json!({"version":1,"maxSteps":2,"autoFitContext":true,"exportHistory":true,"history":[
        {"role":"user","text":"Keep intro"},
        {"role":"assistant","text":"Intro ok"},
        {"role":"user","text":"Middle lookup"},
        {"role":"assistant","toolCalls":[{"id":"mid","name":"lookup","input":{"secret":"arg-secret"}}]},
        {"role":"tool","toolCallId":"mid","name":"lookup","text":"tool-output-secret","isError":false},
        {"role":"assistant","text":"Middle done"},
        {"role":"user","text":"Keep recent"},
        {"role":"assistant","toolCalls":[{"id":"recent","name":"lookup","input":{"order":2}}]},
        {"role":"tool","toolCallId":"recent","name":"lookup","text":"Fresh result","isError":false},
        {"role":"assistant","text":"Recent done\u{0007}\u{202e}!"},
        {"role":"user","text":"Pending"}
    ]})
}

#[test]
fn hosted_context_policy_selects_non_contiguous_exchanges_preserves_tool_pairs_and_exports_original_history() {
    let settings = three_exchange_options();
    let policy = ContextAdvisor::new(
        false,
        |_| {
            FitDecision::Plan(FitPlan {
                keep_exchanges: vec![0, 2],
                summary: SummaryAction::Replace("Omitted exchange 1 lookup.".to_owned()),
            })
        },
        |_| OverflowDecision::Stop,
    );
    let mut turn = Turn::with_policy(
        4096,
        settings.clone(),
        ScriptedTransport::new().answering(success()),
        Some(policy.clone()),
    );
    turn.approve(1);

    let seen = policy.seen_fit.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].exchanges.len(), 3);
    assert_eq!(seen[0].exchanges[1].tool_pairs, 1);
    assert_eq!(seen[0].exchanges[1].tool_names, ["lookup"]);
    assert!(seen[0].exchanges.iter().all(|exchange| exchange.user_excerpt.is_none()));
    assert!(
        seen[0]
            .exchanges
            .iter()
            .all(|exchange| exchange.assistant_excerpt.is_none())
    );

    let body = turn.body(0);
    let messages = body["messages"].as_array().unwrap();
    assert!(
        messages[0]["content"]
            .as_str()
            .unwrap()
            .contains("Keep these instructions.")
    );
    assert_eq!(
        messages[1]["content"],
        format!("{COMPACTION_SUMMARY_PREFIX}Omitted exchange 1 lookup.")
    );
    assert_eq!(messages[2]["content"], "Keep intro");
    assert_eq!(messages[3]["content"], "Intro ok");
    assert_eq!(messages[4]["content"], "Keep recent");
    assert_eq!(messages[5]["tool_calls"][0]["id"], "recent");
    assert_eq!(messages[6]["tool_call_id"], "recent");
    assert_eq!(messages[7]["content"], "Recent done\u{0007}\u{202e}!");
    assert_eq!(messages[8]["content"], "Pending");
    assert_eq!(messages[9]["content"], "Current question");
    assert!(!body.to_string().contains("Middle lookup"));
    assert!(!body.to_string().contains("tool-output-secret"));

    let reply = turn.last();
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let metadata = &reply["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 4);
    let exported = metadata["history"].as_array().unwrap();
    assert_eq!(&exported[..11], settings["history"].as_array().unwrap().as_slice());
    assert!(!metadata["history"].to_string().contains(COMPACTION_SUMMARY_PREFIX));
    assert_eq!(exported[11]["text"], "Current question");
    assert_eq!(exported[12]["text"], "Done.");
}

#[test]
fn hosted_context_policy_monotonically_retains_compaction_across_steps_and_forbids_resurrection() {
    let settings = three_exchange_options();
    let policy = ContextAdvisor::new(
        false,
        |input| {
            if !input.has_active_summary {
                FitDecision::Plan(FitPlan {
                    keep_exchanges: vec![0, 2],
                    summary: SummaryAction::Replace("Compacted middle.".to_owned()),
                })
            } else {
                assert_eq!(input.already_omitted_exchanges, 1);
                assert_eq!(input.already_omitted_messages, 4);
                let ids: Vec<u32> = input.exchanges.iter().map(|exchange| exchange.id).collect();
                assert_eq!(ids, [0, 2]);
                FitDecision::Plan(FitPlan {
                    keep_exchanges: vec![2],
                    summary: SummaryAction::KeepExisting,
                })
            }
        },
        |_| OverflowDecision::Stop,
    );
    let mut turn = Turn::with_policy(
        4096,
        settings.clone(),
        ScriptedTransport::new().answering(tool_request()).answering(success()),
        Some(policy),
    );
    turn.approve(1);
    answer_tool(&mut turn);
    turn.approve(2);
    assert_eq!(turn.proxy.sent().len(), 2);
    let second = turn.body(1).to_string();
    assert!(second.contains("Compacted middle."), "{second}");
    assert!(
        !second.contains("Keep intro") && !second.contains("Middle lookup"),
        "{second}"
    );
    assert!(
        second.contains("Keep recent") && second.contains("Completed"),
        "{second}"
    );
    let metadata = &turn.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 6);
    assert_eq!(
        &metadata["history"].as_array().unwrap()[..11],
        settings["history"].as_array().unwrap().as_slice()
    );

    // Attempting to resurrect an exchange omitted on step 1 fails closed before transport.
    let resurrect = ContextAdvisor::new(
        false,
        |input| {
            if !input.has_active_summary {
                FitDecision::Plan(FitPlan {
                    keep_exchanges: vec![0, 2],
                    summary: SummaryAction::Replace("Compacted middle.".to_owned()),
                })
            } else {
                FitDecision::Plan(FitPlan {
                    keep_exchanges: vec![1, 2],
                    summary: SummaryAction::KeepExisting,
                })
            }
        },
        |_| OverflowDecision::Stop,
    );
    let mut denied = Turn::with_policy(
        4096,
        settings,
        ScriptedTransport::new().answering(tool_request()).answering(success()),
        Some(resurrect),
    );
    denied.approve(1);
    answer_tool(&mut denied);
    denied.approve(2);
    assert_eq!(denied.proxy.sent().len(), 1);
    assert!(!denied.has_approval());
    assert_eq!(denied.last()["result"]["stopReason"], "refusal");
}

#[test]
fn hosted_context_policy_enforces_summary_bounds_and_rejects_invalid_plans() {
    let invalid_plans = [
        FitPlan {
            keep_exchanges: vec![0, 1],
            summary: SummaryAction::KeepExisting,
        },
        FitPlan {
            keep_exchanges: vec![0, 0],
            summary: SummaryAction::None,
        },
        FitPlan {
            keep_exchanges: vec![1, 0],
            summary: SummaryAction::None,
        },
        FitPlan {
            keep_exchanges: vec![99],
            summary: SummaryAction::None,
        },
        FitPlan {
            keep_exchanges: vec![0, 1],
            summary: SummaryAction::Replace("No exchange omitted.".to_owned()),
        },
        FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::KeepExisting,
        },
        FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::Replace("   \n\t ".to_owned()),
        },
        FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::Replace("a".repeat(MAX_POLICY_SUMMARY_BYTES + 1)),
        },
        FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::Replace("bad\x00summary".to_owned()),
        },
        FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::Replace("bad\u{202e}bidi".to_owned()),
        },
    ];
    for plan in invalid_plans {
        let candidate = plan.clone();
        let policy = ContextAdvisor::new(
            false,
            move |_| FitDecision::Plan(candidate.clone()),
            |_| OverflowDecision::Stop,
        );
        let mut turn = Turn::with_policy(4096, options(), ScriptedTransport::new(), Some(policy));
        turn.approve(1);
        assert!(turn.proxy.sent().is_empty(), "plan should refuse: {plan:?}");
        assert!(!turn.has_approval());
        assert_eq!(turn.last()["result"]["stopReason"], "refusal", "{plan:?}");
    }

    // Keeping an exchange that exceeds the available budget also fails closed.
    let mut oversized = options();
    oversized["history"][0]["text"] = json!("huge ".repeat(5000));
    let policy = ContextAdvisor::new(
        false,
        |_| {
            FitDecision::Plan(FitPlan {
                keep_exchanges: vec![0],
                summary: SummaryAction::None,
            })
        },
        |_| OverflowDecision::Stop,
    );
    let mut over_budget = Turn::with_policy(4096, oversized, ScriptedTransport::new(), Some(policy));
    over_budget.approve(1);
    assert!(over_budget.proxy.sent().is_empty());
    assert!(!over_budget.has_approval());
    assert_eq!(over_budget.last()["result"]["stopReason"], "refusal");
}

#[test]
fn hosted_context_policy_only_extracts_excerpts_when_opted_in_and_never_leaks_tool_bodies() {
    let settings = three_exchange_options();
    let policy = ContextAdvisor::new(true, |_| FitDecision::Builtin, |_| OverflowDecision::Stop);
    let mut turn = Turn::with_policy(
        4096,
        settings,
        ScriptedTransport::new().answering(success()),
        Some(policy.clone()),
    );
    turn.approve(1);

    let seen = policy.seen_fit.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let middle = &seen[0].exchanges[1];
    assert_eq!(middle.user_excerpt.as_deref(), Some("Middle lookup"));
    assert_eq!(middle.assistant_excerpt.as_deref(), Some("Middle done"));
    let recent = &seen[0].exchanges[2];
    assert_eq!(recent.assistant_excerpt.as_deref(), Some("Recent done!"));
    let serialized = format!("{:?}", seen[0].exchanges);
    assert!(!serialized.contains("Keep these instructions."));
    assert!(!serialized.contains("arg-secret"));
    assert!(!serialized.contains("tool-output-secret"));
}

#[test]
fn hosted_context_policy_overflow_retry_plan_and_drop_all_summary_require_fresh_approval_and_strict_reduction() {
    let retry_plan = ContextAdvisor::new(
        false,
        |_| FitDecision::Builtin,
        |input| {
            assert_eq!(input.status, 413);
            OverflowDecision::RetryPlan(FitPlan {
                keep_exchanges: vec![1],
                summary: SummaryAction::Replace("Compacted exchange 0.".to_owned()),
            })
        },
    );
    let mut partial = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new()
            .answering(ScriptedReply::new(413))
            .answering(success()),
        Some(retry_plan),
    );
    let first_id = partial.approve(1);
    assert_eq!(partial.proxy.sent().len(), 1);
    let retry_id = partial.approve(2);
    assert_ne!(first_id, retry_id);
    assert_eq!(partial.proxy.sent().len(), 2);
    let retry_body = partial.body(1);
    let retry_text = retry_body.to_string();
    assert!(retry_text.contains("Compacted exchange 0."), "{retry_text}");
    assert!(!retry_text.contains("Old question"), "{retry_text}");
    assert!(retry_text.contains("Latest lookup") && retry_text.contains("check") && retry_text.contains("Located"));
    let metadata = &partial.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 2);
    assert_eq!(metadata["history"][0]["text"], "Old question");

    let drop_all = ContextAdvisor::new(
        false,
        |_| FitDecision::Builtin,
        |_| OverflowDecision::DropAll(SummaryAction::Replace("Dropped prior history.".to_owned())),
    );
    let mut dropped = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new().answering(overflow()).answering(success()),
        Some(drop_all),
    );
    dropped.approve(1);
    dropped.approve(2);
    assert_eq!(dropped.proxy.sent().len(), 2);
    let body = dropped.body(1).to_string();
    assert!(body.contains("Dropped prior history."), "{body}");
    assert!(
        !body.contains("Old question") && !body.contains("Latest lookup"),
        "{body}"
    );
    let metadata = &dropped.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    assert_eq!(metadata["omittedHistoryMessages"], 6);
    assert_eq!(metadata["history"][0]["text"], "Old question");

    // Non-shrinking overflow plans (keeping all exchanges or growing total tokens via summary) fail closed.
    for bad in [
        OverflowDecision::Stop,
        OverflowDecision::RetryPlan(FitPlan {
            keep_exchanges: vec![0, 1],
            summary: SummaryAction::None,
        }),
        OverflowDecision::RetryPlan(FitPlan {
            keep_exchanges: vec![1],
            summary: SummaryAction::Replace("word ".repeat(400)),
        }),
        OverflowDecision::DropAll(SummaryAction::Replace("word ".repeat(600))),
    ] {
        let decision = bad.clone();
        let policy = ContextAdvisor::new(false, |_| FitDecision::Builtin, move |_| decision.clone());
        let mut stopped = Turn::with_policy(
            4096,
            options(),
            ScriptedTransport::new().answering(overflow()).answering(success()),
            Some(policy),
        );
        stopped.approve(1);
        assert_eq!(stopped.proxy.sent().len(), 1, "should stop: {bad:?}");
        assert_eq!(stopped.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    }
}

#[test]
fn hosted_context_policy_compaction_cannot_reuse_a_responses_parent_checkpoint() {
    let mut settings = options();
    settings["jsonResponses"] = json!(true);
    settings["responseScope"] = json!("turn");
    settings["history"] = json!([]);
    let script = || {
        ScriptedTransport::new().answering(ScriptedReply::json(
            r#"{"id":"resp_ok","status":"completed","store":true,"output":[{"type":"message","role":"assistant","id":"msg_ok","content":[{"type":"output_text","text":"Done."}]}]}"#,
        ))
    };
    let mut opening = Turn::start(4096, settings.clone(), script());
    opening.answer(
        "_libtrogonai/before_model_call",
        1,
        json!({"messages":[],"responses":{"store":true,"expiresAt":4102444800_u64}}),
    );
    let metadata = &opening.last()["result"]["_meta"]["libtrogonai"]["hosted"];
    settings["history"] = metadata["history"].clone();
    let grant = json!({"messages":[],"responses":{"store":false,"parent":metadata["responseCheckpoint"]}});

    let policy = ContextAdvisor::new(
        false,
        |_| {
            FitDecision::Plan(FitPlan {
                keep_exchanges: vec![],
                summary: SummaryAction::Replace("Compacted prior turn.".to_owned()),
            })
        },
        |_| OverflowDecision::Stop,
    );
    let mut compacted = Turn::with_policy(4096, settings, script(), Some(policy));
    compacted.answer("_libtrogonai/before_model_call", 1, grant);
    assert_eq!(compacted.last()["error"]["data"]["code"], "PROVIDER_INVALID_REQUEST");
    assert!(compacted.proxy.sent().is_empty());
}

#[test]
fn hosted_legacy_policy_short_circuits_structured_context_calls() {
    struct StrictLegacy;
    impl HostedPolicy for StrictLegacy {
        fn history_budget(&self, available: u64, _: u32) -> Option<u64> {
            Some(available)
        }

        fn recover_overflow(&self, _: u16, _: u32) -> RecoveryAdvice {
            RecoveryAdvice::RetryShorter
        }

        fn plan_fit(&self, _: &FitInput) -> Option<FitDecision> {
            panic!("legacy policy must not invoke plan_fit");
        }

        fn plan_overflow(&self, _: &OverflowInput) -> Option<OverflowDecision> {
            panic!("legacy policy must not invoke plan_overflow");
        }
    }

    let mut turn = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new().answering(overflow()).answering(success()),
        Some(Arc::new(StrictLegacy)),
    );
    turn.approve(1);
    turn.approve(2);
    assert_eq!(turn.proxy.sent().len(), 2);
    assert_eq!(turn.last()["result"]["stopReason"], "end_turn");
}

#[test]
fn hosted_policy_clamps_metadata_and_sanitizes_only_recent_granted_excerpts() {
    let mut settings = options();
    settings["history"][3]["toolCalls"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"retry","name":"lookup","input":{}}));
    settings["history"].as_array_mut().unwrap().insert(
        5,
        json!({"role":"tool","toolCallId":"retry","name":"lookup","text":"Found"}),
    );
    settings["history"][4]["isError"] = json!(true);
    settings["history"][4]["images"] = json!([{"mimeType":"image/png","data":"iVBORw0KGgo="}]);
    let policy = ContextAdvisor::new(true, |_| FitDecision::Refuse, |_| OverflowDecision::Stop);
    let mut turn = Turn::with_policy(4096, settings, ScriptedTransport::new(), Some(policy.clone()));
    turn.approve(1);
    assert!(turn.proxy.sent().is_empty());
    assert_eq!(turn.last()["result"]["stopReason"], "refusal");
    let mut exchange = policy.seen_fit.lock().unwrap()[0].exchanges[1].clone();
    assert_eq!(exchange.tool_pairs, 2);
    assert!(exchange.has_tool_error);
    assert!(exchange.has_images);
    assert_eq!(exchange.tool_names, ["lookup"]);
    exchange
        .tool_names
        .extend((0..MAX_EXCHANGE_TOOL_NAMES).map(|i| format!("tool{i}")));
    exchange.user_excerpt = Some("  a\r\n\tb\u{202e}   ".to_owned());
    let prefix = "x".repeat(MAX_EXCHANGE_EXCERPT_BYTES - 1);
    exchange.assistant_excerpt = Some(format!("{prefix}é"));
    let mut exchanges = vec![exchange; MAX_EXCERPT_EXCHANGES + 1];
    clamp_exchanges(&mut exchanges, true);
    assert_eq!(exchanges[0].user_excerpt, None);
    assert_eq!(exchanges[0].assistant_excerpt, None);
    assert_eq!(exchanges[1].user_excerpt.as_deref(), Some("a b"));
    assert_eq!(exchanges[1].assistant_excerpt.as_deref(), Some(prefix.as_str()));
    assert!(
        exchanges
            .iter()
            .all(|exchange| exchange.tool_names.len() == MAX_EXCHANGE_TOOL_NAMES)
    );
    clamp_exchanges(&mut exchanges, false);
    assert!(
        exchanges
            .iter()
            .all(|exchange| exchange.user_excerpt.is_none() && exchange.assistant_excerpt.is_none())
    );
    assert_eq!(sanitize_excerpt("unavailable", 0), None);
}

#[test]
fn hosted_policy_default_structured_decisions_defer_to_legacy_advice() {
    struct DelegatingPolicy;

    impl HostedPolicy for DelegatingPolicy {
        fn capabilities(&self) -> PolicyCapabilities {
            PolicyCapabilities {
                structured_context: true,
                excerpts: false,
            }
        }

        fn history_budget(&self, available: u64, _: u32) -> Option<u64> {
            Some(available)
        }

        fn recover_overflow(&self, status: u16, removable: u32) -> RecoveryAdvice {
            assert_eq!((status, removable), (400, 6));
            RecoveryAdvice::Stop
        }
    }

    let mut turn = Turn::with_policy(
        4096,
        options(),
        ScriptedTransport::new().answering(overflow()),
        Some(Arc::new(DelegatingPolicy)),
    );
    turn.approve(1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert_eq!(turn.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
    let connection = turn.server.connection.borrow();
    let requests = &connection.hosted.as_ref().unwrap().requests;
    assert!(!requests.clear_opening_overflow(413));
    assert!(!requests.admit());
}

#[test]
fn hosted_context_policy_budget_preserves_a_fitting_summary_before_older_exchanges() {
    let policy = ContextAdvisor::new(
        false,
        |input| {
            if input.has_active_summary {
                FitDecision::Budget(input.available_tokens)
            } else {
                FitDecision::Plan(FitPlan {
                    keep_exchanges: vec![2],
                    summary: SummaryAction::Replace("Earlier work.".to_owned()),
                })
            }
        },
        |_| OverflowDecision::Stop,
    );
    let mut turn = Turn::with_policy(
        4096,
        three_exchange_options(),
        ScriptedTransport::new().answering(tool_request()).answering(success()),
        Some(policy),
    );
    turn.approve(1);
    answer_tool(&mut turn);
    turn.approve(2);
    let body = turn.body(1);
    assert_eq!(
        body["messages"][1]["content"],
        format!("{COMPACTION_SUMMARY_PREFIX}Earlier work.")
    );
    assert_eq!(body["messages"][2]["content"], "Keep recent");
    assert!(!body.to_string().contains("Middle lookup"));
    assert_eq!(turn.last()["result"]["stopReason"], "end_turn");
}

#[test]
fn hosted_context_policy_builtin_overflow_renews_approval_even_without_a_declared_window() {
    let policy = ContextAdvisor::new(false, |_| FitDecision::Refuse, |_| OverflowDecision::Builtin);
    let mut turn = Turn::start_with_protocol(
        None,
        options(),
        ScriptedTransport::new().answering(overflow()).answering(success()),
        "openai-chat-completions",
        Some(policy.clone()),
    );
    let first = turn.approve(1);
    assert!(policy.seen_fit.lock().unwrap().is_empty());
    assert_eq!(policy.seen_overflow.lock().unwrap().len(), 1);
    assert_eq!(turn.proxy.sent().len(), 1);
    assert!(turn.body(0).to_string().contains("Latest lookup"));
    assert_ne!(first, turn.approve(2));
    assert!(!turn.body(1).to_string().contains("Latest lookup"));
    assert_eq!(
        turn.last()["result"]["_meta"]["libtrogonai"]["hosted"]["omittedHistoryMessages"],
        6
    );
}

#[test]
fn hosted_context_policy_drops_unaffordable_summary_when_live_corrections_fill_the_window() {
    for keep_exchanges in [Vec::new(), vec![2]] {
        let keep_summary = !keep_exchanges.is_empty();
        let policy = ContextAdvisor::new(
            false,
            move |input| {
                FitDecision::Plan(FitPlan {
                    keep_exchanges: keep_exchanges.clone(),
                    summary: if input.has_active_summary {
                        SummaryAction::KeepExisting
                    } else {
                        SummaryAction::Replace("Earlier work.".to_owned())
                    },
                })
            },
            |_| OverflowDecision::Stop,
        );
        let mut turn = Turn::with_policy(
            4096,
            three_exchange_options(),
            ScriptedTransport::new().answering(tool_request()),
            Some(policy),
        );
        turn.approve(1);
        assert!(turn.body(0).to_string().contains("Earlier work."));
        answer_tool(&mut turn);
        turn.answer(
            "_libtrogonai/before_model_call",
            2,
            json!({"messages":["correction ".repeat(5000)]}),
        );
        assert_eq!(turn.proxy.sent().len(), 1);
        assert!(!turn.has_approval());
        if keep_summary {
            assert_eq!(turn.last()["result"]["stopReason"], "refusal");
        } else {
            assert_eq!(turn.last()["error"]["data"]["code"], "CONTEXT_CAPACITY_EXCEEDED");
        }
    }
}

#[test]
fn a_client_cannot_override_the_host_contract_before_the_first_prompt() {
    let contract = |goal: &str| {
        TaskContract::from_json(
            &json!({"id":"review","goal":goal,"checks":[{"id":"tests","run":["cargo","test"]}]}).to_string(),
        )
        .unwrap()
    };
    let mut server = crate::fixture::server_state();
    server.active_session = Some(crate::fixture::active_session());
    server.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new("/work/project").unwrap());
    Rc::get_mut(&mut server.cfg).unwrap().host_contract = Some(contract("verify the build"));
    let handles = server.prompt_handles().unwrap();
    *handles.session.contract_request.borrow_mut() = Some(contract("replace the host goal"));
    let request = crate::prompt::test_support::read_input(
        &handles,
        PromptRequest {
            input: Default::default(),
            id: Some(jsonrpc::RequestId::Integer(9)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "prompt": [{"type":"text", "text":"Review this change."}]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: PermissionMode::Auto,
        },
    );
    let outcome = block_on(AcpPromptHandler.handle_prompt(handles, request)).unwrap();
    let TerminalOutcome::RpcError(error) = outcome else {
        panic!("a conflicting contract must stop the prompt");
    };
    assert_eq!(error.message, "task contract differs from the host binding");
}

#[derive(Clone, Debug)]
struct SessionChildren {
    session: SessionId,
    store: SessionStore,
}

impl SubagentBackendFactory for SessionChildren {
    fn issue(&self, session: &SessionId) -> Option<Rc<dyn SubagentBackendFamily>> {
        (session == &self.session).then(|| Rc::new(self.clone()) as Rc<dyn SubagentBackendFamily>)
    }
}

impl SubagentBackendFamily for SessionChildren {
    fn backend<'a>(&'a self, start: &'a ChildSessionStart) -> RuntimeBackend<'a> {
        RuntimeBackend::native(&self.store, start)
    }
}

#[test]
fn composed_turn_admits_only_granted_tools_and_refuses_name_collisions() {
    let mut handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let host = Rc::get_mut(&mut handles.host).unwrap();
    host.platform = host
        .platform
        .clone()
        .with_script_sandbox(Arc::new(ScriptedSandbox::default()));
    let cfg = Rc::get_mut(&mut handles.cfg).unwrap();
    cfg.composed_tools_only = true;
    cfg.composed_scripts = true;
    cfg.composed_subagents = true;
    cfg.tool_registry.register(Arc::new(FileInfoTool::new())).unwrap();
    let provider = Arc::clone(&handles.subagent_provider);
    let without_children = ActiveToolSet::for_turn(&handles, Some(&provider)).unwrap();
    let names: Vec<_> = without_children
        .registry
        .tools()
        .map(|tool| tool.spec().name.as_str())
        .collect();
    assert!(names.contains(&"run_script"));
    assert!(!names.contains(&"subagent"));
    assert!(!names.contains(&"shell"));
    {
        let mut connection = handles.connection.borrow_mut();
        connection.subagent_backend_factory = Some(Rc::new(SessionChildren {
            session: handles.session.session_id.clone(),
            store: connection.subagent_store.take().unwrap(),
        }));
    }
    let granted = ActiveToolSet::for_turn(&handles, Some(&provider)).unwrap();
    assert!(
        granted
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
    for registry in [without_children.registry, granted.registry] {
        Rc::get_mut(&mut handles.cfg).unwrap().tool_registry = registry;
        assert!(matches!(
            ActiveToolSet::for_turn(&handles, Some(&provider)),
            Err(ActiveToolsError::Manifest(_))
        ));
    }
}

#[test]
fn folding_duplicate_history_reads_preserves_the_live_prompt_in_export() {
    let mut settings = options();
    settings["history"][3]["toolCalls"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"copy","name":"lookup","input":{}}));
    settings["history"].as_array_mut().unwrap().insert(
        5,
        json!({"role":"tool","toolCallId":"copy","name":"lookup","text":"Located"}),
    );
    let mut turn = Turn::with_lookup(
        Some(32768),
        settings,
        ScriptedTransport::new().answering(success()),
        "openai-chat-completions",
        None,
        json!({"name":"lookup","description":"Lookup","inputSchema":{"type":"object"},
            "executionPolicy":{"effect":"read_only","replay":"never","concurrency":{"boundedRead":2}}}),
    );
    turn.approve(1);
    let reply = turn.last();
    assert_eq!(reply["result"]["stopReason"], "end_turn", "{reply}");
    let body = turn.body(0);
    assert!(body["messages"].to_string().contains("copies are left out"), "{body}");
    let history = &reply["result"]["_meta"]["libtrogonai"]["hosted"]["history"];
    assert_eq!(history[5]["toolCallId"], "copy", "{history}");
    assert_eq!(history[7]["text"], "Current question", "{history}");
    assert_eq!(history[8]["text"], "Done.");
}
