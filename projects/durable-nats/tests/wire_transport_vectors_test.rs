//! Pinned request-transport vectors.
//!
//! Each case sends the same logical `promise.create` through the NATS JSON
//! envelope shape and the Connect-RPC proto3 JSON shape. The NATS side runs
//! the public `dispatch` function directly. The HTTP side parses the public
//! `PromiseServiceCreateRequest`, applies the same proto-to-internal value
//! conversion as `connectrpc::server`, and dispatches the resulting request.
//!
//! The corpus records cases where the transports differ. Those differences
//! are part of the public contract and must not be normalized away.
//!
//! Regenerate after an intentional contract change:
//!
//!   cargo test --test wire_transport_vectors_test regenerate_transport_vectors -- --ignored

use std::collections::HashMap;
use std::path::PathBuf;

use durable_nats::connectrpc::proto::durable_nats::v1::{
    PromiseServiceCreateRequest, Value as ProtoValue,
};
use durable_nats::connectrpc::{stored_promise_to_proto, stored_task_to_proto};
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, Value, VERSION};
use durable_nats::store::{OriginState, StoredPromise, StoredTask};
use serde_json::{json, Value as Json};

const NOW: i64 = 1_700_000_000_000;
const FUTURE: i64 = 1_700_086_400_000;
const ORIGIN: &str = "vec-origin";

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("conformance/transport_vectors.json")
}

fn head() -> RequestHead {
    RequestHead {
        corr_id: "vec".to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
        debug_time: None,
    }
}

fn dispatch_data(data: &Json) -> Json {
    let mut state = OriginState::new(ORIGIN);
    let req = RawRequest {
        kind: "promise.create".to_owned(),
        head: head(),
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(&mut state, &req, None, None, NOW, false).unwrap()).unwrap()
}

fn nats_outcome(data: &Json) -> Json {
    let resp = dispatch_data(data);
    let status = resp["head"]["status"].as_i64().unwrap();
    let mut out = json!({ "status": status });
    if let Some(p) = resp["data"].get("promise") {
        out["promise"] = json!({
            "id": p["id"],
            "state": p["state"],
            "param": p["param"],
            "tags": p["tags"],
            "timeoutAt": p["timeoutAt"],
            "createdAt": p["createdAt"],
        });
        for field in ["settledAt", "settlementSeq"] {
            if let Some(value) = p.get(field) {
                out["promise"][field] = value.clone();
            }
        }
    }
    if let Some(message) = resp["data"].as_str() {
        out["data"] = json!(message);
    }
    out
}

/// Mirror of `connectrpc::bridge::proto_to_internal_value`.
fn proto_to_internal_value(v: Option<ProtoValue>) -> Value {
    match v {
        None => Value::default(),
        Some(cv) => Value {
            headers: if cv.headers.is_empty() {
                None
            } else {
                Some(cv.headers.into_iter().collect())
            },
            data: if cv.data.is_empty() {
                None
            } else {
                Some(cv.data)
            },
        },
    }
}

/// Mirror of the SDK's proto3-JSON response normalization.
fn normalize_proto_promise(mut p: Json) -> Json {
    let obj = p.as_object_mut().unwrap();
    for field in ["param", "value"] {
        let v = obj.entry(field.to_owned()).or_insert_with(|| json!({}));
        if let Some(o) = v.as_object_mut() {
            if o.get("data").and_then(|d| d.as_str()) == Some("") {
                o.remove("data");
            }
            if o.get("headers")
                .and_then(|h| h.as_object())
                .map(|m| m.is_empty())
                .unwrap_or(false)
            {
                o.remove("headers");
            }
        }
    }
    for field in ["timeoutAt", "createdAt", "settledAt", "settlementSeq"] {
        if let Some(v) = obj.get_mut(field) {
            if let Some(s) = v.as_str() {
                if let Ok(n) = s.parse::<i64>() {
                    *v = json!(n);
                }
            }
        }
    }
    obj.entry("timeoutAt").or_insert_with(|| json!(0));
    obj.entry("createdAt").or_insert_with(|| json!(0));
    obj.entry("tags").or_insert_with(|| json!({}));
    let mut out = json!({
        "id": p["id"],
        "state": p["state"],
        "param": p["param"],
        "tags": p["tags"],
        "timeoutAt": p["timeoutAt"],
        "createdAt": p["createdAt"],
    });
    if let Some(settled_at) = p.get("settledAt") {
        out["settledAt"] = settled_at.clone();
    }
    if let Some(settlement_seq) = p.get("settlementSeq") {
        out["settlementSeq"] = settlement_seq.clone();
    }
    out
}

