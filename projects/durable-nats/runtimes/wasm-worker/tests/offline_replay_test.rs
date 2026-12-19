mod common;

use std::process::Command;

use common::guests::{detached_guest, external_guest, rpc_guest};
use durable_nats_sdk::{codec, durable::ArgsDigest};
use durable_nats_wasm_worker::{Capture, ModuleHash, Outcome};
use serde_json::{json, Value};

const IDENTITY: &str = r#"(module (func (export "run") (param i64) (result i64) local.get 0))"#;
const TAIL: &str = r#"(module
    (import "durable" "now" (func $now (result i64)))
    (import "durable" "random" (func $random (result f64)))
    (func (export "run") (param i64) (result i64)
      (i64.add (call $now) (i64.trunc_f64_s (f64.mul (call $random) (f64.const 100))))))"#;

fn snapshot(wat: &str) -> Value {
    json!({
        "version":1, "origin":"test", "revision":22,
        "root":{
            "id":"run", "createdAt":1, "timeoutAt":999, "settledAt":10,
            "tags":{"workflow:fn":"guest","workflow:wasm-journal":"1",
                    "workflow:module":ModuleHash::of(wat.as_bytes()).as_str()},
            "param":codec::encode(&vec![42]).unwrap(),
            "state":"resolved", "value":codec::encode(&42).unwrap()
        },
        "children":[], "references":[]
    })
}

fn capture(json: &Value) -> Capture {
    Capture::parse(&serde_json::to_vec(json).unwrap()).unwrap()
}

