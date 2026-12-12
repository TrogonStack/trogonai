//! Engine reader checks for the shared public wire vector corpus.
//!
//! The corpus is `conformance/wire_vectors.json`. Value, head, codec and
//! response cases pin what the engine accepts, rejects, normalizes and
//! emits. Legacy envelopes are read from `conformance/legacy/`.

use std::path::PathBuf;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{
    Promise, RawRequest, ResponseHead, Schedule, Task, TaskReleaseData, Value, VERSION,
};
use durable_nats::store::OriginState;
use serde::Deserialize;
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};
use validator::Validate;

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "vec-origin";

fn conformance_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("conformance")
}

fn vectors() -> Json {
    let path = conformance_dir().join("wire_vectors.json");
    serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap()
}

fn dispatch_json(state: &mut OriginState, kind: &str, data: &Json) -> Json {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: durable_nats::protocol::RequestHead {
            corr_id: "vec".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(state, &req, None, None, NOW, false).unwrap()).unwrap()
}

#[test]
fn value_vectors_match_engine_reader() {
    let fixture = vectors();
    for case in fixture["valueVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let input = case["json"].clone();
        let expected = &case["engine"];
        match serde_json::from_value::<Value>(input) {
            Ok(value) => {
                assert_eq!(expected["action"], "accept", "{id}: action");
                let normalized = serde_json::to_value(&value).unwrap();
                assert_eq!(
                    normalized, expected["normalized"],
                    "{id}: normalized engine Value"
                );
            }
            Err(_) => {
                assert_eq!(expected["action"], "reject", "{id}: action");
            }
        }
    }
}

#[test]
fn head_vectors_match_nats_admission() {
    let fixture = vectors();
    for case in fixture["headVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let head_json = case["head"].clone();
        let envelope = json!({
            "kind": "promise.get",
            "head": head_json,
            "data": { "id": "p" },
        });
        let req: RawRequest = serde_json::from_value(envelope).unwrap();
        let actual = durable_nats::validate::validate_nats_request_head(
            &req.head.origin,
            &req.head.corr_id,
            &req.head.version,
        );
        assert_eq!(
            actual.is_ok(),
            case["valid"].as_bool().unwrap(),
            "{id}: admission"
        );
    }
}

