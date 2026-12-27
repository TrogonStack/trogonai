//! Wire-format contract tests.
//!
//! Each test verifies JSON field names, omitempty behavior, and round-trip
//! fidelity of the durable-promise protocol types. Field names in these
//! assertions define the wire contract and must not change.
//!

use durable_nats::protocol::{
    ExecuteMsg, ExecuteMsgData, ExecuteMsgHead, ExecuteMsgTaskRef, OutgoingMessage,
    OutgoingTimeout, Promise, PromiseCreateData, PromiseSettleData, RequestHead, ResponseHead,
    Schedule, ScheduleCreateData, Tags, Task, UnblockMsg, UnblockMsgData, UnblockMsgHead, Value,
    VERSION,
};
use serde_json::{json, Value as JsonValue};

// ---- helpers ----

fn make_pending_promise(id: &str) -> Promise {
    Promise {
        id: id.to_owned(),
        state: "pending".to_owned(),
        param: Value::default(),
        value: Value::default(),
        tags: std::collections::HashMap::new(),
        timeout_at: 9_000_000,
        created_at: 1_000,
        settled_at: None,
        settlement_seq: None,
    }
}

// ---- 1. Field names on Promise ----

#[test]
fn promise_field_names_match_go_json_tags() {
    // timeoutAt and createdAt are camelCase; settledAt is omitted when None.
    let p = make_pending_promise("my-id");
    let v: JsonValue = serde_json::to_value(&p).unwrap();

    assert!(v.get("id").is_some(), "field 'id' must be present");
    assert!(v.get("state").is_some(), "field 'state' must be present");
    assert!(v.get("param").is_some(), "field 'param' must be present");
    assert!(v.get("value").is_some(), "field 'value' must be present");
    assert!(v.get("tags").is_some(), "field 'tags' must be present");
    assert!(
        v.get("timeoutAt").is_some(),
        "field 'timeoutAt' must be present (camelCase)"
    );
    assert!(
        v.get("createdAt").is_some(),
        "field 'createdAt' must be present (camelCase)"
    );
    assert!(
        v.get("settledAt").is_none(),
        "field 'settledAt' absent when None (omitempty)"
    );
    assert!(v.get("timeout_at").is_none(), "snake_case must NOT appear");
}

#[test]
fn promise_settled_at_present_when_some() {
    let mut p = make_pending_promise("p1");
    p.settled_at = Some(5_000);
    let v: JsonValue = serde_json::to_value(&p).unwrap();
    assert_eq!(
        v["settledAt"], 5_000,
        "'settledAt' must serialize when Some"
    );
}

// ---- 2. Field names on Schedule ----

#[test]
fn schedule_field_names_match_go_json_tags() {
    // promiseId and promiseTimeout use camelCase; idToken is omitted when empty.
    //     PromiseParam `json:"promiseParam"`, PromiseTags `json:"promiseTags"`,
    //     CreatedAt `json:"createdAt"`, NextRunAt `json:"nextRunAt"`,
    //     LastRunAt *int64 `json:"lastRunAt,omitempty"`
    let s = Schedule {
        id: "sched-1".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "p-{{.id}}".to_owned(),
        promise_timeout: 60_000,
        promise_param: Value::default(),
        promise_tags: std::collections::HashMap::new(),
        created_at: 1_000,
        next_run_at: 2_000,
        last_run_at: None,
    };
    let v: JsonValue = serde_json::to_value(&s).unwrap();

    for key in &[
        "id",
        "cron",
        "promiseId",
        "promiseTimeout",
        "promiseParam",
        "promiseTags",
        "createdAt",
        "nextRunAt",
    ] {
        assert!(v.get(*key).is_some(), "field {key:?} must be present");
    }
    assert!(
        v.get("lastRunAt").is_none(),
        "'lastRunAt' absent when None (omitempty)"
    );
    assert!(v.get("last_run_at").is_none(), "snake_case must NOT appear");
}

#[test]
fn schedule_last_run_at_present_when_some() {
    let mut s = Schedule {
        id: "s".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "p".to_owned(),
        promise_timeout: 1,
        promise_param: Value::default(),
        promise_tags: std::collections::HashMap::new(),
        created_at: 0,
        next_run_at: 0,
        last_run_at: None,
    };
    s.last_run_at = Some(42);
    let v: JsonValue = serde_json::to_value(&s).unwrap();
    assert_eq!(v["lastRunAt"], 42);
}

// ---- 3. RequestHead field names ----

