//! Reader checks for the shared public wire vector corpus.
//!
//! Inputs come from `conformance/wire_vectors.json`,
//! `conformance/transport_vectors.json` and `conformance/legacy/`.
//! The assertions pin this SDK's actual reader behavior, including places
//! where it differs from the other SDKs.

use std::path::{Path, PathBuf};

use durable_nats_sdk::codec::{encode, JsonCodec};
use durable_nats_sdk::connect_network::{
    build_http_body, build_response_data, reconstruct_response,
};
use durable_nats_sdk::durable::ArgsDigest;
use durable_nats_sdk::schedules::Schedule;
use durable_nats_sdk::wire::{
    validate_function_version, DurablePromise, RequestHead, ResponseEnvelope, Task,
    TaskAcquireData, Value, WorkerAnnounceData, WorkerFunction,
};
use serde_json::{json, Value as Json};

#[derive(Debug, serde::Deserialize)]
struct LegacyRequest {
    kind: String,
    head: RequestHead,
    data: Json,
}

fn conformance_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../conformance")
}

fn load(name: &str) -> Json {
    let path = conformance_dir().join(name);
    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
}

fn expected_action<'a>(case: &'a Json, reader: &str) -> &'a str {
    case[reader]["action"].as_str().unwrap()
}

#[test]
fn value_vectors_match_rust_reader() {
    let fixture = load("wire_vectors.json");
    for case in fixture["valueVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let actual = serde_json::from_value::<Value>(case["json"].clone());
        match actual {
            Ok(value) => {
                assert_eq!(expected_action(case, "rustSdk"), "accept", "{id}");
                assert_eq!(
                    serde_json::to_value(&value).unwrap(),
                    case["rustSdk"]["normalized"],
                    "{id}: normalized"
                );
            }
            Err(_) => {
                assert_eq!(expected_action(case, "rustSdk"), "reject", "{id}");
            }
        }
    }
}

#[test]
fn codec_vectors_match_rust_reader() {
    let fixture = load("wire_vectors.json");
    let codec = JsonCodec::new();
    for case in fixture["codecVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let expected = &case["rustSdk"];
        let value = match serde_json::from_value::<Value>(case["value"].clone()) {
            Ok(value) => value,
            Err(_) => {
                assert_eq!(expected["decode"], "reject", "{id}: parse");
                continue;
            }
        };
        match codec.decode::<Json>(&value) {
            Ok(None) => assert_eq!(expected["decode"], "empty", "{id}: decode"),
            Ok(Some(decoded)) => {
                assert_eq!(expected["decode"], "value", "{id}: decode");
                assert_eq!(decoded, expected["decoded"], "{id}: decoded value");
            }
            Err(_) => assert_eq!(expected["decode"], "error", "{id}: decode"),
        }
    }
}

#[test]
fn rust_codec_uses_standard_padded_base64() {
    assert_eq!(
        encode(&json!({ "a": 1 })).unwrap().data.as_deref(),
        Some("eyJhIjoxfQ==")
    );
    assert_eq!(encode(&Json::Null).unwrap().data.as_deref(), Some(""));
}