#[test]
fn future_request_version_is_accepted_without_negotiation() {
    let mut state = OriginState::new(ORIGIN);
    let req = RawRequest {
        kind: "promise.get".to_owned(),
        head: durable_nats::protocol::RequestHead {
            corr_id: "future".to_owned(),
            version: "9999-01-01".to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(r#"{"id":"missing"}"#.to_owned()).unwrap(),
    };
    let resp: Json =
        serde_json::from_slice(&dispatch(&mut state, &req, None, None, NOW, false).unwrap())
            .unwrap();
    assert_eq!(resp["head"]["status"], 404);
    assert_eq!(resp["head"]["version"], VERSION);
}

#[test]
fn codec_vectors_are_opaque_to_the_engine() {
    let fixture = vectors();
    for case in fixture["codecVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let value_json = case["value"].clone();
        let parsed = serde_json::from_value::<Value>(value_json.clone());
        let mut state = OriginState::new(ORIGIN);
        let resp = dispatch_json(
            &mut state,
            "promise.create",
            &json!({
                "id": format!("codec-{id}"),
                "timeoutAt": 1_700_086_400_000i64,
                "param": value_json,
                "tags": {},
            }),
        );
        match parsed {
            Ok(value) => {
                assert_eq!(resp["head"]["status"], 200, "{id}: engine status");
                assert_eq!(
                    resp["data"]["promise"]["param"],
                    serde_json::to_value(&value).unwrap(),
                    "{id}: engine stored param"
                );
            }
            Err(_) => {
                assert_eq!(resp["head"]["status"], 400, "{id}: engine status");
            }
        }
    }
}

#[test]
fn engine_error_response_matches_pinned_envelope() {
    let fixture = vectors();
    let case = fixture["responseVectors"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["id"] == "error-not-found")
        .unwrap();
    let actual: Json = serde_json::from_slice(&durable_nats::protocol::response(
        "promise.get",
        "c-err",
        404,
        "not found",
    ))
    .unwrap();
    assert_eq!(actual, case["envelope"]);
    let head: ResponseHead = serde_json::from_value(actual["head"].clone()).unwrap();
    assert_eq!(head.status, 404);
    assert_eq!(head.version, VERSION);
}

#[derive(Debug, Deserialize)]
struct LegacyEnvelope {
    kind: String,
    head: LegacyHead,
    data: Json,
}

#[derive(Debug, Deserialize)]
struct LegacyHead {
    #[serde(rename = "corrId")]
    corr_id: String,
    status: i32,
    version: String,
}

fn legacy_fixture() -> (Json, Json) {
    let dir = conformance_dir().join("legacy");
    let fixture: Json =
        serde_json::from_slice(&std::fs::read(dir.join("wire_scenario_legacy.json")).unwrap())
            .unwrap();
    let provenance: Json =
        serde_json::from_slice(&std::fs::read(dir.join("provenance.json")).unwrap()).unwrap();
    (fixture, provenance)
}

fn legacy_request(step: &Json) -> RawRequest {
    serde_json::from_value(step["request"].clone()).unwrap()
}

#[test]
fn legacy_fixture_has_pinned_provenance_and_readable_envelopes() {
    let (fixture, provenance) = legacy_fixture();
    let bytes = std::fs::read(conformance_dir().join("legacy/wire_scenario_legacy.json")).unwrap();
    let digest = format!("{:x}", Sha256::digest(&bytes));
    assert_eq!(provenance["sha256"], digest);
    assert_eq!(provenance["protocolVersion"], fixture["version"]);
    assert_eq!(
        provenance["steps"].as_u64().unwrap() as usize,
        fixture["steps"].as_array().unwrap().len()
    );

    for step in fixture["steps"].as_array().unwrap() {
        let request = legacy_request(step);
        assert_eq!(request.head.version, fixture["version"]);
        let response: LegacyEnvelope = serde_json::from_value(step["response"].clone()).unwrap();
        assert_eq!(response.kind, step["response"]["kind"]);
        assert_eq!(response.head.corr_id, request.head.corr_id);
        assert_eq!(response.head.version, fixture["version"]);
        assert!(response.head.status >= 200);

        if let Some(promise) = response.data.get("promise") {
            serde_json::from_value::<Promise>(promise.clone()).unwrap();
        }
        if let Some(task) = response.data.get("task") {
            serde_json::from_value::<Task>(task.clone()).unwrap();
        }
        if let Some(schedule) = response.data.get("schedule") {
            serde_json::from_value::<Schedule>(schedule.clone()).unwrap();
        }
        if let Some(preload) = response.data.get("preload") {
            serde_json::from_value::<Vec<Promise>>(preload.clone()).unwrap();
        }
    }
}

#[test]
fn legacy_step_6_is_readable_but_current_engine_rejects_it() {
    let (fixture, _) = legacy_fixture();
    let steps = fixture["steps"].as_array().unwrap();
    let mut state = OriginState::new("test-origin");
    for step in steps.iter().take(5) {
        let req = legacy_request(step);
        dispatch(&mut state, &req, None, None, NOW, false).unwrap();
    }
    let step6 = steps.iter().find(|step| step["step"] == 6).unwrap();
    assert_eq!(step6["response"]["head"]["status"], 200);
    let req = legacy_request(step6);
    let resp: Json =
        serde_json::from_slice(&dispatch(&mut state, &req, None, None, NOW, false).unwrap())
            .unwrap();
    assert_eq!(resp["head"]["status"], 422);
    assert_eq!(resp["data"], "awaited promise is not external");
}

#[test]
fn legacy_step_22_is_readable_but_current_engine_returns_400() {
    let (fixture, _) = legacy_fixture();
    let steps = fixture["steps"].as_array().unwrap();
    let mut state = OriginState::new("test-origin");
    let create = json!({
        "id": "promise-existing-bare",
        "timeoutAt": 1_700_086_400_000i64,
        "param": {},
        "tags": {},
    });
    let resp = dispatch_json(&mut state, "promise.create", &create);
    assert_eq!(resp["head"]["status"], 200);

    let step22 = steps.iter().find(|step| step["step"] == 22).unwrap();
    assert_eq!(step22["response"]["head"]["status"], 422);
    let req = legacy_request(step22);
    let resp: Json =
        serde_json::from_slice(&dispatch(&mut state, &req, None, None, NOW, false).unwrap())
            .unwrap();
    assert_eq!(resp["head"]["status"], 400);
    assert_eq!(resp["data"], "bad request");
}

#[test]
fn retry_decision_vectors_match_engine_reader() {
    let fixture = vectors();
    for case in fixture["retryDecisionVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let input = case["json"].clone();
        let accepted = serde_json::from_value::<TaskReleaseData>(input)
            .map(|data| data.validate().is_ok())
            .unwrap_or(false);
        assert_eq!(
            accepted,
            case["engine"]["action"] == "accept",
            "{id}: retry decision reader action"
        );
    }
}
