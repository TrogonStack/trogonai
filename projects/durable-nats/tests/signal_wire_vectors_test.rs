//! Reader for the signal inbox wire vectors in
//! `conformance/wire_vectors.json`.

use std::path::PathBuf;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use serde_json::Value as Json;

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "vec-origin";

fn vectors() -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("conformance/wire_vectors.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn call(state: &mut OriginState, kind: &str, data: &Json) -> Json {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "vec".to_owned(),
            version: VERSION.to_owned(),
            origin: ORIGIN.to_owned(),
            debug_time: None,
        },
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(state, &req, None, None, NOW, false).unwrap()).unwrap()
}

fn value_at<'a>(response: &'a Json, field: &str) -> Option<&'a Json> {
    response["data"]
        .get(field)
        .or_else(|| response["data"]["receipt"].get(field))
        .or_else(|| response["data"]["message"].get(field))
}

fn check_expectation(state: &OriginState, response: &Json, expected: &Json) {
    for (field, wanted) in expected.as_object().unwrap() {
        match field.as_str() {
            "status" => assert_eq!(response["head"]["status"], *wanted, "{response}"),
            "message" => match wanted.as_str().unwrap() {
                "null" => assert!(response["data"]["message"].is_null(), "{response}"),
                "present" => assert!(response["data"]["message"].is_object(), "{response}"),
                other => panic!("unknown message expectation {other}"),
            },
            "payload" => assert_eq!(
                response["data"]["message"]["payload"]["data"], *wanted,
                "{response}"
            ),
            "inboxExists" => assert_eq!(
                state.inboxes.contains_key("vec-inbox"),
                wanted.as_bool().unwrap(),
                "{response}"
            ),
            "inboxState" => assert_eq!(
                state.inboxes["vec-inbox"].state,
                wanted.as_str().unwrap(),
                "{response}"
            ),
            "messages" => assert_eq!(
                state.inboxes["vec-inbox"].messages.len(),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            _ => {
                let actual = value_at(response, field)
                    .unwrap_or_else(|| panic!("missing field {field} in {response}"));
                assert_eq!(actual, wanted, "{field} in {response}");
            }
        }
    }
}

#[test]
fn signal_vectors_match_the_engine() {
    let fixture = vectors();
    let cases = fixture["signalVectors"].as_array().unwrap();
    assert!(!cases.is_empty());

    for case in cases {
        let mut state = OriginState::new(ORIGIN);
        for step in case["steps"].as_array().unwrap() {
            let response = call(&mut state, step["kind"].as_str().unwrap(), &step["data"]);
            check_expectation(&state, &response, &step["expect"]);
        }
    }
}

#[test]
fn signal_vectors_have_unique_ids() {
    let fixture = vectors();
    let cases = fixture["signalVectors"].as_array().unwrap();
    let mut ids: Vec<&str> = cases
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), cases.len());
}

#[test]
fn signal_bind_vectors_cover_activation_and_terminal_rules() {
    let fixture = vectors();
    let cases = fixture["signalVectors"].as_array().unwrap();
    for id in [
        "bind-creates-activates-and-is-idempotent",
        "bind-terminal-is-workflow-finished",
        "bind-rejects-generation-zero",
    ] {
        assert!(
            cases.iter().any(|case| case["id"] == id),
            "missing bind vector {id}"
        );
    }
}