#[test]
fn response_vectors_match_rust_reader() {
    let fixture = load("wire_vectors.json");
    for case in fixture["responseVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let expected = &case["readers"]["rustSdk"];

        if id == "structured-connect-error" {
            let reconstructed = reconstruct_response(
                "promise.register_callback",
                "c-connect",
                case["httpStatus"].as_i64().unwrap() as i32,
                case["httpBody"].clone(),
            );
            assert_eq!(reconstructed["head"]["status"], expected["status"]);
            assert_eq!(reconstructed["head"]["version"], expected["version"]);
            assert_eq!(reconstructed["data"], expected["data"]);
            continue;
        }

        if id == "malformed-json" {
            let parsed =
                serde_json::from_str::<ResponseEnvelope>(case["rawText"].as_str().unwrap());
            assert!(parsed.is_err(), "{id}: malformed JSON must fail");
            assert_eq!(expected["envelope"], "reject", "{id}");
            continue;
        }

        let envelope_json = case["envelope"].clone();
        let parsed = serde_json::from_value::<ResponseEnvelope>(envelope_json.clone());
        let envelope = match parsed {
            Ok(envelope) => envelope,
            Err(_) => {
                assert_eq!(expected["envelope"], "reject", "{id}: envelope");
                continue;
            }
        };
        assert_eq!(expected["envelope"], "accept", "{id}: envelope");

        if let Some(status) = expected.get("status") {
            assert_eq!(
                envelope.head.status,
                status.as_i64().unwrap() as i32,
                "{id}"
            );
        }
        if let Some(version) = expected.get("version") {
            assert_eq!(envelope.head.version, version.as_str().unwrap(), "{id}");
        }
        if let Some(data) = expected.get("data") {
            assert_eq!(envelope.data, *data, "{id}: data");
        }
        if let Some(revision) = expected.get("revision") {
            assert_eq!(
                envelope.data["inventoryRevision"],
                json!(revision.as_u64().unwrap()),
                "{id}: revision"
            );
        }

        if id == "unknown-fields" {
            let reserialized = serde_json::to_value(&envelope).unwrap();
            assert_eq!(
                reserialized.get("futureTop").is_some(),
                expected["topLevelPreserved"].as_bool().unwrap(),
                "{id}: top-level unknown"
            );
            assert_eq!(
                reserialized["data"].get("futureData").is_some(),
                expected["dataUnknownPreserved"].as_bool().unwrap(),
                "{id}: data unknown"
            );
            let promise: DurablePromise =
                serde_json::from_value(reserialized["data"]["promise"].clone()).unwrap();
            let promise_json = serde_json::to_value(&promise).unwrap();
            assert_eq!(
                promise_json.get("futurePromise").is_some(),
                expected["promiseUnknownPreserved"].as_bool().unwrap(),
                "{id}: promise unknown"
            );
            assert!(promise_json["param"].get("futureParam").is_none());
        }

        if id == "null-param-in-promise" {
            let parsed = serde_json::from_value::<DurablePromise>(envelope.data["promise"].clone());
            assert!(parsed.is_err(), "{id}: typed promise must reject");
            assert_eq!(expected["promise"], "reject", "{id}");
        }
    }
}

#[test]
fn digest_vectors_match_rust_sdk() {
    let fixture = load("wire_vectors.json");
    for case in fixture["digestVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        assert!(!case["portable"].as_bool().unwrap(), "{id}: portable flag");
        let args = case["args"].as_array().unwrap();
        let encoded: Vec<Value> = args.iter().map(|arg| encode(arg).unwrap()).collect();
        let digest = ArgsDigest::of(&encoded).unwrap();
        assert_eq!(
            digest.as_str(),
            case["digests"]["rustSdk"].as_str().unwrap(),
            "{id}: digest"
        );
    }
}

#[test]
fn transport_vectors_match_rust_http_body_builder() {
    let fixture = load("transport_vectors.json");
    for case in fixture["cases"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let body = build_http_body(
            case["kind"].as_str().unwrap(),
            fixture["origin"].as_str().unwrap(),
            case["data"].clone(),
        );
        assert_eq!(body, case["httpBody"], "{id}: HTTP body");
        let same_outcome = case["nats"]["status"] == case["http"]["status"]
            && case["nats"].get("promise") == case["http"].get("promise")
            && case["nats"].get("data") == case["http"].get("data");
        if !same_outcome {
            assert!(
                case.get("note").is_some(),
                "{id}: undocumented transport difference"
            );
        }
    }
}

#[test]
fn legacy_fixture_is_readable_by_rust_sdk() {
    let fixture = load("legacy/wire_scenario_legacy.json");
    for step in fixture["steps"].as_array().unwrap() {
        let step_number = step["step"].as_u64().unwrap();
        let request: LegacyRequest = serde_json::from_value(step["request"].clone()).unwrap();
        assert_eq!(request.head.version, fixture["version"]);
        assert_eq!(request.kind, step["request"]["kind"]);
        assert!(request.data.is_object());
        let response: ResponseEnvelope = serde_json::from_value(step["response"].clone()).unwrap();
        assert_eq!(response.head.version, fixture["version"]);
        assert_eq!(response.kind, step["response"]["kind"]);
        assert!(response.head.status >= 200);

        if let Some(promise) = response.data.get("promise") {
            serde_json::from_value::<DurablePromise>(promise.clone()).unwrap();
        }
        if let Some(task) = response.data.get("task") {
            serde_json::from_value::<Task>(task.clone()).unwrap();
        }
        if let Some(schedule) = response.data.get("schedule") {
            serde_json::from_value::<Schedule>(schedule.clone()).unwrap();
        }
        if let Some(preload) = response.data.get("preload") {
            serde_json::from_value::<Vec<DurablePromise>>(preload.clone()).unwrap();
        }

        if step_number == 6 {
            assert_eq!(response.head.status, 200);
        }
        if step_number == 22 {
            assert_eq!(response.head.status, 422);
        }
    }
}