#[tokio::test]
async fn tail_only_replay_checks_kind_count_and_exact_result() {
    let mut data = snapshot(TAIL);
    data["root"]["value"]["headers"] = json!({
        "workflow:journal":r#"[{"k":"now","v":17},{"k":"random","v":0.25}]"#
    });
    let recorded = capture(&data);
    for (patch, index) in [
        (TAIL.replace("(call $now)", "(i64.const 17)"), 0),
        (TAIL.replace("(call $random)", "(f64.const 0.25)"), 1),
        (TAIL.replace("(i64.add", "(drop (call $now)) (i64.add"), 1),
        (
            TAIL.replace(
                "(f64.const 100)",
                "(block (result f64) (drop (call $now)) (f64.const 100))",
            ),
            2,
        ),
    ] {
        let report = recorded
            .replay(TAIL.as_bytes(), Some(patch.as_bytes()))
            .await;
        assert_eq!(report.original.outcome, Outcome::Match);
        let patch = report.patch.unwrap();
        assert_eq!(patch.unused_values, 2 - index);
        let outcome = patch.outcome;
        assert!(
            matches!(&outcome, Outcome::Diverged{position,..} if position == &format!("run#journal/{index}")),
            "{outcome:?}"
        );
    }
    let report = recorded
        .replay(IDENTITY.as_bytes(), Some(TAIL.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::DigestMismatch);
    assert!(report.patch.is_none());
    data["root"]["value"]["headers"] = json!({});
    let report = capture(&data)
        .replay(TAIL.as_bytes(), Some(IDENTITY.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::InsufficientHistory);
    assert!(report.patch.is_none());
}

fn http_guest(url: &str) -> String {
    format!(
        r#"(module
        (import "durable" "http" (func $http (param i32 i32 i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 1) (data (i32.const 0) "GET{url}")
        (func (export "run") (param i64) (result i64)
        (i64.extend_i32_s (call $http (i32.const 0) (i32.const 3) (i32.const 3)
          (i32.const {}) (i32.const 0) (i32.const 0)))))"#,
        url.len()
    )
}

#[tokio::test]
async fn settled_legacy_http_child_matches_only_the_recorded_url() {
    use base64::{engine::general_purpose::STANDARD, Engine};
    use durable_nats_wasm_worker::{Body, HttpOutcome, HttpResponse, HttpStatus, HTTP_FUNCTION};

    let guest = http_guest("http://example.test/a");
    let patch = http_guest("http://example.test/b");
    // Pin the historical wire order independently of serde_json's map features.
    let args = [durable_nats_sdk::wire::Value {
        headers: None,
        data: Some(STANDARD.encode(br#"{"method":"GET","url":"http://example.test/a","body":""}"#)),
    }];
    let digest = ArgsDigest::of(&args).unwrap();
    let response = HttpOutcome::Response(HttpResponse {
        status: HttpStatus::new(200),
        body: Body::default(),
    });
    let mut data = snapshot(&guest);
    data["root"]["value"] = json!(codec::encode(&200).unwrap());
    data["children"] = json!([{
        "id":"run/0", "state":"resolved", "createdAt":1, "timeoutAt":999, "settledAt":4,
        "tags":{"workflow:fn":HTTP_FUNCTION,"workflow:branch":"run","workflow:args":digest.as_str()},
        "param":{"data":codec::encode(&args).unwrap().data, "headers":{"workflow:wasm-call":"http"}},
        "value":codec::encode(&response).unwrap()
    }]);
    let report = capture(&data)
        .replay(guest.as_bytes(), Some(patch.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged{position,expected,observed}
        if position == "run/0" && expected.contains(digest.as_str()) && expected != observed)
    );
}

#[tokio::test]
async fn patched_effects_stop_before_http_delivery_or_any_write() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let http = http_guest(&url);
    let timer = r#"(module (import "durable" "sleep" (func $sleep (param i64)))
        (func (export "run") (param i64) (result i64) (call $sleep (i64.const 1)) local.get 0))"#;
    let recorded = capture(&snapshot(IDENTITY));
    for patch in [
        http,
        timer.into(),
        rpc_guest("pay", "[1]", false),
        detached_guest("pay", "[1]"),
        external_guest("approve", false),
    ] {
        let report = recorded
            .replay(IDENTITY.as_bytes(), Some(patch.as_bytes()))
            .await;
        assert_eq!(report.original.outcome, Outcome::Match);
        let patch = report.patch.unwrap();
        assert!(
            matches!(&patch.outcome, Outcome::NewEffect { position, observed }
            if position == "run/0" && !observed.is_empty()),
            "{patch:?}"
        );
        assert_eq!(patch.local_reads, 2); // root and end of journal
        assert_eq!((patch.denied_writes, patch.denied_subscriptions), (0, 0));
    }
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn reproduces_a_rejected_child_without_printing_the_failure_and_reports_changed_arguments() {
    let guest = r#"(module (import "durable" "call" (func $call (param i32 i32 i64) (result i64)))
        (memory (export "memory") 1) (data (i32.const 0) "fail")
        (func (export "run") (param i64) (result i64) (call $call (i32.const 0) (i32.const 4) (i64.const 9))))"#;
    let mut data = snapshot(guest);
    let args = vec![codec::encode(&9).unwrap()];
    let digest = ArgsDigest::of(&args).unwrap();
    data["children"] = json!([{
        "id":"run/0", "state":"rejected","createdAt":1,"timeoutAt":999,"settledAt":4,
        "tags":{"workflow:fn":"fail","workflow:branch":"run","workflow:args":digest.as_str()},
        "param":{"data":codec::encode(&args).unwrap().data, "headers":{"workflow:wasm-call":"call"}}, "value":{"data":"private-reason"}
    }]);
    data["root"]["state"] = json!("rejected");
    data["root"]["value"] = json!({"data":"promise rejected: private-reason"});
    let patch = guest.replace("i64.const 9", "i64.const 8");
    let report = capture(&data)
        .replay(guest.as_bytes(), Some(patch.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::ReproducedFailure);
    assert!(!report.to_string().contains("private-reason"));
    assert!(!json!(report).to_string().contains("private-reason"));
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged{expected,observed,..}
        if expected.contains(digest.as_str()) && expected != observed)
    );
    data["children"] = json!([]);
    let report = capture(&data).replay(guest.as_bytes(), None).await;
    assert_eq!(report.original.outcome, Outcome::InsufficientHistory);
}

#[tokio::test]
async fn versions_must_be_retained_and_consumed_and_can_be_read_twice() {
    let guest = r#"(module (import "durable" "version" (func $v (param i32 i32 i32) (result i32)))
        (memory (export "memory") 1) (data (i32.const 0) "a")
        (func (export "run") (param i64) (result i64)
        (drop (call $v (i32.const 0) (i32.const 1) (i32.const 43)))
        (i64.extend_i32_u (call $v (i32.const 0) (i32.const 1) (i32.const 43)))))"#;
    let mut data = snapshot(guest);
    assert_eq!(
        capture(&data)
            .replay(guest.as_bytes(), None)
            .await
            .original
            .outcome,
        Outcome::InsufficientHistory
    );
    data["references"] = json!([{
        "id":"run/version/a","state":"resolved","createdAt":1,"timeoutAt":999,"settledAt":3,
        "tags":{"workflow:version":"a"}, "param":codec::encode(&42).unwrap(),"value":codec::encode(&42).unwrap()
    }]);
    let report = capture(&data)
        .replay(guest.as_bytes(), Some(IDENTITY.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged { position, .. } if position=="run/version/a")
    );
}

#[test]
fn command_bounds_local_debug_and_returns_structured_errors_without_payloads() {
    let dir = tempfile::tempdir().unwrap();
    let run = || {
        Command::new(env!("CARGO_BIN_EXE_wasm-replay"))
            .current_dir(dir.path())
            .args(["run.json", "guest.wat", "--patch", "patch.wat", "--json"])
            .output()
            .unwrap()
    };
    let write = |name, bytes| std::fs::write(dir.path().join(name), bytes).unwrap();
    let debug = r#"(module (import "durable" "debug" (func $debug (param i32 i32)))
        (memory (export "memory") 1) (data (i32.const 0) "hello")
        (func (export "run") (param i64) (result i64)
          (call $debug (i32.const 0) (i32.const 5000))
          (call $debug (i32.const 0) (i32.const 5)) local.get 0))"#;
    let mut data = snapshot(IDENTITY);
    write("run.json", serde_json::to_vec(&data).unwrap());
    write("guest.wat", IDENTITY.as_bytes().to_vec());
    write("patch.wat", debug.as_bytes().to_vec());
    let out = run();
    assert!(out.status.success(), "{out:?}");
    let report: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["patch"]["outcome"]["type"], "match");
    let output = report["patch"]["debug"].as_str().unwrap();
    assert!(output.starts_with("hello"));
    assert_eq!(output.len(), 4096);
    write("patch.wat", b"bad wasm".to_vec());
    let out = run();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap()["patch"]["outcome"]["type"],
        "debugger_error"
    );
    data["root"]["param"]["headers"] = json!({"durable-nats:key-alias":"private-alias"});
    write("run.json", serde_json::to_vec(&data).unwrap());
    let out = run();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        serde_json::from_slice::<Value>(&out.stdout).unwrap(),
        json!({"error":"protected_capture"})
    );
    assert!(out.stderr.is_empty());
}