fn normalize_proto_task(p: Json) -> Json {
    let resumes = p.get("resumes").cloned().unwrap_or_else(|| json!([]));
    let mut out = json!({
        "id": p["id"],
        "state": p["state"],
        "version": p["version"],
        "resumes": resumes,
    });
    for field in ["ttl", "attempt", "attemptCount", "nextRetryAt"] {
        if let Some(value) = p.get(field) {
            out[field] = match value.as_str().and_then(|s| s.parse::<i64>().ok()) {
                Some(n) => json!(n),
                None => value.clone(),
            };
        }
    }
    for field in ["pid", "policyId", "failureClass"] {
        if let Some(value) = p.get(field) {
            out[field] = value.clone();
        }
    }
    out
}

fn record_vectors() -> Json {
    let promise = StoredPromise {
        id: "vec-settled".to_owned(),
        state: "resolved".to_owned(),
        param: Value::default(),
        value: Value::default(),
        tags: HashMap::new(),
        timeout_at: FUTURE,
        created_at: NOW,
        settled_at: Some(NOW + 1),
        settlement_seq: Some(7),
    };
    let mut old_promise = promise.clone();
    old_promise.id = "vec-old-settled".to_owned();
    old_promise.settlement_seq = None;

    let task = StoredTask {
        id: "vec-task".to_owned(),
        state: "acquired".to_owned(),
        version: 2,
        resumes: Vec::new(),
        ttl: Some(5_000),
        pid: Some("worker-1".to_owned()),
        timeout_at: Some(NOW + 5_000),
        attempt: Some(3),
        attempt_ended: false,
        attempt_count: None,
        policy_id: None,
        failure_class: None,
        next_retry_at: None,
        parked: None,
    };
    let mut old_task = task.clone();
    old_task.id = "vec-old-task".to_owned();
    old_task.attempt = None;

    let mut retry_task = task.clone();
    retry_task.id = "vec-retry-task".to_owned();
    retry_task.state = "pending".to_owned();
    retry_task.attempt_count = Some(2);
    retry_task.policy_id = Some(durable_nats::protocol::RetryPolicyId::new("policy-a").unwrap());
    retry_task.failure_class = Some(durable_nats::protocol::RetryFailureClass::Business);
    retry_task.next_retry_at = Some(NOW + 5_000);

    json!([
        {
            "id": "promise-settlement-seq-present",
            "record": "promise",
            "nats": serde_json::to_value(promise.to_promise()).unwrap(),
            "http": normalize_proto_promise(serde_json::to_value(stored_promise_to_proto(&promise)).unwrap()),
        },
        {
            "id": "promise-settlement-seq-absent",
            "record": "promise",
            "nats": serde_json::to_value(old_promise.to_promise()).unwrap(),
            "http": normalize_proto_promise(serde_json::to_value(stored_promise_to_proto(&old_promise)).unwrap()),
        },
        {
            "id": "task-attempt-present",
            "record": "task",
            "nats": serde_json::to_value(task.to_task()).unwrap(),
            "http": normalize_proto_task(serde_json::to_value(stored_task_to_proto(&task)).unwrap()),
        },
        {
            "id": "task-attempt-absent",
            "record": "task",
            "nats": serde_json::to_value(old_task.to_task()).unwrap(),
            "http": normalize_proto_task(serde_json::to_value(stored_task_to_proto(&old_task)).unwrap()),
        },
        {
            "id": "task-retry-envelope-present",
            "record": "task",
            "nats": serde_json::to_value(retry_task.to_task()).unwrap(),
            "http": normalize_proto_task(serde_json::to_value(stored_task_to_proto(&retry_task)).unwrap()),
        }
    ])
}

fn http_outcome(body: &Json) -> Json {
    let req: Result<PromiseServiceCreateRequest, _> = serde_json::from_value(body.clone());
    let req = match req {
        Ok(req) => req,
        Err(error) => {
            return json!({
                "status": 400,
                "layer": "proto",
                "error": error.to_string(),
            });
        }
    };

    let param = proto_to_internal_value(req.param.into_option());
    let tags: HashMap<String, String> = req.tags.into_iter().collect();
    let data = json!({
        "id": req.id,
        "timeoutAt": req.timeout_at,
        "param": param,
        "tags": tags,
    });
    let resp = dispatch_data(&data);
    let status = resp["head"]["status"].as_i64().unwrap();
    let mut out = json!({ "status": status, "layer": "engine" });
    if let Some(p) = resp["data"].get("promise") {
        let stored: StoredPromise = serde_json::from_value(p.clone()).unwrap();
        let proto = stored_promise_to_proto(&stored);
        out["promise"] = normalize_proto_promise(serde_json::to_value(proto).unwrap());
    }
    if let Some(message) = resp["data"].as_str() {
        out["data"] = json!(message);
    }
    out
}