#[test]
fn task_parking_record_vectors_match_rust_reader() {
    let fixture = load("wire_vectors.json");
    let mut seen = 0;
    for case in fixture["recordVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        if !id.starts_with("task-parking-") {
            continue;
        }
        seen += 1;
        let decoded = serde_json::from_value::<Task>(case["json"].clone());
        if case["engine"]["action"] == "reject" {
            assert!(decoded.is_err(), "{id}");
            continue;
        }
        let task = decoded.unwrap_or_else(|error| panic!("{id}: {error}"));
        let encoded = serde_json::to_value(&task).unwrap();
        if case["engine"]["value"].is_null() {
            assert!(encoded.get("parked").is_none(), "{id}");
        } else {
            assert_eq!(encoded["parked"], case["engine"]["value"], "{id}");
        }
    }
    assert_eq!(seen, 5, "task parking vectors were not loaded");
}

#[test]
fn acquire_declaration_vectors_match_rust_encoder() {
    let fixture = load("wire_vectors.json");
    for case in fixture["acquireDeclarationVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let declaration: Vec<WorkerFunction> = case
            .get("declaration")
            .cloned()
            .map(|value| serde_json::from_value(value).unwrap())
            .unwrap_or_default();
        let data = TaskAcquireData {
            id: "run".to_owned(),
            version: 0,
            pid: "worker-1".to_owned(),
            ttl: 5_000,
            declaration,
        };
        let encoded = serde_json::to_value(&data).unwrap();
        let has_pairs = case
            .get("declaration")
            .and_then(Json::as_array)
            .is_some_and(|pairs| !pairs.is_empty());
        if has_pairs {
            let expected = &case["declaration"];
            assert_eq!(encoded["declaration"], *expected, "{id}");
        } else {
            // The engine's repeated field treats absent and empty identically.
            assert!(encoded.get("declaration").is_none(), "{id}");
        }
    }
}

#[test]
fn announce_vectors_match_rust_request_validation() {
    let fixture = load("wire_vectors.json");
    for case in fixture["announceVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let declaration = case
            .get("declaration")
            .cloned()
            .unwrap_or_else(|| json!([]));
        let parsed = serde_json::from_value::<WorkerAnnounceData>(json!({
            "group": case["group"],
            "declaration": declaration,
        }));
        assert_eq!(parsed.is_ok(), case["engine"]["action"] == "accept", "{id}");
        if let Ok(request) = parsed {
            let encoded = serde_json::to_value(&request).unwrap();
            assert_eq!(encoded["group"], case["group"], "{id}");
            if let Some(expected) = case.get("declaration") {
                assert_eq!(encoded["declaration"], *expected, "{id}");
            } else {
                assert!(encoded.get("declaration").is_none(), "{id}");
            }
        }
    }
}

#[test]
fn worker_declaration_lists_are_bounded() {
    for (count, accepted) in [(256, true), (257, false)] {
        let declaration: Vec<Json> = (0..count).map(|_| json!({ "function": "work" })).collect();
        let announce = serde_json::from_value::<WorkerAnnounceData>(json!({
            "group": "main",
            "declaration": declaration,
        }));
        assert_eq!(
            announce.is_ok(),
            accepted,
            "announce declaration length {count}"
        );
        let acquire = serde_json::from_value::<TaskAcquireData>(json!({
            "id": "run",
            "version": 0,
            "pid": "worker-1",
            "ttl": 5_000,
            "declaration": declaration,
        }));
        assert_eq!(
            acquire.is_ok(),
            accepted,
            "acquire declaration length {count}"
        );
    }

    let empty_function = serde_json::from_value::<WorkerFunction>(json!({ "function": "" }));
    assert!(
        empty_function.is_err(),
        "an empty function must be rejected"
    );
    let bad_version =
        serde_json::from_value::<WorkerFunction>(json!({ "function": "work", "version": "v2.1" }));
    assert!(bad_version.is_err(), "a dotted version must be rejected");
}

