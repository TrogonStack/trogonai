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

fn run(command: &str) -> String {
    json!({"action": "run", "command": command}).to_string()
}

fn projected_for(command: &str, output_delta: &str) -> Value {
    let body =
        model_snapshot_content(&canonical(output_delta), rewrites_output(&run(command))).expect("a known envelope");
    serde_json::from_str(&body).expect("the projection is json")
}

fn projected(output_delta: &str) -> Value {
    projected_for("cargo test", output_delta)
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
    let rewrite = rewrites_output(&run("cargo test"));
    let first = model_snapshot_content(&stored, rewrite).expect("a known envelope");
    let second = model_snapshot_content(&stored, rewrite).expect("a known envelope");
    assert_eq!(first, second);
    assert!(first.contains("[3 passing tests omitted]"));
}

const UNITTEST_VERBOSE: &str = "test_a (t.T.test_a) ... ok\ntest_b (t.T.test_b) ... ok\ntest_c (t.T.test_c) ... ok\ntest_d (t.T.test_d) ... ok\n\nRan 4 tests in 0.001s\n\nOK\n";

#[test]
fn a_test_run_still_has_its_passing_lines_collapsed() {
    for command in [
        "python -m unittest -v",
        "cd tests && python -m unittest -v",
        "./run_tests.sh 2>&1 | tee log",
    ] {
        let view = projected_for(command, UNITTEST_VERBOSE);
        assert!(
            view["output_delta"].as_str().unwrap().contains("passing tests omitted"),
            "{command}"
        );
    }
}

#[test]
fn a_saved_log_read_back_keeps_every_passing_line() {
    // A task that needs the verbose log checks its lines; a marker in their
    // place made the model read the file again and again.
    for command in [
        "cat test-output.txt",
        "/bin/cat test-output.txt",
        "python -m unittest -v > out.txt 2>&1; cat out.txt",
        "tail -n 40 test-output.txt",
        "grep ok test-output.txt",
        "env LC_ALL=C sed -n 1,40p test-output.txt",
    ] {
        assert_eq!(
            projected_for(command, UNITTEST_VERBOSE)["output_delta"],
            UNITTEST_VERBOSE,
            "{command}"
        );
    }
}

#[test]
fn a_quoted_separator_or_program_name_is_not_a_display_command() {
    let view = projected_for("python -m unittest -v -k 'cat | head'", UNITTEST_VERBOSE);
    assert!(view["output_delta"].as_str().unwrap().contains("passing tests omitted"));
}

#[test]
fn a_command_that_cannot_be_read_keeps_its_output_as_printed() {
    assert_eq!(
        projected_for("cat 'unclosed", UNITTEST_VERBOSE)["output_delta"],
        UNITTEST_VERBOSE
    );
}

#[test]
fn a_call_with_no_command_is_rewritten_as_before() {
    assert!(rewrites_output(r#"{"action":"interact","session_id":"s1"}"#));
}

#[test]
fn a_running_results_note_and_notice_reach_the_model() {
    let mut running: Value = serde_json::from_str(&canonical("")).expect("json");
    running["state"] = json!("running");
    running["session_id"] = json!("shell-7");
    running["note"] = json!("still running");
    running["notice"] = json!("cut");
    let body = model_snapshot_content(&running.to_string(), true).expect("a known envelope");
    let projected: Value = serde_json::from_str(&body).expect("the projection is json");
    assert_eq!(projected["note"], "still running");
    assert_eq!(projected["notice"], "cut");
}

const HANDLE: &str = "command-replay-0000.bin";

/// A completed result with saved output, with `fields` changed, as the model sees it.
fn projected_saved(output_delta: &str, rewrite: bool, fields: Value) -> Value {
    let mut stored: Value = serde_json::from_str(&canonical(output_delta)).expect("json");
    stored["full_output_handle"] = json!(HANDLE);
    for (key, value) in fields.as_object().expect("an object") {
        stored[key] = value.clone();
    }
    let body = model_snapshot_content(&stored.to_string(), rewrite).expect("a known envelope");
    serde_json::from_str(&body).expect("the projection is json")
}

#[test]
fn complete_output_reaches_the_model_without_a_handle_or_the_safe_flag() {
    // History is re-sent on every request, and reading the handle would only
    // return the text already shown.
    let view = projected_saved("1 passed\n", true, json!({}));
    assert!(view.get("full_output_handle").is_none(), "{view}");
    assert!(view.get("output_terminal_safe").is_none(), "{view}");
    assert_eq!(view["output_delta"], "1 passed\n");
}

#[test]
fn output_the_model_sees_only_part_of_keeps_its_handle() {
    for fields in [
        json!({"output_truncated": true}),
        json!({"output_incomplete": true}),
        json!({"state": "running", "session_id": "shell-7"}),
        // The last result of a command first reported as running holds only
        // what it printed since then.
        json!({"session_id": "shell-7"}),
        json!({"state": "stopped"}),
        json!({"state": "lost"}),
    ] {
        let view = projected_saved("tail\n", false, fields.clone());
        assert_eq!(view["full_output_handle"], HANDLE, "{fields}");
        assert_eq!(view["output_terminal_safe"], true, "{fields}");
    }
}

#[test]
fn output_with_collapsed_lines_keeps_its_handle() {
    let view = projected_saved(UNITTEST_VERBOSE, true, json!({}));
    assert!(view["output_delta"].as_str().unwrap().contains("passing tests omitted"));
    assert_eq!(view["full_output_handle"], HANDLE);
}

#[test]
fn output_that_is_not_terminal_safe_says_so() {
    let view = projected_saved("x", false, json!({"output_terminal_safe": false}));
    assert_eq!(view["output_terminal_safe"], false);
}