#[tokio::test]
async fn a_pending_timer_requires_the_recorded_duration() {
    let timer = r#"(module (import "durable" "sleep" (func $sleep (param i64)))
        (func (export "run") (param i64) (result i64) (call $sleep (i64.const 5)) local.get 0))"#;
    let mut data = snapshot(timer);
    data["root"]["state"] = json!("pending");
    data["root"]["value"] = json!({});
    data["root"].as_object_mut().unwrap().remove("settledAt");
    data["children"] = json!([{
        "id":"run/0","state":"pending","createdAt":1,"timeoutAt":6,
        "tags":{"workflow:timer":"true","workflow:branch":"run"},
        "param":{"headers":{"workflow:wasm-call":"sleep(5)"}},"value":{}
    }]);
    let patch = timer.replace("const 5", "const 8");
    let report = capture(&data)
        .replay(timer.as_bytes(), Some(patch.as_bytes()))
        .await;
    assert_eq!(
        report.original.outcome,
        Outcome::Frontier {
            position: "run/0".into()
        }
    );
    assert_eq!(
        report.patch.unwrap().outcome,
        Outcome::Diverged {
            position: "run/0".into(),
            expected: "sleep(5)".into(),
            observed: "sleep(8)".into()
        }
    );
    data["children"][0]["param"] = json!({});
    assert_eq!(
        capture(&data)
            .replay(timer.as_bytes(), None)
            .await
            .original
            .outcome,
        Outcome::InsufficientHistory
    );
}