#[test]
fn version_tag_vectors_match_rust_validator() {
    let fixture = load("wire_vectors.json");
    for case in fixture["versionTagVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let accepted = validate_function_version(case["version"].as_str().unwrap()).is_ok();
        assert_eq!(accepted, case["engine"]["action"] == "accept", "{id}");
    }
}

#[test]
fn version_transport_vectors_match_rust_encoder() {
    let fixture = load("transport_vectors.json");
    for case in fixture["versionTransportVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let kind = case["kind"].as_str().unwrap();
        let body = build_http_body(
            kind,
            fixture["origin"].as_str().unwrap(),
            case["natsData"].clone(),
        );
        assert_eq!(body, case["httpBody"], "{id}: HTTP body");

        let encoded = match kind {
            "task.acquire" => {
                let request: TaskAcquireData =
                    serde_json::from_value(case["natsData"].clone()).unwrap();
                serde_json::to_value(request).unwrap()
            }
            "worker.announce" => {
                let request: WorkerAnnounceData =
                    serde_json::from_value(case["natsData"].clone()).unwrap();
                serde_json::to_value(request).unwrap()
            }
            other => panic!("{id}: unknown version transport kind {other}"),
        };
        assert_eq!(encoded, case["natsData"], "{id}: NATS data");
    }
}

#[test]
fn connect_task_parking_int64_fields_are_normalized() {
    let data = build_response_data(
        "task.get",
        "corr",
        &json!({ "task": {
            "id": "task-1",
            "state": "pending",
            "version": 0,
            "resumes": [],
            "parked": {
                "reason": "version_unavailable",
                "function": "work",
                "version": "v2",
                "subject": "nats://workers.main.v2",
                "dispatchCount": "3",
                "lastDispatchAt": "1700000000000"
            }
        }}),
    );
    let task: Task = serde_json::from_value(data["task"].clone()).unwrap();
    let parked = task.parked.expect("parked task");
    assert_eq!(parked.dispatch_count, 3);
    assert_eq!(parked.last_dispatch_at, 1_700_000_000_000);
}

#[test]
fn signal_vectors_have_a_connect_request_shape() {
    let fixture = load("wire_vectors.json");
    let cases = fixture["signalVectors"].as_array().unwrap();
    assert!(!cases.is_empty());

    for case in cases {
        let id = case["id"].as_str().unwrap();
        for step in case["steps"].as_array().unwrap() {
            let kind = step["kind"].as_str().unwrap();
            let data = &step["data"];
            let body = build_http_body(kind, "vec-origin", data.clone());
            assert_eq!(body["origin"], "vec-origin", "{id}: {kind}");

            match kind {
                "signal.send" => {
                    assert_eq!(body["inbox"], data["inbox"], "{id}");
                    assert_eq!(body["signal"], data["signal"], "{id}");
                    assert_eq!(body["messageId"], data["messageId"], "{id}");
                    assert_eq!(
                        body["payload"],
                        data.get("payload").cloned().unwrap_or_else(|| json!({})),
                        "{id}"
                    );
                    for field in ["timeoutAt", "generation", "inboxCapacity", "signalCapacity"] {
                        if data.get(field).is_some() {
                            assert_eq!(body[field], data[field], "{id}: {field}");
                        }
                    }
                }
                "signal.receive" => {
                    assert_eq!(body["inbox"], data["inbox"], "{id}");
                    assert_eq!(body["signal"], data["signal"], "{id}");
                    assert_eq!(
                        body["cursor"],
                        data.get("cursor").cloned().unwrap_or(json!(0)),
                        "{id}"
                    );
                    assert_eq!(
                        body["wait"],
                        data.get("wait").cloned().unwrap_or(json!(false)),
                        "{id}"
                    );
                }
                "signal.bind" => {
                    assert_eq!(body["inbox"], data["inbox"], "{id}");
                    assert_eq!(body["generation"], data["generation"], "{id}");
                    assert_eq!(body["taskId"], data["taskId"], "{id}");
                }
                "signal.receipt" => {
                    assert_eq!(body["inbox"], data["inbox"], "{id}");
                    assert_eq!(body["signal"], data["signal"], "{id}");
                    assert_eq!(body["messageId"], data["messageId"], "{id}");
                }
                "signal.close" => {
                    assert_eq!(body["inbox"], data["inbox"], "{id}");
                }
                other => panic!("unexpected signal vector kind {other}"),
            }
        }
    }
}