fn http_body(data: &Json) -> Json {
    json!({
        "origin": ORIGIN,
        "id": data["id"],
        "timeoutAt": data["timeoutAt"],
        "param": data["param"],
        "tags": data["tags"],
    })
}

fn note_for(id: &str) -> Option<&'static str> {
    match id {
        "param-empty-data" | "param-empty-headers" => Some(
            "NATS preserves an explicitly empty Value field; Connect proto3 JSON collapses it to an empty Value.",
        ),
        "param-null" => Some(
            "NATS rejects a null param. Proto3 JSON accepts null for a message field, so HTTP creates the promise with an empty param.",
        ),
        "param-array-empty" => Some(
            "The serde-derived Value reader accepts an empty JSON array as an empty struct; proto3 JSON requires a message object.",
        ),
        "param-array-nonempty" | "param-number-data" => Some(
            "Both transports reject the value. NATS reaches the engine and returns a bad-request envelope; Connect rejects it while parsing the proto3 Value.",
        ),
        "tags-null" => Some(
            "NATS rejects a null tags map. Proto3 JSON treats null as an empty map.",
        ),
        "timeout-missing" | "timeout-null" => Some(
            "NATS requires timeoutAt. The proto3 request field defaults to zero, so HTTP creates an already-expired promise.",
        ),
        "timeout-float" | "timeout-string" => Some(
            "NATS requires a JSON integer. Proto3 JSON accepts integral floats and decimal strings for int64.",
        ),
        "timeout-overflow" => Some(
            "Both transports reject an integer outside the i64 range; Connect rejects it during proto3 parsing.",
        ),
        "timeout-i64-max" | "timeout-beyond-safe-integer" => Some(
            "Both transports preserve the integer and the engine clamps timeoutAt to MAX_TIMESTAMP_MS.",
        ),
        "unknown-top-level" | "unknown-value-field" => Some(
            "Unknown fields are ignored by both transports and dropped from stored values.",
        ),
        _ => None,
    }
}

fn transport_cases() -> Vec<Json> {
    let base = |id: &str| json!({ "id": id, "timeoutAt": FUTURE, "param": {}, "tags": {} });
    let cases: Vec<(&str, Json)> = vec![
        (
            "param-absent",
            json!({ "id": "vec-param-absent", "timeoutAt": FUTURE, "tags": {} }),
        ),
        ("param-empty-object", base("vec-param-empty-object")),
        (
            "param-empty-data",
            json!({ "id": "vec-param-empty-data", "timeoutAt": FUTURE, "param": { "data": "" }, "tags": {} }),
        ),
        (
            "param-empty-headers",
            json!({ "id": "vec-param-empty-headers", "timeoutAt": FUTURE, "param": { "headers": {} }, "tags": {} }),
        ),
        (
            "param-null-data",
            json!({ "id": "vec-param-null-data", "timeoutAt": FUTURE, "param": { "data": null }, "tags": {} }),
        ),
        (
            "param-null",
            json!({ "id": "vec-param-null", "timeoutAt": FUTURE, "param": null, "tags": {} }),
        ),
        (
            "param-array-empty",
            json!({ "id": "vec-param-array-empty", "timeoutAt": FUTURE, "param": [], "tags": {} }),
        ),
        (
            "param-array-nonempty",
            json!({ "id": "vec-param-array-nonempty", "timeoutAt": FUTURE, "param": [1], "tags": {} }),
        ),
        (
            "param-number-data",
            json!({ "id": "vec-param-number-data", "timeoutAt": FUTURE, "param": { "data": 123 }, "tags": {} }),
        ),
        (
            "param-unknown-field",
            json!({ "id": "vec-param-unknown-field", "timeoutAt": FUTURE, "param": { "data": "eA", "future": 1 }, "tags": {} }),
        ),
        (
            "tags-null",
            json!({ "id": "vec-tags-null", "timeoutAt": FUTURE, "param": {}, "tags": null }),
        ),
        (
            "timeout-missing",
            json!({ "id": "vec-timeout-missing", "param": {}, "tags": {} }),
        ),
        (
            "timeout-null",
            json!({ "id": "vec-timeout-null", "timeoutAt": null, "param": {}, "tags": {} }),
        ),
        (
            "timeout-zero",
            json!({ "id": "vec-timeout-zero", "timeoutAt": 0, "param": {}, "tags": {} }),
        ),
        (
            "timeout-negative",
            json!({ "id": "vec-timeout-negative", "timeoutAt": -1, "param": {}, "tags": {} }),
        ),
        (
            "timeout-i64-max",
            json!({ "id": "vec-timeout-i64-max", "timeoutAt": i64::MAX, "param": {}, "tags": {} }),
        ),
        (
            "timeout-beyond-safe-integer",
            json!({ "id": "vec-timeout-beyond-safe-integer", "timeoutAt": 9_007_199_254_740_993i64, "param": {}, "tags": {} }),
        ),
        (
            "timeout-overflow",
            json!({ "id": "vec-timeout-overflow", "timeoutAt": 9_223_372_036_854_775_808u64, "param": {}, "tags": {} }),
        ),
        (
            "timeout-float",
            json!({ "id": "vec-timeout-float", "timeoutAt": 1.0, "param": {}, "tags": {} }),
        ),
        (
            "timeout-string",
            json!({ "id": "vec-timeout-string", "timeoutAt": "1700000000000", "param": {}, "tags": {} }),
        ),
        (
            "unknown-top-level",
            json!({ "id": "vec-unknown-top-level", "timeoutAt": FUTURE, "param": {}, "tags": {}, "future": 1 }),
        ),
        (
            "unknown-value-field",
            json!({ "id": "vec-unknown-value-field", "timeoutAt": FUTURE, "param": { "future": 1 }, "tags": {} }),
        ),
    ];

    cases
        .into_iter()
        .map(|(id, data)| {
            let body = http_body(&data);
            let mut case = json!({
                "id": id,
                "kind": "promise.create",
                "data": data,
                "httpBody": body,
                "nats": nats_outcome(&data),
                "http": http_outcome(&body),
            });
            if let Some(note) = note_for(id) {
                case["note"] = json!(note);
            }
            case
        })
        .collect()
}

