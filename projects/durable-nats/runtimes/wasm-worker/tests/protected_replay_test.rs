#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    os::unix::fs::PermissionsExt,
    process::{Command, Output},
};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use durable_nats_sdk::{
    codec,
    protection::{Envelope, Field, Outcome, ProtectedCodec},
    KeyAlias, KeyEntry, OriginProtection, PayloadProtection,
};
use durable_nats_wasm_worker::{Capture, CaptureError, ModuleHash};
use serde_json::{json, Value};

const GUEST: &str = r#"(module (func (export "run") (param i64) (result i64) local.get 0))"#;

struct Fixture {
    dir: tempfile::TempDir,
    codec: ProtectedCodec,
    capture: Value,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let alias = KeyAlias::parse("current").unwrap();
        // Synthetic test material only.
        let encryption = [13; 32];
        let fingerprint = [21; 32];
        let entry = KeyEntry::new(encryption, fingerprint, false).unwrap();
        let ring = OriginProtection::new(alias.clone(), BTreeMap::from([(alias, entry)])).unwrap();
        let codec = ProtectedCodec::new("demo", &PayloadProtection::single("demo", ring)).unwrap();
        let config = json!({
            "version":1, "origin":"demo", "current":"current",
            "keys":{"current":{
                "encryptionKey":URL_SAFE_NO_PAD.encode(encryption),
                "fingerprintKey":URL_SAFE_NO_PAD.encode(fingerprint),
                "readOnly":false
            }}
        });
        let keys = dir.path().join("keys");
        fs::File::create_new(&keys)
            .unwrap()
            .set_permissions(fs::Permissions::from_mode(0o600))
            .unwrap();
        fs::write(keys, config.to_string()).unwrap();
        fs::write(dir.path().join("guest"), GUEST).unwrap();
        let param = codec
            .seal_logical(&json!([918271]), "run", Field::Param, None, None, None)
            .unwrap();
        let value = codec
            .seal_logical(
                &json!(918271),
                "run",
                Field::Value,
                Some(Outcome::Resolved),
                None,
                None,
            )
            .unwrap();
        let capture = json!({
            "version":1, "origin":"demo", "revision":1, "children":[], "references":[],
            "root":{"id":"run","state":"resolved","createdAt":1,"timeoutAt":99,"settledAt":2,
                "tags":{"workflow:fn":"guest","workflow:wasm-journal":"1",
                    "workflow:module":ModuleHash::of(GUEST.as_bytes()).as_str()},
                "param":param, "value":value}
        });
        Self {
            dir,
            codec,
            capture,
        }
    }

    fn run(&self, capture: &Value, origin: &str, extra: &[&str]) -> Output {
        fs::write(self.dir.path().join("capture"), capture.to_string()).unwrap();
        Command::new(env!("CARGO_BIN_EXE_wasm-replay"))
            .current_dir(self.dir.path())
            .args([
                "capture",
                "guest",
                "--protected-key-file",
                "keys",
                "--origin",
                origin,
            ])
            .args(extra)
            .arg("--json")
            .output()
            .unwrap()
    }

    fn refused(&self, capture: &Value) {
        check(
            self.run(capture, "demo", &[]),
            2,
            json!({"error":"protected_capture_refused"}),
        );
    }
}

fn check(output: Output, code: i32, expected: Value) {
    assert_eq!(output.status.code(), Some(code));
    assert!(output.stderr.is_empty());
    // Avoid printing a potentially sensitive unexpected report in CI.
    assert!(serde_json::from_slice::<Value>(&output.stdout).ok() == Some(expected));
}

#[test]
fn only_the_pinned_guest_runs_and_only_an_outcome_is_returned() {
    let f = Fixture::new();
    assert_eq!(
        Capture::parse(f.capture.to_string().as_bytes()).unwrap_err(),
        CaptureError::Protected
    );
    check(
        f.run(&f.capture, "demo", &[]),
        0,
        json!({"protected":true,"original":{"outcome":{"type":"match"}}}),
    );
    let patch = f.run(&f.capture, "demo", &["--patch", "guest"]);
    assert_eq!(patch.status.code(), Some(2));
    assert!(patch.stderr.is_empty());
    fs::write(f.dir.path().join("guest"), "invalid").unwrap();
    check(
        f.run(&f.capture, "demo", &[]),
        1,
        json!({"protected":true,"original":{"outcome":{"type":"digest_mismatch"}}}),
    );
}

