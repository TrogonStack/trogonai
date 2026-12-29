use super::*;
use crate::fixture::{Collected, server_host};
use crate::prompt_seam::{NoPromptHandler, PromptHandler, TerminalOutcome};
use crate::schema_conformance_tests::lost_paths;
use crate::server::dispatch;
use crate::session_backend::SessionBackend;
use crate::wasm_sessions::WasmSessionStore;
use crate::wire::StopReason;
use agent_client_protocol_schema::v2 as schema;
use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::memory::OfflineTransport;

fn route() -> HostedRoute {
    let registry = Registry::parse_json(&json!({"localproxy":{
        "protocol":"openai-chat-completions","base_url":"http://127.0.0.1:8123/v1",
        "auth":{"type":"bearer","env":"TROGONAI_HOSTED_PROXY_KEY"},
        "model_metadata":{"hosted-model":{"context_window":128000,"max_output_tokens":4096,"supports_tool_use":true}}
    }}).to_string()).expect("registry");
    HostedRoute::new(registry, Credential::new("test-only").expect("fixture")).expect("route")
}

fn assert_bounded_reads(init: &Value) {
    assert!(
        init["_meta"]["libtrogonai"]["hosted"]["features"]
            .as_array()
            .expect("features")
            .contains(&json!("boundedReads"))
    );
}

fn initialize_v1(policy: Option<Value>) -> Arc<HostedTurn> {
    let mut tool = json!({"name":"lookup","description":"Read","inputSchema":{"type":"object"}});
    if let Some(policy) = policy {
        tool["executionPolicy"] = policy;
    }
    let request = jsonrpc::parse_message(
        &serde_json::to_vec(&json!({
            "jsonrpc":"2.0","id":1,"method":"initialize","params":{
                "protocolVersion":1,"clientCapabilities":{"_meta":{"libtrogonai":{
                    "instructions":"","tools":[tool],"hosted":{"version":1,"maxSteps":1}
                }}}
            }
        }))
        .expect("frame"),
    )
    .expect("initialize");
    let frames = Collected::default();
    let mut state = route().server(OfflineTransport, Box::new(frames.clone()), server_host());
    let backend: Rc<dyn SessionBackend<_>> = Rc::new(WasmSessionBackend::new(VolatileStore::default()));
    let handler: Rc<dyn PromptHandler<_>> = Rc::new(NoPromptHandler);
    block_on(dispatch(&mut state, &request, &backend, &handler)).expect("delivered");
    let frame: Value = serde_json::from_str(&frames.frames()[0]).expect("reply");
    assert_eq!(frame["result"]["protocolVersion"], 1, "{frame}");
    assert_bounded_reads(&frame["result"]);
    state.connection.borrow().hosted.clone().expect("turn")
}

#[test]
fn hosted_v1_bounded_reads_fence_duplicates_and_lost_callbacks_without_reconcile_tools() {
    use trogonai_harness_types::ToolCallId;

    for policy in [
        json!({"effect":"read_only","replay":"idempotent"}),
        json!({"effect":"read_only","replay":"never","concurrency":{"boundedRead":2}}),
    ] {
        let turn = initialize_v1(Some(policy));
        let tools = turn.tool_state.as_ref().expect("bounded read receipts");
        let calls = ["first", "second", "third"].map(|id| {
            ToolCall::local(
                ToolCallId::from_static(id),
                ToolName::from_static("lookup"),
                "{}".into(),
            )
        });
        tools.begin_batch(&calls, &turn.exclusive_tools);
        let dispatch = |index: usize| tools.dispatch(&calls[index].id, &calls[index].name);
        let first = dispatch(0).expect("first");
        assert!(dispatch(0).is_none());
        let second = dispatch(1).expect("parallel sibling");
        drop(first);
        second.settle(false, false);
        assert!(dispatch(2).is_none());
        let TerminalOutcome::RpcError(error) = turn.finish(TerminalOutcome::StopReason(StopReason::EndTurn)) else {
            panic!("lost callback must require reconciliation");
        };
        let data = error.data.expect("receipts").to_value();
        assert_eq!(data["toolCallId"], "first");
        assert_eq!(data["toolBatches"][0][0]["outcome"], "unknown");
        assert_eq!(data["toolBatches"][0][1]["outcome"], "succeeded");
    }
}

