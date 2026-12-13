//! Unit tests for the wire format.
//!
//! Verifies that `Envelope` serializes with the exact field names and shapes
//! the `durable-nats` server expects, byte-for-byte.

use durable_nats_sdk::wire::{
    RequestEnvelope, RequestHead, ResponseEnvelope, Tags, Value, VERSION,
};
use serde_json::{json, Value as JValue};

#[test]
fn subjects_match_the_shared_full_origin_vectors() {
    let cases: JValue = serde_json::from_str(include_str!(
        "../../../../conformance/routing_subjects.json"
    ))
    .unwrap();
    for case in cases.as_array().unwrap() {
        let origin = case["text"]
            .as_str()
            .unwrap()
            .repeat(case["repeat"].as_u64().unwrap() as usize)
            + case["suffix"].as_str().unwrap();
        assert_eq!(
            durable_nats_sdk::network::publish_subject(&origin),
            case["requestSubject"]
        );
        assert_eq!(
            durable_nats_sdk::network::worker_subject(&origin),
            case["workerSubject"]
        );
    }
}

#[test]
fn versioned_subjects_extend_the_shared_routing_vectors() {
    let cases: JValue = serde_json::from_str(include_str!(
        "../../../../conformance/routing_subjects.json"
    ))
    .unwrap();
    for case in cases.as_array().unwrap() {
        let origin = case["text"]
            .as_str()
            .unwrap()
            .repeat(case["repeat"].as_u64().unwrap() as usize)
            + case["suffix"].as_str().unwrap();
        for version in ["v1", "V2_x-1"] {
            assert_eq!(
                durable_nats_sdk::network::versioned_worker_subject(&origin, version),
                format!("{}.{version}", case["workerSubject"].as_str().unwrap())
            );
        }
    }
}

fn make_head(corr_id: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: "test-origin".to_owned(),
    }
}

#[test]
fn request_envelope_serializes_expected_fields() {
    let data = json!({ "id": "p1", "timeoutAt": 9999 });
    let env = RequestEnvelope {
        kind: "promise.create".to_owned(),
        head: make_head("corr-abc"),
        data,
    };

    let serialized = serde_json::to_string(&env).unwrap();
    let parsed: JValue = serde_json::from_str(&serialized).unwrap();

    assert_eq!(parsed["kind"], "promise.create");
    assert_eq!(parsed["head"]["corrId"], "corr-abc");
    assert_eq!(parsed["head"]["version"], VERSION);
    assert_eq!(parsed["head"]["workflow:origin"], "test-origin");
    assert_eq!(parsed["data"]["id"], "p1");
    assert_eq!(parsed["data"]["timeoutAt"], 9999);
}

#[test]
fn request_head_omits_empty_origin() {
    let head = RequestHead {
        corr_id: "x".to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
    };
    let serialized = serde_json::to_string(&head).unwrap();
    let parsed: JValue = serde_json::from_str(&serialized).unwrap();

    // `workflow:origin` must be absent (not present as empty string) so the
    // server's `skip_serializing_if = "String::is_empty"` contract is honoured.
    assert!(
        parsed.get("workflow:origin").is_none(),
        "empty origin should be omitted from serialized head"
    );
}

#[test]
fn value_serializes_with_optional_fields() {
    let v = Value {
        headers: None,
        data: Some("aGVsbG8=".to_owned()),
    };
    let serialized = serde_json::to_string(&v).unwrap();
    let parsed: JValue = serde_json::from_str(&serialized).unwrap();

    assert_eq!(parsed["data"], "aGVsbG8=");
    // `headers` should be absent (skip_serializing_if = "Option::is_none")
    assert!(parsed.get("headers").is_none());
}

#[test]
fn value_default_serializes_empty_object() {
    let v = Value::default();
    let serialized = serde_json::to_string(&v).unwrap();
    let parsed: JValue = serde_json::from_str(&serialized).unwrap();

    assert!(parsed.get("data").is_none());
    assert!(parsed.get("headers").is_none());
}

#[test]
fn tags_default_serializes_empty_map() {
    let t = Tags::default();
    let serialized = serde_json::to_string(&t).unwrap();
    let parsed: JValue = serde_json::from_str(&serialized).unwrap();
    assert_eq!(parsed, json!({}));
}

#[test]
fn response_envelope_deserializes_correctly() {
    let raw = json!({
        "kind": "promise.create",
        "head": {
            "corrId": "corr-xyz",
            "status": 200,
            "version": VERSION
        },
        "data": {
            "id": "p1",
            "state": "pending",
            "param": { "data": null },
            "value": { "data": null },
            "tags": {},
            "timeoutAt": 9999,
            "createdAt": 1000
        }
    });

    let resp: ResponseEnvelope = serde_json::from_value(raw).unwrap();
    assert_eq!(resp.kind, "promise.create");
    assert_eq!(resp.head.corr_id, "corr-xyz");
    assert_eq!(resp.head.status, 200);
    assert_eq!(resp.head.version, VERSION);
    assert_eq!(resp.data["id"], "p1");
}

#[test]
fn corr_id_is_uuid_style() {
    let id = durable_nats_sdk::wire::new_corr_id();
    let parts: Vec<&str> = id.split('-').collect();
    assert_eq!(
        parts.len(),
        5,
        "corr_id should have 5 hyphen-separated groups"
    );
    assert_eq!(parts[0].len(), 8);
    assert_eq!(parts[1].len(), 4);
    assert_eq!(parts[2].len(), 4);
    assert_eq!(parts[3].len(), 4);
    assert_eq!(parts[4].len(), 12);
    // All hex characters
    for part in &parts {
        assert!(
            part.chars().all(|c| c.is_ascii_hexdigit()),
            "corr_id part is not hex: {part}"
        );
    }
}

#[test]
fn codec_roundtrip() {
    use durable_nats_sdk::codec;
    use serde_json::json;

    let original = json!({"hello": "world", "count": 3});
    let encoded = codec::encode(&original).unwrap();
    let decoded: serde_json::Value = codec::decode(&encoded).unwrap().unwrap();
    assert_eq!(decoded, original);
}
