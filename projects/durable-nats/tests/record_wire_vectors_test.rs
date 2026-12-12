//! Engine reader checks for the additive promise and task record vectors in
//! `conformance/wire_vectors.json`.

use std::path::PathBuf;

use durable_nats::protocol::{Promise, Task};
use serde_json::{json, Value as Json};

fn vectors() -> Json {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("conformance/wire_vectors.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn record_vectors_match_engine_reader() {
    let fixture = vectors();
    for case in fixture["recordVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let expected = &case["engine"];
        let input = case["json"].clone();
        let (accepted, actual) = match case["record"].as_str().unwrap() {
            "promise" => match serde_json::from_value::<Promise>(input) {
                Ok(record) => (true, serde_json::to_value(record).unwrap()),
                Err(_) => (false, Json::Null),
            },
            "task" => match serde_json::from_value::<Task>(input) {
                Ok(record) => (true, serde_json::to_value(record).unwrap()),
                Err(_) => (false, Json::Null),
            },
            other => panic!("{id}: unknown record kind {other}"),
        };

        if expected["action"] == "reject" {
            assert!(!accepted, "{id}: engine must reject the record");
            continue;
        }
        assert!(accepted, "{id}: engine must accept the record");
        let field = expected["field"].as_str().unwrap();
        let expected_value = &expected["value"];
        if expected_value.is_null() {
            assert!(
                actual.get(field).is_none(),
                "{id}: {field} must be omitted when absent"
            );
        } else {
            assert_eq!(actual.get(field), Some(expected_value), "{id}: {field}");
        }
    }
}

#[test]
fn record_vectors_cover_both_fields_and_both_actions() {
    let fixture = vectors();
    let cases = fixture["recordVectors"].as_array().unwrap();
    for (record, field) in [
        ("promise", "settlementSeq"),
        ("task", "attempt"),
        ("task", "attemptCount"),
    ] {
        assert!(cases.iter().any(|case| case["record"] == record
            && case["engine"]["action"] == "accept"
            && case["engine"]["field"] == field
            && case["engine"]["value"].is_number()));
        assert!(cases
            .iter()
            .any(|case| case["record"] == record && case["engine"]["action"] == "reject"));
        assert!(cases.iter().any(|case| case["record"] == record
            && case["engine"]["action"] == "accept"
            && case["engine"]["field"] == field
            && case["engine"]["value"].is_null()));
    }
    assert!(cases
        .iter()
        .any(|case| case["json"].get("settlementSeq") == Some(&json!(null))));
    assert!(cases
        .iter()
        .any(|case| case["json"].get("attempt") == Some(&json!(null))));
    assert!(cases
        .iter()
        .any(|case| case["json"].get("attemptCount") == Some(&json!(null))));
}