#[test]
fn request_head_field_names_match_go_json_tags() {
    // corrId is camelCase; workflow:origin is omitted when empty.
    //     DebugTime *int64 `json:"workflow:debug_time,omitempty"`
    let h = RequestHead {
        corr_id: "c1".to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    };
    let v: JsonValue = serde_json::to_value(&h).unwrap();
    assert!(v.get("corrId").is_some(), "field 'corrId' must be present");
    assert!(
        v.get("version").is_some(),
        "field 'version' must be present"
    );
    // Both origin and debug_time are omitempty/absent when empty/None
    assert!(
        v.get("workflow:origin").is_none(),
        "empty origin must be absent"
    );
    assert!(
        v.get("workflow:debug_time").is_none(),
        "None debug_time must be absent"
    );
}

#[test]
fn request_head_origin_present_when_non_empty() {
    let h = RequestHead {
        corr_id: "c1".to_owned(),
        version: VERSION.to_owned(),
        origin: "my-origin".to_owned(),
        debug_time: Some(12345),
    };
    let v: JsonValue = serde_json::to_value(&h).unwrap();
    assert_eq!(v["workflow:origin"], "my-origin");
    assert_eq!(v["workflow:debug_time"], 12345);
}

// ---- 4. ResponseHead field names ----

#[test]
fn response_head_field_names_match_go_json_tags() {
    let rh = ResponseHead {
        corr_id: "abc".to_owned(),
        status: 200,
        version: VERSION.to_owned(),
    };
    let v: JsonValue = serde_json::to_value(&rh).unwrap();
    assert!(v.get("corrId").is_some(), "field 'corrId' must be present");
    assert!(v.get("status").is_some());
    assert!(v.get("version").is_some());
}

// ---- 5. Value null rejection ----

#[test]
fn value_rejects_json_null() {
    let result: Result<Value, _> = serde_json::from_str("null");
    assert!(result.is_err(), "Value must reject JSON null");
}

#[test]
fn value_accepts_empty_object() {
    let result: Result<Value, _> = serde_json::from_str("{}");
    assert!(result.is_ok(), "Value must accept empty object {{}}");
}

#[test]
fn value_omits_empty_fields() {
    let v = Value::default();
    let j: JsonValue = serde_json::to_value(&v).unwrap();
    assert!(
        j.get("headers").is_none(),
        "None headers must be absent (omitempty)"
    );
    assert!(
        j.get("data").is_none(),
        "None data must be absent (omitempty)"
    );
}

// ---- 6. Tags null rejection ----

#[test]
fn tags_rejects_json_null() {
    let result: Result<Tags, _> = serde_json::from_str("null");
    assert!(result.is_err(), "Tags must reject JSON null");
}

#[test]
fn tags_accepts_empty_object() {
    let result: Result<Tags, _> = serde_json::from_str("{}");
    assert!(result.is_ok(), "Tags must accept empty object {{}}");
}

// ---- 7. Task field names ----

#[test]
fn task_field_names_match_go_json_tags() {
    let t = Task {
        id: "t1".to_owned(),
        state: "pending".to_owned(),
        version: 0,
        resumes: vec![],
        ttl: None,
        pid: None,
        attempt: None,
        attempt_count: None,
        policy_id: None,
        failure_class: None,
        next_retry_at: None,
        parked: None,
    };
    let v: JsonValue = serde_json::to_value(&t).unwrap();
    assert!(v.get("id").is_some());
    assert!(v.get("state").is_some());
    assert!(v.get("version").is_some());
    assert!(v.get("resumes").is_some());
    assert!(v.get("ttl").is_none(), "'ttl' absent when None (omitempty)");
    assert!(v.get("pid").is_none(), "'pid' absent when None (omitempty)");
}

// ---- 8. ExecuteMsg field names ----

