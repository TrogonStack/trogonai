//! Drives the real `trogonai-agent` binary through `trogonai-agent ask` against the scripted provider and
//! reads the process exit code a script would branch on.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

fn ask_command(profile: &Profile) -> Command {
    let mut command = Command::new(agent_binary::path());
    command
        .arg("ask")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace());
    // A named component that is missing stops the binary before any test runs,
    // so name it only once `mise run components` has built it. The contract
    // tests that need it are ignored without it.
    let checker = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../target/components/trogonai-contract-checker.wasm");
    if !cfg!(trogonai_embedded_contract_checker) && checker.is_file() {
        command.env("TROGONAI_AGENT_CONTRACT_CHECKER_COMPONENT", checker);
    }
    command
}

fn ask(profile: &Profile, args: &[&str]) -> Output {
    ask_command(profile)
        .args(args)
        .args(["--", "Answer the fixture request."])
        .output()
        .expect("the actual trogonai binary runs")
}

fn code(output: &Output) -> i32 {
    output.status.code().unwrap_or_else(|| {
        panic!(
            "ended by a signal: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

/// The last JSON line a `--json` or `stream-json` run wrote.
fn result(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout
        .lines()
        .last()
        .unwrap_or_else(|| panic!("no result line; stderr={}", String::from_utf8_lossy(&output.stderr)));
    serde_json::from_str(last).unwrap_or_else(|_| panic!("{stdout}"))
}

#[test]
fn a_flag_ask_cannot_use_exits_2_before_any_model_call() {
    let provider = Provider::new(vec![Reply::Text("unexpected request")]);
    let profile = Profile::new("exit-usage", Some(provider.url()), false);
    for args in [
        &["--json", "--bogus"][..],
        &["--json", "--max-duration", "0"],
        &["--json", "--yolo", "--deny", "bash"],
    ] {
        let output = ask(&profile, args);
        assert_eq!(code(&output), 2, "{args:?}");
        assert_eq!(result(&output)["exit_code"], 2, "{args:?}");
    }
    assert_eq!(provider.request_count(), 0);
}

#[test]
fn a_provider_refusal_exits_4_and_says_so_in_the_result() {
    let provider = Provider::new(vec![Reply::Refusal("the fixture refuses this request")]);
    let profile = Profile::new("exit-provider", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save"]);

    assert_eq!(code(&output), 4, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(result(&output)["exit_code"], 4);
}

#[test]
fn a_turn_that_runs_out_of_steps_exits_6() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "step-1",
            name: "glob_files",
            arguments: json!({"pattern":"*.md"}),
        },
        Reply::Tool {
            id: "step-2",
            name: "glob_files",
            arguments: json!({"pattern":"*.txt"}),
        },
        Reply::Text("never reached"),
    ]);
    let profile = Profile::new("exit-steps", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save", "--config", "max_agent_steps=1"]);

    assert_eq!(code(&output), 6, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(result(&output)["exit_code"], 6);
}

#[test]
fn an_ask_mode_run_that_needs_approval_stops_at_the_first_call_and_exits_1() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "w1",
            name: "write_file",
            arguments: json!({"path":"made.txt","content":"hi"}),
        },
        Reply::Shell {
            id: "s1",
            command: "touch made.txt",
        },
        Reply::Text("done"),
    ]);
    let profile = Profile::new("exit-ask-permission", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save"]);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert_eq!(code(&output), 1, "stderr={stderr}");
    let result = result(&output);
    assert_eq!(result["exit_code"], 1);
    assert_eq!(result["error"], "NonInteractivePermissionRequired");
    assert_eq!(result["tool_calls"][0]["name"], "write_file", "{result}");
    assert_eq!(result["tool_calls"][0]["status"], "error", "{result}");
    assert_eq!(result["tool_calls"].as_array().map(Vec::len), Some(1), "{result}");
    assert_eq!(
        provider.request_count(),
        1,
        "the model was asked again after the refusal"
    );
    assert!(
        stderr.contains("permission required for tool execution in noninteractive mode"),
        "{stderr}"
    );
    assert!(stderr.contains("rerun with --auto"), "{stderr}");
    assert!(!profile.workspace().join("made.txt").exists());
}

#[test]
fn an_ask_mode_stop_streams_an_ending_for_every_call_it_streamed_as_started() {
    let provider = Provider::new(vec![
        Reply::Shell {
            id: "s1",
            command: "touch made.txt",
        },
        Reply::Text("done"),
    ]);
    let profile = Profile::new("exit-ask-permission-stream", Some(provider.url()), false);
    let output = ask(&profile, &["--output-format", "stream-json", "--no-save"]);
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert_eq!(code(&output), 1, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(result(&output)["error"], "NonInteractivePermissionRequired");
    let events: Vec<Value> = stdout
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .collect();
    let calls = |kind: &str| -> Vec<Value> {
        events
            .iter()
            .filter(|envelope| envelope["event"]["type"] == kind)
            .map(|envelope| envelope["event"]["call_id"].clone())
            .collect()
    };
    assert_eq!(calls("tool_started"), vec![json!("s1")], "{stdout}");
    assert_eq!(calls("tool_finished"), calls("tool_started"), "{stdout}");
    assert!(!profile.workspace().join("made.txt").exists());
}

#[test]
fn a_run_longer_than_max_duration_is_stopped_and_exits_124() {
    let provider = Provider::new(vec![Reply::PendingStream("the answer starts and never ends")]);
    let profile = Profile::new("exit-max-duration", Some(provider.url()), false);
    let started = Instant::now();
    let output = ask(
        &profile,
        &["--output-format", "stream-json", "--no-save", "--max-duration", "2"],
    );

    assert!(
        started.elapsed() < Duration::from_secs(20),
        "the run was not stopped at its deadline"
    );
    assert_eq!(code(&output), 124, "stderr={}", String::from_utf8_lossy(&output.stderr));
    let result = result(&output);
    assert_eq!(result["type"], "result");
    assert_eq!(result["exit_code"], 124);
    assert_eq!(result["error"], "TimedOut");
}

#[test]
fn a_run_that_finishes_inside_max_duration_is_not_cut_short() {
    let provider = Provider::new(vec![Reply::Text("done in time")]);
    let profile = Profile::new("exit-max-duration-ok", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save", "--max-duration", "60"]);

    assert_eq!(code(&output), 0, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(result(&output)["output"], "done in time");
}

fn time_note_sent(provider: &Provider) -> bool {
    provider.requests().iter().any(|request| {
        request
            .to_string()
            .contains("This run stops at its time limit in about 60 minutes")
    })
}

#[test]
fn a_run_with_max_duration_tells_the_model_how_long_it_has() {
    let provider = Provider::new(vec![Reply::Text("done in time")]);
    let profile = Profile::new("max-duration-told", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save", "--max-duration", "3600"]);

    assert_eq!(code(&output), 0, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert!(time_note_sent(&provider), "requests={:?}", provider.requests());
}

#[test]
fn a_run_without_max_duration_is_told_of_no_limit() {
    let provider = Provider::new(vec![Reply::Text("done")]);
    let profile = Profile::new("max-duration-untold", Some(provider.url()), false);
    let output = ask(&profile, &["--json", "--no-save"]);

    assert_eq!(code(&output), 0, "stderr={}", String::from_utf8_lossy(&output.stderr));
    assert!(!time_note_sent(&provider));
    assert!(
        !provider
            .requests()
            .iter()
            .any(|request| request.to_string().contains("time limit"))
    );
}

fn contract_ask(profile: &Profile, args: &[&str]) -> Output {
    ask_command(profile)
        .args(args)
        .arg("--contract")
        .arg(profile.home().join("contract.json"))
        .args(["--", "Check the fixture."])
        .output()
        .unwrap()
}

fn tool_step() -> Reply {
    Reply::Tool {
        id: "step",
        name: "glob_files",
        arguments: json!({"pattern":"*.md"}),
    }
}

#[test]
#[cfg_attr(
    not(trogonai_embedded_contract_checker),
    ignore = "needs target/components/trogonai-contract-checker.wasm"
)]
fn final_verification_uses_the_files_at_the_step_limit_even_after_an_earlier_pass() {
    let provider = Provider::new(vec![
        Reply::Text("ready"),
        tool_step(),
        tool_step(),
        tool_step(),
        tool_step(),
    ]);
    let profile = Profile::new("final-verification", Some(provider.url()), false);
    let artifact = profile.workspace().join("report.txt");
    let log = profile.workspace().join("evaluations");
    std::fs::write(&artifact, "correct").unwrap();
    let protected = profile.workspace().join("reference.txt");
    std::fs::write(&protected, "original reference").unwrap();
    let contract = json!({
        "id":"verify-report", "goal":"report.txt contains the correct value",
        "verify_on_step_limit":true, "protect":["reference.txt"],
        "checks":[{"id":"contents","run":["/bin/sh","-c","echo checked >> evaluations && grep -qx correct report.txt"]}]
    });
    std::fs::write(profile.home().join("contract.json"), contract.to_string()).unwrap();
    // Spend a normal completion claim before resuming the same session.
    let first = contract_ask(&profile, &["--json"]);
    assert_eq!(code(&first), 0, "{}", String::from_utf8_lossy(&first.stderr));
    assert!(result(&first).get("final_verification").is_none());
    let id = profile.only_session_id();
    let resume = ["--json", "--resume-id", &id, "--config", "max_agent_steps=1"];
    let passed = contract_ask(&profile, &resume);
    assert_eq!(code(&passed), 6, "{}", String::from_utf8_lossy(&passed.stderr));
    assert_eq!(result(&passed)["final_verification"], "passed");
    let without_contract_file = ask(&profile, &resume);
    assert_eq!(code(&without_contract_file), 6);
    assert!(result(&without_contract_file).get("final_verification").is_none());
    std::fs::write(&artifact, "incorrect").unwrap();
    let failed = contract_ask(
        &profile,
        &[
            "--output-format",
            "stream-json",
            "--resume-id",
            &id,
            "--config",
            "max_agent_steps=1",
        ],
    );
    assert_eq!(code(&failed), 6, "{}", String::from_utf8_lossy(&failed.stderr));
    assert_eq!(result(&failed)["final_verification"], "failed");
    assert_eq!(result(&failed)["type"], "result");
    std::fs::write(&artifact, "correct").unwrap();
    std::fs::write(&protected, "changed between runs").unwrap();
    let tampered = contract_ask(&profile, &resume);
    assert_eq!(code(&tampered), 6);
    assert_eq!(result(&tampered)["final_verification"], "failed");
    // The checker compares protected files before executing commands.
    assert_eq!(std::fs::read_to_string(log).unwrap().lines().count(), 3);
    assert_eq!(provider.request_count(), 5);
}

#[test]
#[cfg_attr(
    not(trogonai_embedded_contract_checker),
    ignore = "needs target/components/trogonai-contract-checker.wasm"
)]
fn a_timeout_or_signal_is_indeterminate_unless_another_check_definitely_fails() {
    let provider = Provider::new(vec![tool_step(), tool_step(), tool_step()]);
    let profile = Profile::new("final-check-reports", Some(provider.url()), false);
    let timeout = json!({"id":"timeout", "run":["/bin/sleep","30"], "timeout_secs":1});
    let signal = json!({"id":"signal", "run":["/bin/sh","-c","kill -TERM $$"]});
    let failed = json!({"id":"failed", "run":["/usr/bin/false"]});
    for (checks, expected) in [
        (vec![timeout], "could_not_verify"),
        (vec![signal.clone()], "could_not_verify"),
        (vec![signal, failed], "failed"),
    ] {
        let contract = json!({"goal":"inspect the result", "verify_on_step_limit":true, "checks":checks});
        std::fs::write(profile.home().join("contract.json"), contract.to_string()).unwrap();
        let output = contract_ask(&profile, &["--json", "--no-save", "--config", "max_agent_steps=1"]);
        assert_eq!(code(&output), 6);
        assert_eq!(result(&output)["final_verification"], expected);
    }
    assert_eq!(provider.request_count(), 3);
}

#[test]
#[cfg_attr(
    not(trogonai_embedded_contract_checker),
    ignore = "needs target/components/trogonai-contract-checker.wasm"
)]
fn the_run_deadline_can_interrupt_a_final_check_that_has_started() {
    let provider = Provider::new(vec![tool_step()]);
    let profile = Profile::new("final-check-deadline", Some(provider.url()), false);
    let contract = json!({
        "goal":"evaluate the final file", "verify_on_step_limit":true,
        "checks":[{"id":"slow","run":["/bin/sh","-c","echo $$ > checker.pid && exec sleep 60"]}]
    });
    std::fs::write(profile.home().join("contract.json"), contract.to_string()).unwrap();
    let start = Instant::now();
    let output = contract_ask(
        &profile,
        &[
            "--json",
            "--no-save",
            "--config",
            "max_agent_steps=1",
            "--max-duration",
            "5",
        ],
    );
    let child = std::fs::read_to_string(profile.workspace().join("checker.pid"))
        .expect("the checker command started before the deadline");
    let pid = rustix::process::Pid::from_raw(child.trim().parse().unwrap()).unwrap();
    assert!(start.elapsed() < Duration::from_secs(30));
    assert_eq!(code(&output), 124);
    let line = result(&output);
    assert_eq!(line["exit_code"], 124);
    assert_eq!(line["error"], "TimedOut");
    assert!(line.get("final_verification").is_none());
    assert_eq!(provider.request_count(), 1);
    let reap_by = Instant::now() + Duration::from_secs(5);
    while rustix::process::test_kill_process(pid) != Err(rustix::io::Errno::SRCH) {
        assert!(Instant::now() < reap_by, "the checker child survived cancellation");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[cfg_attr(
    not(trogonai_embedded_contract_checker),
    ignore = "needs target/components/trogonai-contract-checker.wasm"
)]
fn an_unavailable_final_check_is_reported_and_opt_out_runs_no_command() {
    let provider = Provider::new(vec![tool_step(), tool_step(), tool_step()]);
    let profile = Profile::new("final-verification-opt-in", Some(provider.url()), false);
    let path = profile.home().join("contract.json");
    let mut contract = json!({"goal":"check the result", "verify_on_step_limit":true,
        "checks":[{"id":"missing","run":["/absent-check-executable"]}]});
    std::fs::write(&path, contract.to_string()).unwrap();
    let args = ["--json", "--no-save", "--config", "max_agent_steps=1"];
    let unavailable = contract_ask(&profile, &args);
    assert_eq!(code(&unavailable), 6);
    assert_eq!(result(&unavailable)["final_verification"], "could_not_verify");

    contract["checks"][0]["run"] = json!(["/bin/sh", "-c", "touch unexpected-check"]);
    contract["verify_on_step_limit"] = json!(false);
    std::fs::write(&path, contract.to_string()).unwrap();
    let skipped = contract_ask(&profile, &args);
    assert_eq!(code(&skipped), 6);
    assert!(result(&skipped).get("final_verification").is_none());
    contract["verify_on_step_limit"] = json!(true);
    std::fs::write(&path, contract.to_string()).unwrap();
    let plain = contract_ask(&profile, &args[1..]);
    assert_eq!(code(&plain), 6);
    assert!(!profile.workspace().join("unexpected-check").exists());
    assert_eq!(provider.request_count(), 3);
}