#[test]
fn hosted_v1_serial_tools_preserve_the_legacy_response_without_reconcile_tools() {
    for policy in [
        None,
        Some(json!({"effect":"read_only","replay":"idempotent","concurrency":"serial"})),
    ] {
        let turn = initialize_v1(policy);
        assert!(matches!(
            turn.finish(TerminalOutcome::StopReason(StopReason::EndTurn)),
            TerminalOutcome::StopReason(StopReason::EndTurn)
        ));
    }
}

#[test]
fn hosted_v2_negotiates_the_isolated_backend_and_preserves_the_upstream_schema() {
    let route = route();
    let frames = Collected::default();
    let mut state = route.server(OfflineTransport, Box::new(frames.clone()), server_host());
    let outside = VolatileStore::default();
    let backend: Rc<dyn SessionBackend<_>> = Rc::new(WasmSessionBackend::new(outside.clone()));
    let handler: Rc<dyn PromptHandler<_>> = Rc::new(NoPromptHandler);
    let mut call = |method: &str, params: Value| {
        let request = jsonrpc::parse_message(
            &serde_json::to_vec(&json!({
                "jsonrpc":"2.0","id":1,"method":method,"params":params
            }))
            .expect("frame"),
        )
        .expect("request");
        block_on(dispatch(&mut state, &request, &backend, &handler)).expect("delivered");
        let frame: Value = serde_json::from_str(frames.frames().last().expect("reply")).expect("JSON");
        assert!(frame.get("error").is_none(), "{frame}");
        frame["result"].clone()
    };
    let init = call(
        "initialize",
        json!({
            "protocolVersion":3,"info":{"name":"host","version":"1"},
            "capabilities":{"_meta":{"libtrogonai":{
                "instructions":"Be precise.","tools":[],"hosted":{"version":1,"maxSteps":1}
            }}}
        }),
    );
    assert_eq!(init["protocolVersion"], 2);
    assert_bounded_reads(&init);
    assert_eq!(init["_meta"]["libtrogonai"]["hosted"]["version"], 1);
    assert_eq!(lost_paths::<schema::InitializeResponse>(&init.to_string()), Ok(vec![]));
    let session = call(
        "session/new",
        serde_json::to_value(schema::NewSessionRequest::new("/")).expect("new"),
    );
    assert_eq!(
        lost_paths::<schema::NewSessionResponse>(&session.to_string()),
        Ok(vec![])
    );
    assert!(block_on(outside.list()).expect("outside store").is_empty());
    let list = call("session/list", json!({}));
    assert_eq!(list["sessions"][0]["sessionId"], session["sessionId"]);
    assert_eq!(
        lost_paths::<schema::ListSessionsResponse>(&list.to_string()),
        Ok(vec![])
    );
    call("session/close", session.clone());
    let resumed = call("session/resume", session);
    assert_eq!(
        lost_paths::<schema::ResumeSessionResponse>(&resumed.to_string()),
        Ok(vec![])
    );
}

#[test]
fn hosted_v2_bounds_terminal_metadata_and_keeps_usage_and_the_actual_stop_reason() {
    use crate::prompt_lifecycle::PromptAnswer;
    use crate::server::SharedWriter;
    use crate::wire::v2::TurnState;
    use trogonai_harness_types::ProviderUsage;

    let frames = Collected::default();
    let answer = PromptAnswer::Report {
        session_id: "local-session".to_owned(),
        message_id: "accepted".to_owned(),
        state: TurnState::Ended {
            reason: StopReason::MaxModelTurns,
            usage: Some(ProviderUsage {
                input_tokens: Some(9),
                output_tokens: Some(5),
                ..Default::default()
            }),
        },
    };
    let metadata = json!({"history":["x".repeat(jsonrpc::FRAME_RESOURCE_BYTE_LIMIT)],"toolBatches":[["terminal"]]});
    answer
        .publish_with_hosted(&SharedWriter::new(Box::new(frames.clone())), None, Some(metadata))
        .expect("published");
    let frame = &frames.frames()[0];
    assert!(frame.len() < jsonrpc::FRAME_RESOURCE_BYTE_LIMIT);
    let sent: Value = serde_json::from_str(frame).expect("frame");
    assert_eq!(
        lost_paths::<schema::UpdateSessionNotification>(&sent["params"].to_string()),
        Ok(vec![])
    );
    let update = &sent["params"]["update"];
    assert_eq!(update["stopReason"], "max_turn_requests");
    assert_eq!(update["_meta"]["trogonai/usage"]["outputTokens"], 5);
    let meta = &update["_meta"]["libtrogonai/hosted"];
    assert_eq!(meta["historyUnavailable"], "frame_limit");
    assert_eq!(meta["toolBatches"], json!([["terminal"]]));
}