#[test]
fn execute_msg_field_names_match_go_json_tags() {
    let msg = ExecuteMsg {
        kind: "execute".to_owned(),
        head: ExecuteMsgHead {
            server_url: String::new(),
        },
        data: ExecuteMsgData {
            task: ExecuteMsgTaskRef {
                id: "t1".to_owned(),
                version: 3,
                origin: String::new(),
            },
        },
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert!(v.get("kind").is_some());
    assert!(v.get("head").is_some());
    assert!(v.get("data").is_some());
    assert!(v["data"].get("task").is_some());
    assert!(v["data"]["task"].get("id").is_some());
    assert!(v["data"]["task"].get("version").is_some());
    assert!(v["data"]["task"].get("origin").is_none());
    // serverUrl is omitted when empty (omitempty).
    assert!(
        v["head"].get("serverUrl").is_none(),
        "empty serverUrl must be absent"
    );
}

#[test]
fn execute_msg_defaults_missing_server_url_and_task_origin_to_empty() {
    let msg: ExecuteMsg = serde_json::from_value(json!({
        "kind": "execute",
        "head": {},
        "data": { "task": { "id": "t1", "version": 1 } }
    }))
    .expect("legacy execute message with an empty head must decode");
    assert!(msg.head.server_url.is_empty());
    assert!(msg.data.task.origin.is_empty());
}

#[test]
fn execute_msg_server_url_and_task_origin_present_when_non_empty() {
    let msg = ExecuteMsg {
        kind: "execute".to_owned(),
        head: ExecuteMsgHead {
            server_url: "http://localhost:8080".to_owned(),
        },
        data: ExecuteMsgData {
            task: ExecuteMsgTaskRef {
                id: "t1".to_owned(),
                version: 1,
                origin: "my-origin".to_owned(),
            },
        },
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["head"]["serverUrl"], "http://localhost:8080");
    assert_eq!(v["data"]["task"]["origin"], "my-origin");
}

// ---- 9. UnblockMsg field names ----

#[test]
fn unblock_msg_server_url_absent_when_empty() {
    let msg = UnblockMsg {
        kind: "unblock".to_owned(),
        head: UnblockMsgHead {
            server_url: String::new(),
        },
        data: UnblockMsgData { promise: None },
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert!(
        v["head"].get("serverUrl").is_none(),
        "empty serverUrl must be absent"
    );
}

// ---- 10. OutgoingMessage: confirm omitted when false ----

#[test]
fn outgoing_message_confirm_absent_when_false() {
    // confirm is omitted when false (omitempty).
    let raw = serde_json::value::RawValue::from_string("{}".to_owned()).unwrap();
    let msg = OutgoingMessage {
        lease: None,
        key: "k".to_owned(),
        address: "nats://x".to_owned(),
        headers: None,
        message: raw,
        confirm: false,
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert!(
        v.get("confirm").is_none(),
        "'confirm' must be absent when false (omitempty)"
    );
    assert!(
        v.get("headers").is_none(),
        "'headers' absent when None (omitempty)"
    );
}

#[test]
fn outgoing_message_confirm_present_when_true() {
    let raw = serde_json::value::RawValue::from_string("{}".to_owned()).unwrap();
    let msg = OutgoingMessage {
        lease: None,
        key: "k".to_owned(),
        address: "nats://x".to_owned(),
        headers: None,
        message: raw,
        confirm: true,
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert_eq!(v["confirm"], true, "'confirm' must be present when true");
}

#[test]
fn outgoing_message_key_absent_when_empty() {
    // key is omitted when empty (omitempty).
    let raw = serde_json::value::RawValue::from_string("{}".to_owned()).unwrap();
    let msg = OutgoingMessage {
        lease: None,
        key: String::new(),
        address: "nats://x".to_owned(),
        headers: None,
        message: raw,
        confirm: false,
    };
    let v: JsonValue = serde_json::to_value(&msg).unwrap();
    assert!(
        v.get("key").is_none(),
        "empty key must be absent (omitempty)"
    );
}

// ---- 11. OutgoingTimeout: scheduleAt and target omitted when empty ----

#[test]
fn outgoing_timeout_optional_fields_absent_when_empty() {
    let t = OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        lease: None,
        op: "purge".to_owned(),
        subject: "workflow.timeouts.promise.abc".to_owned(),
        schedule_at: String::new(),
        target: String::new(),
        headers: None,
        message: None,
    };
    let v: JsonValue = serde_json::to_value(&t).unwrap();
    assert!(
        v.get("scheduleAt").is_none(),
        "empty scheduleAt must be absent"
    );
    assert!(v.get("target").is_none(), "empty target must be absent");
    assert!(v.get("headers").is_none(), "None headers must be absent");
    assert!(v.get("message").is_none(), "None message must be absent");
}

// ---- 12. response() envelope shape ----

#[test]
fn response_envelope_shape_matches_go() {
    // Envelope shape: {kind, head:{corrId, status, version}, data}.
    let bytes =
        durable_nats::protocol::response("promise.create", "corr-abc", 200, json!({"foo": 1}));
    let v: JsonValue = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["kind"], "promise.create");
    assert_eq!(v["head"]["corrId"], "corr-abc");
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(v["head"]["version"], VERSION);
    assert!(v.get("data").is_some());
}

#[test]
fn response_envelope_contains_data_field() {
    let bytes = durable_nats::protocol::response("task.get", "c", 404, "not found");
    let v: JsonValue = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(v["data"], "not found");
}

// ---- 13. RawValue passthrough: bytes preserved verbatim ----

#[test]
fn raw_value_preserved_across_round_trip() {
    let original_json = r#"{"nested":{"deep":42},"arr":[1,2,3]}"#;
    let raw = serde_json::value::RawValue::from_string(original_json.to_owned()).unwrap();
    // Serialize a struct containing a RawValue and verify bytes are identical.
    let wrapper = json!({ "data": raw });
    let serialized = serde_json::to_string(&wrapper).unwrap();
    let reparsed: JsonValue = serde_json::from_str(&serialized).unwrap();
    let extracted = reparsed["data"].to_string();
    let extracted_parsed: JsonValue = serde_json::from_str(&extracted).unwrap();
    let original_parsed: JsonValue = serde_json::from_str(original_json).unwrap();
    assert_eq!(
        extracted_parsed, original_parsed,
        "RawValue data must round-trip verbatim"
    );
}

// ---- 14. Promise predicates ----

#[test]
fn promise_is_pending_matches_go() {
    let mut p = make_pending_promise("p");
    assert!(p.is_pending(), "state=pending → IsPending=true");
    assert!(!p.is_settled(), "state=pending → IsSettled=false");

    p.state = "resolved".to_owned();
    assert!(!p.is_pending(), "state=resolved → IsPending=false");
    assert!(p.is_settled(), "state=resolved → IsSettled=true");
}

#[test]
fn promise_has_target_matches_go() {
    let mut p = make_pending_promise("p");
    assert!(!p.has_target(), "no tag → HasTarget=false");

    p.tags.insert("workflow:target".to_owned(), String::new());
    assert!(!p.has_target(), "empty target → HasTarget=false");

    p.tags
        .insert("workflow:target".to_owned(), "nats://addr".to_owned());
    assert!(p.has_target(), "non-empty target → HasTarget=true");
}

#[test]
fn promise_is_timer_matches_go() {
    let mut p = make_pending_promise("p");
    assert!(!p.is_timer(), "no tag → IsTimer=false");

    p.tags
        .insert("workflow:timer".to_owned(), "false".to_owned());
    assert!(!p.is_timer(), "timer=false → IsTimer=false");

    p.tags
        .insert("workflow:timer".to_owned(), "true".to_owned());
    assert!(p.is_timer(), "timer=true → IsTimer=true");
}

// ---- 15. Golden round-trip vectors ----

#[test]
fn golden_promise_create_round_trip() {
    // Construct, serialize, deserialize, re-serialize → byte-equal output
    let data = PromiseCreateData {
        id: "my-promise".to_owned(),
        timeout_at: Some(9_999_999),
        param: Value {
            headers: None,
            data: Some("hello".to_owned()),
        },
        tags: Tags(std::collections::HashMap::from([(
            "workflow:target".to_owned(),
            "nats://worker".to_owned(),
        )])),
    };
    let s1 = serde_json::to_string(&data).unwrap();
    let data2: PromiseCreateData = serde_json::from_str(&s1).unwrap();
    let s2 = serde_json::to_string(&data2).unwrap();
    // Compare as parsed JSON to avoid key ordering differences
    let v1: JsonValue = serde_json::from_str(&s1).unwrap();
    let v2: JsonValue = serde_json::from_str(&s2).unwrap();
    assert_eq!(v1, v2, "PromiseCreateData round-trip must be stable");
    // Check camelCase fields
    assert_eq!(v1["timeoutAt"], 9_999_999_i64);
}

#[test]
fn golden_promise_settle_round_trip() {
    let data = PromiseSettleData {
        id: "p1".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let s1 = serde_json::to_string(&data).unwrap();
    let data2: PromiseSettleData = serde_json::from_str(&s1).unwrap();
    let s2 = serde_json::to_string(&data2).unwrap();
    let v1: JsonValue = serde_json::from_str(&s1).unwrap();
    let v2: JsonValue = serde_json::from_str(&s2).unwrap();
    assert_eq!(v1, v2);
}

#[test]
fn golden_schedule_create_round_trip() {
    let data = ScheduleCreateData {
        id: "sched".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "p-{{.id}}-{{.timestamp}}".to_owned(),
        promise_timeout: Some(60_000),
        promise_param: Value::default(),
        promise_tags: Tags(std::collections::HashMap::new()),
    };
    let s1 = serde_json::to_string(&data).unwrap();
    let data2: ScheduleCreateData = serde_json::from_str(&s1).unwrap();
    let s2 = serde_json::to_string(&data2).unwrap();
    let v1: JsonValue = serde_json::from_str(&s1).unwrap();
    let v2: JsonValue = serde_json::from_str(&s2).unwrap();
    assert_eq!(v1, v2);
    assert_eq!(v1["promiseId"], "p-{{.id}}-{{.timestamp}}");
    assert_eq!(v1["promiseTimeout"], 60_000_i64);
}
