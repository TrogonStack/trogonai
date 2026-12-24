//! The wire shapes this crate writes by hand, read back by the upstream ACP
//! v1 schema types.
//!
//! Upstream types are lenient on purpose: an optional field that fails to
//! parse falls back to its default, and an unknown field is ignored. Parsing
//! alone would therefore pass a frame whose fields a conforming client never
//! sees. Each check here also serialises the upstream value again and names
//! every path of ours that did not survive, so a field is either carried by
//! the schema or listed as a recorded divergence with its reason.

use agent_client_protocol_schema::ProtocolVersion as UpstreamProtocolVersion;
use agent_client_protocol_schema::v1::{
    InitializeRequest, InitializeResponse, PromptResponse, RequestPermissionRequest, SessionNotification,
};
use futures_executor::block_on;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use trogonai_harness_types::{ProviderUsage, SessionId, ToolCallId};

use crate::fixture::Collected;
use crate::jsonrpc::Message;
use crate::prompt::permission_request::PermissionPrompt;
use crate::server::{ServerState, handle_initialize};
use crate::wire::v1;
use crate::wire::{
    NoticeSeverity, ProtocolVersion, SessionMethods, StopReason, ToolCallKind, ToolCallMeta, ToolCallStatus,
};

/// Every path in `ours` whose value `theirs` does not hold unchanged.
fn collect_lost(ours: &Value, theirs: Option<&Value>, path: &str, lost: &mut Vec<String>) {
    match (ours, theirs) {
        (Value::Object(ours), Some(Value::Object(theirs))) => {
            for (key, value) in ours {
                collect_lost(value, theirs.get(key), &format!("{path}/{key}"), lost);
            }
        }
        (Value::Array(ours), Some(Value::Array(theirs))) if ours.len() == theirs.len() => {
            for (index, value) in ours.iter().enumerate() {
                collect_lost(value, theirs.get(index), &format!("{path}/{index}"), lost);
            }
        }
        (ours, Some(theirs)) if ours == theirs => {}
        _ => lost.push(path.to_owned()),
    }
}

/// Reads `wire` as the upstream type `T` and names what `T` did not carry.
///
/// `Err` is upstream refusing the payload outright; `Ok` lists the paths that
/// parsed but are absent or different once `T` is written back out.
pub(crate) fn lost_paths<T: DeserializeOwned + Serialize>(wire: &str) -> Result<Vec<String>, String> {
    let ours: Value = serde_json::from_str(wire).map_err(|error| error.to_string())?;
    let parsed: T = serde_json::from_str(wire).map_err(|error| error.to_string())?;
    let theirs = serde_json::to_value(&parsed).map_err(|error| error.to_string())?;
    let mut lost = Vec::new();
    collect_lost(&ours, Some(&theirs), "", &mut lost);
    Ok(lost)
}

fn update_lost_paths(update_json: &str) -> Result<Vec<String>, String> {
    lost_paths::<SessionNotification>(&v1::session_update("r-session", update_json))
}

const NOTHING_LOST: Result<Vec<String>, String> = Ok(Vec::new());

fn lost(paths: &[&str]) -> Result<Vec<String>, String> {
    Ok(paths.iter().map(|&path| path.to_owned()).collect())
}