#[test]
fn mixed_or_misbound_fields_fail_before_replay() {
    let f = Fixture::new();
    for (pointer, replacement) in [
        ("/origin", json!("other")),
        ("/root/id", json!("other")),
        ("/root/state", json!("rejected")),
        ("/root/value", f.capture["root"]["param"].clone()),
        ("/root/param", json!(codec::encode(&vec![918271]).unwrap())),
        ("/root/value", json!(codec::encode(&918271).unwrap())),
        (
            "/root/value/headers/durable-nats:key-alias",
            json!("retired"),
        ),
        ("/root/value/headers", json!({})),
        ("/root/value/data", json!("corrupt")),
        ("/root/tags/workflow:wasm-journal", json!("2")),
    ] {
        let mut bad = f.capture.clone();
        *bad.pointer_mut(pointer).unwrap() = replacement;
        f.refused(&bad);
    }
    let mut bad = f.capture.clone();
    bad["root"]["param"]["headers"]["workflow:journal"] = json!("[]");
    f.refused(&bad);
    let mut bad = f.capture.clone();
    bad["root"]["tags"]["workflow:args"] = json!(f.codec.fingerprint(&json!([]), None).unwrap());
    f.refused(&bad);
}

#[test]
fn key_policy_requires_private_regular_file_and_expected_origin() {
    let f = Fixture::new();
    let refused = || json!({"error":"protected_key_unavailable"});
    check(f.run(&f.capture, "other", &[]), 2, refused());
    let keys = f.dir.path().join("keys");
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o640)).unwrap();
    check(f.run(&f.capture, "demo", &[]), 2, refused());
    fs::set_permissions(&keys, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&keys, b"malformed private file").unwrap();
    check(f.run(&f.capture, "demo", &[]), 2, refused());
    fs::remove_file(keys).unwrap();
    check(f.run(&f.capture, "demo", &[]), 2, refused());
}

#[test]
fn authenticated_envelope_and_failure_redaction() {
    let f = Fixture::new();
    let mut bad = f.capture.clone();
    let data = &mut bad["root"]["value"]["data"];
    let raw = URL_SAFE_NO_PAD.decode(data.as_str().unwrap()).unwrap();
    let mut envelope: Envelope = serde_json::from_slice(&raw).unwrap();
    let mut ciphertext = URL_SAFE_NO_PAD.decode(&envelope.ciphertext).unwrap();
    ciphertext[0] ^= 1;
    envelope.ciphertext = URL_SAFE_NO_PAD.encode(ciphertext);
    *data = json!(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&envelope).unwrap()));
    f.refused(&bad);

    let mut rejected = f.capture.clone();
    rejected["root"]["state"] = json!("rejected");
    rejected["root"]["value"] = json!(f
        .codec
        .encode_failure(&json!({"message":"private-reason"}), "application", "run",)
        .unwrap());
    check(
        f.run(&rejected, "demo", &[]),
        1,
        json!({"protected":true,"original":{"outcome":{"type":"result_mismatch"}}}),
    );
}

#[tokio::test]
async fn clear_replay_distinguishes_rejected_root_from_identical_success_bytes() {
    let mut snapshot = Fixture::new().capture;
    snapshot["root"]["param"] = json!(codec::encode(&vec![918271]).unwrap());
    snapshot["root"]["state"] = json!("rejected");
    snapshot["root"]["value"] = json!({"data":codec::encode(&918271).unwrap().data});
    let capture = Capture::parse(snapshot.to_string().as_bytes()).unwrap();
    let report = capture.replay(GUEST.as_bytes(), None).await;
    assert_eq!(
        report.original.outcome,
        durable_nats_wasm_worker::Outcome::ResultMismatch
    );
}
