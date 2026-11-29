use serde_json::{Value, json};

use super::*;

fn canonical(output_delta: &str) -> String {
    json!({
        "session_id": null,
        "state": "completed",
        "backend": "captured",
        "persistence": "process",
        "output_truncated": false,
        "output_incomplete": false,
        "output_terminal_safe": true,
        "full_output_handle": null,
        "exit_code": 101,
        "signal": null,
        "termination_indeterminate": false,
        "duration_ms": 900,
        "accepted_bytes": null,
        "error": null,
        "retry_guidance": null,
        "output_delta": output_delta,
    })
    .to_string()
}

fn projected(output_delta: &str) -> Value {
    let body = model_snapshot_content(&canonical(output_delta)).expect("a known envelope");
    serde_json::from_str(&body).expect("the projection is json")
}

#[test]
fn a_cargo_test_run_reaches_the_model_without_its_progress_or_passing_lines() {
    let output = "   Compiling a v1.0.0\n   Compiling b v1.0.0\n   Compiling c v1.0.0\n    Finished `test` profile in 3.0s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n\nrunning 4 tests\ntest one ... ok\ntest two ... ok\ntest three ... ok\ntest four ... FAILED\n\ntest result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
    let view = projected(output);
    assert_eq!(
        view["output_delta"],
        "[cargo: 3 progress lines omitted]\n    Finished `test` profile in 3.0s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n\nrunning 4 tests\n[3 passing tests omitted]\ntest four ... FAILED\n\ntest result: FAILED. 3 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
    );
    assert_eq!(view["exit_code"], 101, "the status is never rewritten");
}

#[test]
fn output_no_rule_recognizes_reaches_the_model_unchanged() {
    let output = "| Region | Revenue |\n| East | 1667.38 |\n";
    assert_eq!(projected(output)["output_delta"], output);
}

#[test]
fn every_request_projects_the_same_observation_to_the_same_bytes() {
    // History is projected again for each request; a projection that
    // drifted would break the provider's prompt-cache prefix.
    let stored = canonical("test a ... ok\ntest b ... ok\ntest c ... ok\n");
    let first = model_snapshot_content(&stored).expect("a known envelope");
    let second = model_snapshot_content(&stored).expect("a known envelope");
    assert_eq!(first, second);
    assert!(first.contains("[3 passing tests omitted]"));
}