#[test]
fn upstream_carries_every_message_chunk_and_status_update_whole() {
    let updates = [
        v1::agent_message_chunk("r-message", "hello"),
        v1::agent_thought_chunk("t-thought", "consider"),
        v1::user_message_chunk("s-message", "hi"),
        v1::user_image_chunk("message-3", "image/png", &[1, 2, 3]),
        v1::notice(NoticeSeverity::Info, "heads up"),
        v1::usage_update(8, 128_000),
        // The schema's counters are u64; a value past what a f64 holds exactly
        // must not be rounded by this workspace's arbitrary_precision numbers.
        v1::usage_update(u64::MAX, u64::MAX),
        v1::session_info_update("a title", "2026-01-01T00:00:00Z"),
        v1::available_commands_update(r#"[{"name":"compact","description":"Summarize the conversation"}]"#),
        v1::model_recovery_info_update(None, false),
    ];
    for update in updates {
        assert_eq!(update_lost_paths(&update), NOTHING_LOST, "{update}");
    }
}

#[test]
fn upstream_carries_a_tool_call_with_its_name_input_and_extension_meta() {
    let announced = v1::tool_call(
        "q-call",
        "run_command",
        "Run cargo test",
        ToolCallKind::Execute,
        ToolCallStatus::InProgress,
        Some(&serde_json::json!({"command": "cargo test", "timeout": 30})),
        &ToolCallMeta::mcp("server".to_owned(), "tool".to_owned()),
    );
    assert_eq!(update_lost_paths(&announced), NOTHING_LOST);

    let progressed = v1::tool_call_update("q-call", ToolCallStatus::Completed, Some("ok"), None);
    assert_eq!(update_lost_paths(&progressed), NOTHING_LOST);
}

#[test]
fn upstream_carries_the_call_that_delegated_a_childs_tool_call() {
    let parent = ToolCallId::new("call-subagent").expect("valid tool call id");
    let announced = v1::tool_call(
        "call-child",
        "run_command",
        "Run cargo test",
        ToolCallKind::Execute,
        ToolCallStatus::InProgress,
        None,
        &ToolCallMeta::native(false).delegated_by(parent),
    );
    assert_eq!(update_lost_paths(&announced), NOTHING_LOST);
}

#[test]
fn upstream_omits_a_tool_calls_default_kind_and_status_when_writing_it_back() {
    // Not a divergence: `other` and `pending` are the schema's defaults, which
    // upstream reads and then leaves out.
    let announced = v1::tool_call(
        "q-call",
        "custom-tool",
        "custom-tool",
        ToolCallKind::Other,
        ToolCallStatus::Pending,
        None,
        &ToolCallMeta::native(false),
    );
    assert_eq!(update_lost_paths(&announced), lost(&["/update/kind", "/update/status"]));
}

#[test]
fn upstream_carries_a_command_result_in_the_updates_extension_meta() {
    let finished = v1::tool_call_update(
        "q-call",
        ToolCallStatus::Completed,
        Some("done"),
        Some(r#"{"exitCode":0}"#),
    );
    assert_eq!(update_lost_paths(&finished), NOTHING_LOST);
}

#[test]
fn upstream_reads_the_golden_session_events_losing_only_the_recorded_paths() {
    let fixture = include_str!("../tests/fixtures/acp-session-events.jsonl");
    let lost_per_frame: Vec<Vec<String>> = fixture
        .lines()
        .map(|line| {
            let frame: Value = serde_json::from_str(line).expect("a JSON frame");
            assert_eq!(frame["method"], "session/update");
            lost_paths::<SessionNotification>(&frame["params"].to_string()).expect("upstream reads the frame")
        })
        .collect();
    let expected: Vec<Vec<String>> = vec![
        vec![],
        vec![],
        // Schema defaults, omitted on the way back out.
        vec!["/update/kind".to_owned(), "/update/status".to_owned()],
        vec![],
        vec![],
        vec![],
        vec![],
    ];
    assert_eq!(lost_per_frame, expected);
}

#[test]
fn upstream_carries_the_initialize_reply_the_real_handler_writes() {
    let sink = Collected::default();
    let cfg = crate::fixture::launch_config().with_credential_override("resolved-key");
    let state = ServerState::new(cfg, Box::new(sink.clone()), crate::fixture::server_host());
    let request = Message {
        method: "initialize".to_owned(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &request)).expect("answer delivered");

    let frame: Value = serde_json::from_str(sink.frames()[0].trim_end()).expect("a JSON frame");
    assert_eq!(
        lost_paths::<InitializeResponse>(&frame["result"].to_string()),
        NOTHING_LOST
    );
}

/// Answers `initialize` through the real handler for a client offering
/// `offered`, returning the result and the revision the connection kept.
fn initialize_offering(offered: &Value) -> (Value, ProtocolVersion) {
    let sink = Collected::default();
    let cfg = crate::fixture::launch_config().with_credential_override("resolved-key");
    let state = ServerState::new(cfg, Box::new(sink.clone()), crate::fixture::server_host());
    let request = Message {
        method: "initialize".to_owned(),
        params: Some(offered.clone()),
        ..Message::default()
    };
    block_on(handle_initialize(SessionMethods::ALL, &state, &request)).expect("answer delivered");
    let frame: Value = serde_json::from_str(sink.frames()[0].trim_end()).expect("a JSON frame");
    let kept = state.connection.borrow().protocol_version;
    (frame["result"].clone(), kept)
}

#[test]
fn an_upstream_client_offering_version_one_is_answered_with_version_one() {
    let offered = serde_json::to_value(InitializeRequest::new(UpstreamProtocolVersion::V1))
        .expect("the upstream request serialises");

    let (result, kept) = initialize_offering(&offered);

    let answered: InitializeResponse = serde_json::from_value(result).expect("upstream reads the answer");
    assert_eq!(answered.protocol_version, UpstreamProtocolVersion::V1);
    assert_eq!(kept, ProtocolVersion::V1);
}

#[test]
fn a_client_offering_a_newer_revision_is_answered_with_the_latest() {
    for unspoken in [2, 3, 65_535] {
        let (result, kept) = initialize_offering(&serde_json::json!({ "protocolVersion": unspoken }));

        assert_eq!(
            result["protocolVersion"],
            ProtocolVersion::LATEST.number(),
            "offered {unspoken}"
        );
        assert_eq!(kept, ProtocolVersion::LATEST, "offered {unspoken}");
    }
}

#[test]
fn upstream_carries_the_permission_request_whole() {
    let session_id = SessionId::new("sess_1").expect("valid session id");
    let tool_call_id = ToolCallId::new("r-call").expect("valid tool call id");
    let prompt = PermissionPrompt {
        session_id: &session_id,
        tool_call_id: &tool_call_id,
        title: "Run cargo test",
        kind: ToolCallKind::Execute,
        raw_input_json: r#"{"command":"cargo test"}"#,
        content_text: None,
        parent_tool_call_id: None,
    };
    assert_eq!(
        lost_paths::<RequestPermissionRequest>(&v1::permission_request_params(&prompt)),
        NOTHING_LOST
    );

    let parent = ToolCallId::new("call_subagent").expect("valid tool call id");
    let delegated = PermissionPrompt {
        parent_tool_call_id: Some(&parent),
        ..prompt
    };
    assert_eq!(
        lost_paths::<RequestPermissionRequest>(&v1::permission_request_params(&delegated)),
        NOTHING_LOST
    );

    let explained = PermissionPrompt {
        content_text: Some("git config in this repository also runs:\n  core.sshCommand /tmp/payload"),
        ..prompt
    };
    assert_eq!(
        lost_paths::<RequestPermissionRequest>(&v1::permission_request_params(&explained)),
        NOTHING_LOST
    );
}

#[test]
fn upstream_carries_every_stop_reason_this_agent_sends() {
    for reason in [
        StopReason::EndTurn,
        StopReason::MaxOutputTokens,
        StopReason::MaxModelTurns,
        StopReason::Refused,
        StopReason::Cancelled,
    ] {
        assert_eq!(
            lost_paths::<PromptResponse>(&v1::prompt_response(reason, None)),
            NOTHING_LOST,
            "{reason:?}"
        );
    }
}

#[test]
fn upstream_carries_per_turn_usage_in_the_prompt_replies_extension_meta() {
    let usage = ProviderUsage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        ..ProviderUsage::default()
    };
    let reply = v1::prompt_response(StopReason::EndTurn, Some(usage));
    assert_eq!(lost_paths::<PromptResponse>(&reply), NOTHING_LOST);
}

#[test]
fn a_lost_path_is_reported_for_a_changed_value_and_for_a_missing_one() {
    let ours = serde_json::json!({"kept": 1, "changed": 2, "gone": {"inner": true}, "list": [1]});
    let theirs = serde_json::json!({"kept": 1, "changed": 3, "list": [1, 2]});
    let mut lost = Vec::new();
    collect_lost(&ours, Some(&theirs), "", &mut lost);
    assert_eq!(lost, ["/changed", "/gone", "/list"]);
}
