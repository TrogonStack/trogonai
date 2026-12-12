//! Reader for the cancellation wire vectors in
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

fn cancellation_field<'a>(response: &'a Json, field: &str) -> Option<&'a Json> {
    response["data"]["cancellation"].get(field)
}

fn check_expectation(state: &OriginState, response: &Json, step: &Json, expected: &Json) {
    for (field, wanted) in expected.as_object().unwrap() {
        match field.as_str() {
            "status" => assert_eq!(response["head"]["status"], *wanted, "{response}"),
            "code" => assert_eq!(response["data"]["code"], *wanted, "{response}"),
            "created" => assert_eq!(response["data"]["created"], *wanted, "{response}"),
            "createdAbsent" => {
                assert!(wanted.as_bool().unwrap());
                assert!(response["data"].get("created").is_none(), "{response}");
            }
            "winner" | "stage" | "rootState" | "cancelId" | "acceptedAt" => {
                assert_eq!(
                    cancellation_field(response, field)
                        .unwrap_or_else(|| panic!("missing {field} in {response}")),
                    wanted,
                    "{field} in {response}"
                );
            }
            "reasonCode" => assert_eq!(
                response["data"]["cancellation"]["reason"]["code"], *wanted,
                "{response}"
            ),
            "recordReasonCode" => assert_eq!(
                response["data"]["cancellation"]["reason"]["code"], *wanted,
                "{response}"
            ),
            "requesterAuthenticated" => assert_eq!(
                response["data"]["cancellation"]["reason"]["requesterAuthenticated"], *wanted,
                "{response}"
            ),
            "effectCertainty" => assert_eq!(
                response["data"]["cancellation"]["effect"]["certainty"], *wanted,
                "{response}"
            ),
            "leasePid" => assert_eq!(
                response["data"]["cancellation"]["lease"]["pid"], *wanted,
                "{response}"
            ),
            "leaseVersion" => assert_eq!(
                response["data"]["cancellation"]["lease"]["version"], *wanted,
                "{response}"
            ),
            "taskVersion" => assert_eq!(response["data"]["task"]["version"], *wanted, "{response}"),
            "noticeStage" => assert_eq!(
                response["data"]["cancellations"][0]["stage"], *wanted,
                "{response}"
            ),
            "recordStage" => assert_eq!(
                state.cancellations["vec-run"].stage,
                wanted.as_str().unwrap(),
                "{response}"
            ),
            "reconciliationOutcome" => assert_eq!(
                response["data"]["cancellation"]["reconciliation"]["outcome"], *wanted,
                "{response}"
            ),
            "childExists" => {
                let id = step["data"]["id"].as_str().unwrap();
                assert_eq!(
                    state.promises.contains_key(id),
                    wanted.as_bool().unwrap(),
                    "{response}"
                );
            }
            "cancellationCount" => assert_eq!(
                state.cancellations.len(),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            "runState" => assert_eq!(
                state.promises["vec-run"].state,
                wanted.as_str().unwrap(),
                "{response}"
            ),
            "reasonKind" => assert_eq!(response["data"]["reason"]["kind"], *wanted, "{response}"),
            "reasonAction" => {
                assert_eq!(response["data"]["reason"]["action"], *wanted, "{response}")
            }
            "reasonAuthority" => assert_eq!(
                response["data"]["reason"]["authority"], *wanted,
                "{response}"
            ),
            "markerId" => assert_eq!(
                response["data"]["reason"]["markerId"], *wanted,
                "{response}"
            ),
            "cancellationCancelId" => assert_eq!(
                response["data"]["cancellation"]["cancelId"], *wanted,
                "{response}"
            ),
            "ackDigest" | "reconcileDigest" => assert_eq!(
                cancellation_field(response, field).and_then(Json::as_str),
                wanted.as_str(),
                "{response}"
            ),
            other => panic!("unknown cancel vector expectation {other}"),
        }
    }
}

#[test]
fn cancel_vectors_match_the_engine() {
    let fixture = vectors();
    let cases = fixture["cancelVectors"].as_array().unwrap();
    assert!(!cases.is_empty());

    for case in cases {
        let mut state = OriginState::new(ORIGIN);
        for step in case["steps"].as_array().unwrap() {
            let response = call(&mut state, step["kind"].as_str().unwrap(), &step["data"]);
            check_expectation(&state, &response, step, &step["expect"]);
        }
    }
}

#[test]
fn cancel_vectors_have_unique_ids() {
    let fixture = vectors();
    let cases = fixture["cancelVectors"].as_array().unwrap();
    let mut ids: Vec<&str> = cases
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), cases.len());
}

#[test]
fn cancel_vectors_cover_the_acceptance_surface() {
    let fixture = vectors();
    let cases = fixture["cancelVectors"].as_array().unwrap();
    for id in [
        "request-pending-accepted",
        "request-retry-same-intent",
        "request-same-id-different-intent",
        "request-different-cancel-id-returns-first",
        "request-already-settled-completed-first",
        "late-child-create-parent-canceled",
        "detached-child-create-allowed",
        "heartbeat-observes-lease-holder",
        "ack-requires-recorded-lease-holder",
        "ack-and-reconcile",
        "ack-never-acquired-is-not-acquired",
        "inspect-pending-marker-needs-reconcile",
        "request-unsupported-reason-version",
        "request-missing-run",
    ] {
        assert!(
            cases.iter().any(|case| case["id"] == id),
            "missing cancel vector {id}"
        );
    }
}
