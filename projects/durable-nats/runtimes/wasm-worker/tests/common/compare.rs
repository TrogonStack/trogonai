//! Optional second debugger for the release rehearsal. Only synthetic test
//! histories go to this executable. Never pass a protected capture here.
use durable_nats_wasm_worker::Capture;
use serde_json::{json, Value};

pub async fn compare(bytes: &[u8], guest: &[u8]) {
    let Some(other) = std::env::var_os("DURABLE_NATS_COMPARE_REPLAY") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let capture = dir.path().join("capture");
    let module = dir.path().join("module");
    std::fs::write(&capture, bytes).unwrap();
    std::fs::write(&module, guest).unwrap();
    let local = Capture::parse(bytes).unwrap().replay(guest, None).await;
    assert_eq!(local.engine_changed, Some(false));
    assert!(local.original.outcome.reproduced());
    let output = std::process::Command::new(other)
        .arg(capture)
        .arg(module)
        .arg("--json")
        .output()
        .unwrap();
    let mut remote: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(
        output.status.success(),
        "other runtime outcome {}, failure {}, error {}",
        remote["original"]["outcome"],
        remote["original"]["engine_failure"],
        remote["error"]
    );
    let current = json!(local);
    assert_eq!(remote["engine_changed"], true);
    let version = &mut remote["original"]["runtime"]["wasmtime"];
    let recorded = &current["original"]["runtime"]["wasmtime"];
    assert!(version.is_string());
    assert_ne!(version, recorded);
    eprintln!(
        "compare {recorded} vs {version}: {:?}, fuel budget {}, used {:?}, failure {:?}",
        local.original.outcome,
        local.recorded_runtime.unwrap().fuel,
        local.original.fuel_used,
        local.original.engine_failure
    );
    *version = recorded.clone();
    remote["engine_changed"] = json!(false);
    assert_eq!(remote, current);
}
