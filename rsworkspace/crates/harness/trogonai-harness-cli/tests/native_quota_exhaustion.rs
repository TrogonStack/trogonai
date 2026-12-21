//! Real native turns distinguish exhausted quota from temporary throttling.
#![allow(clippy::panic, clippy::unwrap_used)]

use std::io::Read;
use std::process::{Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use serde_json::json;

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;
use terminal_acceptance_tests::{Profile, Provider, Reply};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "this test crate has no injected `Environment`; it reads the real process environment to locate its scratch directory, pass the search path to the spawned binary, or receive a variable its parent set for a child re-execution, and the read is not rerouted"
    )
)]
fn ask(replies: Vec<Reply>) -> (Output, Value, usize) {
    let provider = Provider::new(replies);
    let profile = Profile::new("native-quota", Some(provider.url()), false);
    let mut child = Command::new(agent_binary::path())
        .args(["ask", "--json", "--timeout", "10000", "Answer once."])
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .env("TROGONAI_AGENT_BENCH", "1")
        .current_dir(profile.workspace())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let output = thread::scope(|scope| {
        let stdout = scope.spawn(move || {
            let mut bytes = Vec::new();
            stdout.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let stderr = scope.spawn(move || {
            let mut bytes = Vec::new();
            stderr.read_to_end(&mut bytes).unwrap();
            bytes
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break status;
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                panic!("native quota turn exceeded its guard: {:?}", child.wait());
            }
            thread::sleep(Duration::from_millis(10));
        };
        Output {
            status,
            stdout: stdout.join().unwrap(),
            stderr: stderr.join().unwrap(),
        }
    });
    let value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "JSON error {error}: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    });
    (output, value, provider.request_count())
}

#[test]
fn exhausted_quota_ends_the_native_turn_without_another_request() {
    let (output, value, requests) = ask(vec![Reply::QuotaExhausted, Reply::Text("unused retry")]);
    assert!(!output.status.success(), "{value}");
    assert_eq!(requests, 1, "{value}");
    assert!(
        value.to_string().contains("quota") || String::from_utf8_lossy(&output.stderr).contains("quota"),
        "{value}"
    );
    assert_ne!(value["output"], "unused retry");
}

fn assert_structured_quota_is_terminal(body: Value) {
    let (output, value, requests) = ask(vec![Reply::QuotaRefusal(body), Reply::Text("unused structured retry")]);
    assert!(!output.status.success(), "{value}");
    assert_eq!(requests, 1, "{value}");
}

#[test]
fn structured_quota_type_ends_the_native_turn_once() {
    assert_structured_quota_is_terminal(json!({"error":{"type":"insufficient_quota"}}));
}

#[test]
fn structured_quota_wrapper_ends_the_native_turn_once() {
    assert_structured_quota_is_terminal(json!({"error":{"type":"error","error":{"type":"insufficient_quota"}}}));
}

#[test]
fn temporary_throttling_still_recovers_through_the_native_turn() {
    let (output, value, requests) = ask(vec![
        Reply::RateLimited("temporary fixture throttling"),
        Reply::Text("native rate recovered"),
    ]);
    assert!(output.status.success(), "{value}");
    assert_eq!(requests, 2, "{value}");
    assert_eq!(value["output"], "native rate recovered");
}

fn assert_terminal_after_wait(ending: Reply) {
    let (output, value, requests) = ask(vec![
        Reply::RateLimited("temporary fixture throttling"),
        ending,
        Reply::Text("unused terminal retry"),
    ]);
    assert!(!output.status.success(), "{value}");
    assert_eq!(requests, 2, "{value}");
    assert!(
        value["recovery"].is_null() || value["recovery"]["state"] == "failed",
        "{value}"
    );
}

#[test]
fn quota_after_throttling_cannot_leave_an_active_retry_status() {
    assert_terminal_after_wait(Reply::QuotaExhausted);
}

#[test]
fn terminal_refusal_after_throttling_cannot_leave_an_active_retry_status() {
    assert_terminal_after_wait(Reply::Refusal("invalid fixture request"));
}
