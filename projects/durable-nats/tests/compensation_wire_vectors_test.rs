//! Reader for the compensation wire vectors in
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

fn compensation(response: &Json) -> &Json {
    &response["data"]["compensation"]
}

fn check_expectation(state: &OriginState, response: &Json, expected: &Json) {
    for (field, wanted) in expected.as_object().unwrap() {
        match field.as_str() {
            "status" => assert_eq!(response["head"]["status"], *wanted, "{response}"),
            "code" => assert_eq!(response["data"]["code"], *wanted, "{response}"),
            "created" => assert_eq!(response["data"]["created"], *wanted, "{response}"),
            "phase" => assert_eq!(compensation(response)["phase"], *wanted, "{response}"),
            "outcome" => assert_eq!(compensation(response)["outcome"], *wanted, "{response}"),
            "outcomeAbsent" => {
                assert!(wanted.as_bool().unwrap());
                assert!(compensation(response)["outcome"].is_null(), "{response}");
            }
            "rootState" => {
                assert_eq!(compensation(response)["rootState"], *wanted, "{response}")
            }
            "rootPromiseState" => {
                assert_eq!(response["data"]["promise"]["state"], *wanted, "{response}")
            }
            "actionState" => {
                assert_eq!(
                    compensation(response)["actions"][0]["state"],
                    *wanted,
                    "{response}"
                )
            }
            "secondActionState" => {
                assert_eq!(
                    compensation(response)["actions"][1]["state"],
                    *wanted,
                    "{response}"
                )
            }
            "actionOutcome" => {
                assert_eq!(
                    compensation(response)["actions"][0]["outcome"],
                    *wanted,
                    "{response}"
                )
            }
            "actionCount" => assert_eq!(
                compensation(response)["actions"].as_array().unwrap().len(),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            "actionGroup" => {
                assert_eq!(
                    compensation(response)["actions"][0]["group"],
                    *wanted,
                    "{response}"
                )
            }
            "reportCount" => assert_eq!(
                compensation(response)["actions"][0]["reports"]
                    .as_array()
                    .unwrap()
                    .len(),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            "reservedPrefix" => assert!(
                compensation(response)["actions"][0]["compensationChildId"]
                    .as_str()
                    .unwrap()
                    .starts_with(wanted.as_str().unwrap()),
                "{response}"
            ),
            "blockingActionId" => assert_eq!(
                compensation(response)["blockingActionId"],
                *wanted,
                "{response}"
            ),
            "externalWaitId" => {
                assert_eq!(
                    compensation(response)["externalWaitId"],
                    *wanted,
                    "{response}"
                )
            }
            "actionExternalWaitId" => {
                assert_eq!(
                    compensation(response)["actions"][0]["externalWaitId"],
                    *wanted,
                    "{response}"
                )
            }
            "interventionCount" => assert_eq!(
                compensation(response)["interventions"]
                    .as_array()
                    .map_or(0, Vec::len),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            "interventionStatus" => assert_eq!(
                compensation(response)["intervention"]["status"],
                *wanted,
                "{response}"
            ),
            "interventionAction" => assert_eq!(
                compensation(response)["intervention"]["actionId"],
                *wanted,
                "{response}"
            ),
            "allowedResolutions" => assert_eq!(
                compensation(response)["intervention"]["allowedResolutions"],
                *wanted,
                "{response}"
            ),
            "resolution" => assert_eq!(
                compensation(response)["intervention"]["resolution"],
                *wanted,
                "{response}"
            ),
            "winner" => assert_eq!(
                response["data"]["cancellation"]["winner"], *wanted,
                "{response}"
            ),
            "reasonKind" => {
                assert_eq!(response["data"]["reason"]["kind"], *wanted, "{response}")
            }
            "reasonWaitId" => {
                assert_eq!(response["data"]["reason"]["waitId"], *wanted, "{response}")
            }
            "compensationCount" => assert_eq!(
                state.compensations.len(),
                wanted.as_u64().unwrap() as usize,
                "{response}"
            ),
            other => panic!("unknown compensation vector expectation {other}"),
        }
    }
}

#[test]
fn compensation_vectors_match_the_engine() {
    let fixture = vectors();
    let cases = fixture["compensationVectors"].as_array().unwrap();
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
fn compensation_vectors_have_unique_ids() {
    let fixture = vectors();
    let cases = fixture["compensationVectors"].as_array().unwrap();
    let mut ids: Vec<&str> = cases
        .iter()
        .map(|case| case["id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), cases.len());
}

#[test]
fn compensation_vectors_cover_the_acceptance_surface() {
    let fixture = vectors();
    let cases = fixture["compensationVectors"].as_array().unwrap();
    for id in [
        "begin-declares-plan-and-reserved-child",
        "begin-retries-and-plan-conflict",
        "duplicate-action-ids-are-invalid-plan",
        "empty-actions-are-invalid-plan",
        "action-completion-settles-root-once",
        "settled-action-replays-across-lease-version",
        "permanent-failure-opens-intervention",
        "terminal-unknown-intervention-acknowledgment",
        "wait-blocks-root-settlement",
        "unknown-outcome-requires-resolution",
        "cancellation-interrupts-open-compensation",
        "completion-wins-before-cancel",
        "parallel-group-retains-success",
        "unsupported-version-and-bounds",
    ] {
        assert!(
            cases.iter().any(|case| case["id"] == id),
            "missing compensation vector {id}"
        );
    }
}
