//! Replays `tests/parity/session_format.json` through the port.
#![allow(clippy::expect_used, clippy::panic)]

use serde_json::Value;
use trogonai_harness_session::{
    SchemaVersion, SessionFormatError, WorkspaceRoot, parse_schema_version, parse_stored_session, parse_workspace_root,
};
use trogonai_harness_types::history::HistoryTurn;

const FIXTURE: &str = include_str!("parity/session_format.json");

struct Case<'a> {
    index: usize,
    value: &'a Value,
}

impl Case<'_> {
    fn function(&self) -> &str {
        self.str_field("function")
    }

    fn input(&self) -> &str {
        self.str_field("input")
    }

    fn str_field(&self, name: &str) -> &str {
        self.value
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("case {} lacks string field {name}", self.index))
    }

    fn error_name(&self) -> Option<&str> {
        self.value.get("error_name").and_then(Value::as_str)
    }

    fn output(&self) -> Option<&str> {
        self.value.get("output").and_then(Value::as_str)
    }

    fn output_null(&self) -> bool {
        self.value.get("output_null").and_then(Value::as_bool).unwrap_or(false)
    }
}

fn matches_error(actual: &SessionFormatError, zig_name: &str) -> bool {
    matches!(
        (actual, zig_name),
        (SessionFormatError::Malformed, "InvalidSessionFormat")
            | (SessionFormatError::UnsupportedSchema { .. }, "UnsupportedSessionSchema")
    )
}

fn assert_error(index: usize, function: &str, actual: &SessionFormatError, zig_name: &str) {
    assert!(
        matches_error(actual, zig_name),
        "case {index} ({function}): port {actual:?}, reference {zig_name}"
    );
}

fn assert_root(index: usize, actual: Option<&WorkspaceRoot>, raw: Option<&str>) {
    let expected = raw.and_then(WorkspaceRoot::new);
    assert_eq!(
        actual.map(WorkspaceRoot::as_str),
        expected.as_ref().map(WorkspaceRoot::as_str),
        "case {index}"
    );
}

fn replay_workspace(case: &Case<'_>) {
    match parse_workspace_root(case.input()) {
        Ok(root) => {
            assert!(
                case.error_name().is_none(),
                "case {}: reference refused, port accepted",
                case.index
            );
            if case.output_null() {
                assert!(root.is_none(), "case {}", case.index);
            } else {
                assert_root(case.index, root.as_ref(), case.output());
            }
        }
        Err(error) => {
            let name = case
                .error_name()
                .unwrap_or_else(|| panic!("case {}: port refused, reference accepted", case.index));
            assert_error(case.index, case.function(), &error, name);
        }
    }
}

fn replay_schema(case: &Case<'_>) {
    match parse_schema_version(case.input()) {
        Ok(version) => {
            let tag = match version {
                SchemaVersion::V1 => "v1",
                SchemaVersion::V2 => "v2",
            };
            assert_eq!(tag, case.str_field("output"), "case {}", case.index);
        }
        Err(error) => {
            let name = case
                .error_name()
                .unwrap_or_else(|| panic!("case {}: port refused, reference accepted", case.index));
            assert_error(case.index, case.function(), &error, name);
        }
    }
}