fn generate() -> Vec<u8> {
    let mut fixture = json!({
        "version": VERSION,
        "nowBase": NOW,
        "origin": ORIGIN,
        "description": "The same promise.create payload through NATS JSON and Connect proto3 JSON. `nats` and `http` are the observed outcomes; cases with a note are intentional transport differences, not equality claims.",
        "cases": transport_cases(),
        "recordVectors": record_vectors(),
        "versionTransportVectors": version_transport_vectors(),
    });
    // Sorted explicitly: test builds get serde_json's preserve_order through trogon-nats.
    fixture.sort_all_objects();
    let mut bytes = serde_json::to_vec_pretty(&fixture).unwrap();
    bytes.push(b'\n');
    bytes
}

fn version_transport_vectors() -> Json {
    json!([
        {
            "id": "acquire-with-declaration",
            "kind": "task.acquire",
            "natsData": {
                "id": "run",
                "version": 0,
                "pid": "worker-1",
                "ttl": 5000,
                "declaration": [
                    { "function": "work", "version": "v2" },
                    { "function": "legacy-fn" }
                ]
            },
            "httpBody": {
                "origin": "vec-origin",
                "id": "run",
                "version": 0,
                "pid": "worker-1",
                "ttl": 5000,
                "declaration": [
                    { "function": "work", "version": "v2" },
                    { "function": "legacy-fn" }
                ]
            }
        },
        {
            "id": "acquire-without-declaration",
            "kind": "task.acquire",
            "natsData": {
                "id": "run",
                "version": 0,
                "pid": "worker-1",
                "ttl": 5000
            },
            "httpBody": {
                "origin": "vec-origin",
                "id": "run",
                "version": 0,
                "pid": "worker-1",
                "ttl": 5000
            }
        },
        {
            "id": "announce-with-declaration",
            "kind": "worker.announce",
            "natsData": {
                "group": "main",
                "declaration": [{ "function": "work", "version": "v2" }]
            },
            "httpBody": {
                "origin": "vec-origin",
                "group": "main",
                "declaration": [{ "function": "work", "version": "v2" }]
            }
        },
        {
            "id": "announce-without-declaration",
            "kind": "worker.announce",
            "natsData": { "group": "main" },
            "httpBody": { "origin": "vec-origin", "group": "main" }
        }
    ])
}

#[test]
fn check_transport_vectors() {
    let path = fixture_path();
    let committed = std::fs::read(&path).unwrap_or_else(|e| {
        panic!(
            "{} is missing ({e}); run regenerate_transport_vectors",
            path.display()
        )
    });
    assert_eq!(
        generate(),
        committed,
        "transport vectors drifted; run regenerate_transport_vectors and review the diff"
    );
}

#[test]
#[ignore]
fn regenerate_transport_vectors() {
    let path = fixture_path();
    std::fs::write(&path, generate()).unwrap();
    println!("wrote {}", path.display());
}