#[tokio::test]
async fn wait_is_not_a_capacity_flush_and_legacy_wait_history_is_insufficient() {
    let original = external_guest("approval", true);
    let mut data = snapshot(&original);
    data["root"]["value"] = json!(codec::encode(&1i64).unwrap());
    data["children"] = json!([{
        "id":"run/0","state":"resolved","createdAt":1,"timeoutAt":999,"settledAt":2,
        "tags":{"workflow:fn":"durable-nats:flush","workflow:branch":"run"},
        "param":{"headers":{
            "workflow:journal":r#"[{"k":"now","v":17}]"#,
            "workflow:wasm-wait":r#"{"kind":"external","target":"approval","sequence":0}"#
        }},"value":{}
    }]);
    data["references"] = json!([{
        "id":"approval","state":"resolved","createdAt":2,"timeoutAt":999,"settledAt":3,
        "tags":{"workflow:external":"true"}, "param":{}, "value":codec::encode(&5i64).unwrap()
    }]);
    let patch = original.replace(
        "(drop (call $now))",
        "(drop (call $now)) (drop (call $now))",
    );
    let report = capture(&data)
        .replay(original.as_bytes(), Some(patch.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert!(
        matches!(report.patch.unwrap().outcome, Outcome::Diverged{position, ..} if position=="run/0")
    );
    data["root"]["tags"]
        .as_object_mut()
        .unwrap()
        .remove("workflow:wasm-journal");
    data["children"][0]["param"]["headers"]
        .as_object_mut()
        .unwrap()
        .remove("workflow:wasm-wait");
    data["references"] = json!([]);
    let report = capture(&data)
        .replay(original.as_bytes(), Some(patch.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::InsufficientHistory);
    assert!(report.patch.is_none());
}

fn runtime() -> Value {
    json!({
        "wasmtime":"1.2.3", "host":"durable@1", "fuel":1_000,
        "memory_bytes":65536, "batch_entries":8, "request_bytes":12
    })
}

#[tokio::test]
async fn reports_the_local_engine_separately_from_the_declared_start_runtime() {
    let mut data = snapshot(IDENTITY);
    let legacy = capture(&data).replay(IDENTITY.as_bytes(), None).await;
    assert_eq!(legacy.original.outcome, Outcome::Match);
    assert_eq!(legacy.recorded_runtime, None);
    assert_eq!(legacy.engine_changed, None);
    assert!(legacy.to_string().contains("using local defaults"));

    data["root"]["tags"]["workflow:wasm-runtime"] = json!(runtime().to_string());
    let trap = IDENTITY.replace("local.get 0", "unreachable");
    let report = capture(&data)
        .replay(IDENTITY.as_bytes(), Some(trap.as_bytes()))
        .await;
    assert_eq!(report.original.outcome, Outcome::Match);
    assert_eq!(report.engine_changed, Some(true));
    assert!(report.to_string().contains("Wasmtime version changed"));
    let output = json!(report);
    assert_eq!(output["recorded_runtime"], runtime());
    let mut expected = runtime();
    expected["wasmtime"] = json!(wasmtime_environ::VERSION);
    assert_eq!(output["original"]["runtime"], expected);
    assert_eq!(output["patch"]["runtime"], expected);
    assert_eq!(output["patch"]["engine_failure"], "trap");
    assert_eq!(output["patch"]["outcome"]["type"], "debugger_error");
}

#[tokio::test]
async fn a_capture_cannot_raise_the_debugger_budget_or_change_the_original_host() {
    for key in [
        "fuel",
        "memory_bytes",
        "batch_entries",
        "request_bytes",
        "host",
    ] {
        let mut data = snapshot(IDENTITY);
        let mut metadata = runtime();
        let outcome = if key == "host" {
            metadata[key] = json!("durable:nats/workflow@1.0.0");
            Outcome::Corrupt
        } else {
            metadata[key] = json!(u32::MAX);
            Outcome::LimitsExceeded
        };
        data["root"]["tags"]["workflow:wasm-runtime"] = json!(metadata.to_string());
        let report = capture(&data)
            .replay(IDENTITY.as_bytes(), Some(IDENTITY.as_bytes()))
            .await;
        assert_eq!(report.original.outcome, outcome, "{key}");
        assert_eq!(report.original.local_reads, 0);
        assert!(report.patch.is_none());
    }
}

#[test]
fn malformed_runtime_metadata_never_falls_back_to_defaults() {
    for (key, value) in [
        ("wasmtime", json!("1.2.3\nprivate")),
        ("host", json!("unknown")),
        ("batch_entries", json!(0)),
        ("extra", json!("private")),
        ("memory_bytes", json!(-1)),
    ] {
        let mut data = snapshot(IDENTITY);
        let mut metadata = runtime();
        metadata[key] = value;
        data["root"]["tags"]["workflow:wasm-runtime"] = json!(metadata.to_string());
        assert_eq!(
            Capture::parse(&serde_json::to_vec(&data).unwrap()).unwrap_err(),
            durable_nats_wasm_worker::CaptureError::Corrupt,
            "{key}"
        );
    }
}