fn replay_stored(case: &Case<'_>) {
    match parse_stored_session(case.input()) {
        Ok(stored) => {
            assert!(
                case.error_name().is_none(),
                "case {}: reference refused, port accepted",
                case.index
            );
            assert_eq!(stored.id.as_str(), case.str_field("id"), "case {}", case.index);
            if case
                .value
                .get("workspace_absent")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                assert!(stored.workspace_root.is_none(), "case {}", case.index);
            } else {
                assert_root(
                    case.index,
                    stored.workspace_root.as_ref(),
                    case.value.get("workspace_root").and_then(Value::as_str),
                );
            }
            assert_eq!(
                stored.created_at.as_millis(),
                case.value["created_at_ms"].as_i64().expect("created_at_ms"),
                "case {}",
                case.index
            );
            assert_eq!(
                stored.updated_at.as_millis(),
                case.value["updated_at_ms"].as_i64().expect("updated_at_ms"),
                "case {}",
                case.index
            );
            assert_eq!(
                stored.conversation_language.as_str(),
                case.str_field("language"),
                "case {}",
                case.index
            );
            assert_eq!(
                stored.token_usage.input,
                case.value["input_tokens"].as_u64().expect("input_tokens"),
                "case {}",
                case.index
            );
            assert_eq!(
                stored.token_usage.output,
                case.value["output_tokens"].as_u64().expect("output_tokens"),
                "case {}",
                case.index
            );
            assert_eq!(
                stored.token_usage.web_search_requests,
                case.value["web_search_requests"].as_u64().expect("web_search_requests"),
                "case {}",
                case.index
            );
            let turns = case.value["turns"].as_array().expect("turns");
            assert_eq!(stored.history.len(), turns.len(), "case {}", case.index);
            for (turn, expected) in stored.history.iter().zip(turns) {
                assert_turn(case.index, turn, expected);
            }
        }
        Err(error) => {
            let name = case
                .error_name()
                .unwrap_or_else(|| panic!("case {}: port refused, reference accepted", case.index));
            assert_error(case.index, case.function(), &error, name);
        }
    }
}

fn assert_turn(index: usize, turn: &HistoryTurn, expected: &Value) {
    let kind = expected["kind"].as_str().expect("kind");
    match (kind, turn) {
        ("assistant", HistoryTurn::Assistant(turn)) => {
            assert_eq!(turn.user.text, field(expected, "user"), "case {index}");
            assert_eq!(turn.assistant, field(expected, "assistant"), "case {index}");
        }
        ("interrupted", HistoryTurn::Interrupted(turn)) => {
            assert_eq!(turn.user.text, field(expected, "user"), "case {index}");
            assert_eq!(
                turn.assistant.as_deref(),
                expected.get("assistant").and_then(Value::as_str),
                "case {index}"
            );
        }
        ("compacted_summary", HistoryTurn::CompactedSummary(turn)) => {
            assert_eq!(turn.summary, field(expected, "summary"), "case {index}");
            assert_eq!(
                turn.removed_turn_count,
                usize_field(expected, "removed_turn_count"),
                "case {index}"
            );
            assert_eq!(
                turn.compaction_count,
                usize_field(expected, "compaction_count"),
                "case {index}"
            );
            assert_eq!(
                turn.legacy.root_user_messages_complete,
                expected["messages_complete"].as_bool().expect("messages_complete"),
                "case {index}"
            );
            assert_eq!(
                turn.legacy.permission_feedback_complete,
                expected["feedback_complete"].as_bool().expect("feedback_complete"),
                "case {index}"
            );
        }
        _ => panic!("case {index}: port {turn:?} is not reference kind {kind}"),
    }
}

fn field<'a>(value: &'a Value, name: &str) -> &'a str {
    value
        .get(name)
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("turn lacks string field {name}"))
}

fn usize_field(value: &Value, name: &str) -> usize {
    let raw = value
        .get(name)
        .and_then(Value::as_u64)
        .unwrap_or_else(|| panic!("turn lacks {name}"));
    usize::try_from(raw).expect("count fits usize")
}

fn replay(case: &Case<'_>) {
    match case.function() {
        "parseWorkspaceRoot" => replay_workspace(case),
        "parseLegacySchemaVersion" => replay_schema(case),
        "parseStoredSession" => replay_stored(case),
        other => panic!("case {}: unknown function {other}", case.index),
    }
}

#[test]
fn the_fixture_records_its_source_commit() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    assert_eq!(fixture["unit"], "session_format");
    assert!(
        fixture["source_commit"]
            .as_str()
            .is_some_and(|commit| commit.len() == 40),
        "fixture records its source commit"
    );
    assert!(fixture["cases"].as_array().is_some_and(|cases| !cases.is_empty()));
}

#[test]
fn every_case_matches_the_conformance_fixture() {
    let fixture: Value = serde_json::from_str(FIXTURE).expect("fixture is JSON");
    let cases = fixture["cases"].as_array().expect("fixture has a cases array");
    for (index, value) in cases.iter().enumerate() {
        replay(&Case { index, value });
    }
}
