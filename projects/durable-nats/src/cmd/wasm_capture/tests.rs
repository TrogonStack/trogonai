use super::*;

use std::sync::atomic::{AtomicU64, Ordering};

use durable_nats::state_blob::BlobEntry;
use durable_nats::store::{kv_key, StoreError};
use serde_json::{json, Value};

fn fixture() -> OriginState {
    let mut state = OriginState::new("origin");
    for (id, tags) in [
        (
            "run",
            json!({"workflow:module": format!("sha256:{}", "a".repeat(64)), "workflow:fn":"wasm"}),
        ),
        (
            "run/0",
            json!({"workflow:branch":"run", "workflow:fn": FLUSH}),
        ),
        (
            "run/1",
            json!({"workflow:branch":"run", "workflow:fn": FLUSH}),
        ),
        (
            "run/2",
            json!({"workflow:branch":"run", "workflow:scope":"global", "workflow:fn":"child"}),
        ),
        (
            "run/3",
            json!({"workflow:branch":"run", "workflow:fn": FLUSH}),
        ),
        ("run/version/x", json!({"workflow:version":"x"})),
        ("approval", json!({"workflow:external":"true"})),
        ("run/2/0", json!({"workflow:branch":"run/2"})),
        ("other", json!({"workflow:fn":"unrelated"})),
    ] {
        let mut promise: StoredPromise = serde_json::from_value(json!({
            "id":id, "state":"resolved", "param": {}, "value": {}, "tags":tags,
            "createdAt":0, "timeoutAt":i64::MAX, "settledAt":1,
        }))
        .unwrap();
        if id == "run" {
            promise.param.data = Some("WzBd".into());
            promise.value.data = Some("MA==".into());
        }
        if id == "run/version/x" {
            promise.param.data = Some("MQ==".into());
            promise.value.data = Some("MQ==".into());
        }
        state.promises.insert(id.to_string(), promise);
    }
    for (index, kind, target) in [
        (0, "external", "approval"),
        (1, "external", "approval"),
        (3, "await_child", "run/2"),
    ] {
        let promise = state.promises.get_mut(&format!("run/{index}")).unwrap();
        promise.param.headers = Some(
            [(
                WAIT.to_owned(),
                json!({"kind":kind, "target":target, "sequence":index}).to_string(),
            )]
            .into(),
        );
    }
    state
}

struct SnapshotKv {
    value: Vec<u8>,
    revision: AtomicU64,
    advance: bool,
}

impl BlobKv for SnapshotKv {
    async fn entry(&self, _: &str) -> Result<Option<BlobEntry>, StoreError> {
        panic!("capture attempted a stale direct read")
    }

    async fn authoritative_entry(&self, key: &str) -> Result<Option<BlobEntry>, StoreError> {
        assert_eq!(key, kv_key("origin"));
        Ok(Some(BlobEntry {
            value: self.value.clone(),
            revision: self
                .revision
                .fetch_add(u64::from(self.advance), Ordering::SeqCst),
            deleted: false,
        }))
    }

    async fn create(&self, _: &str, _: Vec<u8>) -> Result<u64, StoreError> {
        panic!("unexpected creation")
    }

    async fn update(&self, _: &str, _: Vec<u8>, _: u64) -> Result<u64, StoreError> {
        panic!("unexpected update")
    }

    async fn purge(&self, _: &str, _: u64) -> Result<(), StoreError> {
        panic!("unexpected purge")
    }
}

#[tokio::test]
async fn one_authoritative_revision_includes_only_direct_children_and_distinct_references() {
    let mut kv = SnapshotKv {
        value: serde_json::to_vec(&fixture()).unwrap(),
        revision: AtomicU64::new(7),
        advance: false,
    };
    let limit = PayloadLimit::unbounded();
    let bytes = snapshot(&kv, "origin", "run", limit, false).await.unwrap();
    let capture: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(capture["version"], 1);
    assert_eq!(capture["revision"], 7);
    assert_eq!(capture["origin"], "origin");
    assert_eq!(capture["root"]["id"], "run");
    assert_eq!(capture["root"]["param"]["data"], "WzBd");
    assert_eq!(capture["root"]["value"]["data"], "MA==");
    let ids = |field: &str| {
        capture[field]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["id"].as_str().unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(ids("children"), ["run/0", "run/1", "run/2", "run/3"]);
    assert_eq!(ids("references"), ["approval", "run/version/x"]);
    kv.advance = true;
    assert!(snapshot(&kv, "origin", "run", limit, false).await.is_err());
}

#[test]
fn incomplete_or_inconsistent_records_cannot_be_exported() {
    for id in ["run", "run/0", "run/2", "approval"] {
        let mut state = fixture();
        state.promises.remove(id);
        assert!(project(&state, "run", 1, false).is_err());
    }
    for (id, tag) in [
        ("run", MODULE),
        ("run/version/x", TAG_VERSION),
        ("run/2", TAG_BRANCH),
    ] {
        let mut state = fixture();
        state.promises.get_mut(id).unwrap().tags.remove(tag);
        assert!(project(&state, "run", 1, false).is_err());
    }
    for (id, tag) in [("approval", TAG_ORIGIN), ("run/2", "workflow:run")] {
        let mut state = fixture();
        state
            .promises
            .get_mut(id)
            .unwrap()
            .tags
            .insert(tag.into(), "other".into());
        assert!(project(&state, "run", 1, false).is_err());
    }
    for invalid in [
        json!({"kind":"external", "target":"approval", "sequence":1}),
        json!({"kind":"other", "target":"approval", "sequence":0}),
        json!({"kind":"external", "target":"other", "sequence":0}),
    ] {
        let mut state = fixture();
        state.promises.get_mut("run/0").unwrap().param.headers =
            Some([(WAIT.to_owned(), invalid.to_string())].into());
        assert!(project(&state, "run", 1, false).is_err());
    }
}

#[test]
fn protected_payloads_fail_with_constant_errors() {
    for id in ["run", "run/2", "approval", "run/version/x"] {
        let mut state = fixture();
        let record = state.promises.get_mut(id).unwrap();
        record.value.headers =
            Some([("durable-nats:key-alias".to_owned(), "private".to_owned())].into());
        let error = project(&state, "run", 1, false).err().unwrap();
        assert_eq!(
            error.to_string(),
            "protected payloads cannot be exported for Wasm replay"
        );
    }
    let mut state = fixture();
    let nested = json!([{"headers":{"durable-nats:key-alias":"private"}}]);
    state.promises.get_mut("run/2").unwrap().param.data = Some(STANDARD.encode(nested.to_string()));
    assert!(project(&state, "run", 1, false).is_err());
    let mut state = fixture();
    state.promises.get_mut("approval").unwrap().param.data =
        Some(URL_SAFE_NO_PAD.encode(br#"{"v":1,"alg":"A256GCM"}"#));
    assert!(project(&state, "run", 1, false).is_err());
    let mut state = fixture();
    state
        .promises
        .get_mut("run/2")
        .unwrap()
        .tags
        .insert("workflow:args".into(), "v1.private.digest".into());
    assert!(project(&state, "run", 1, false).is_err());
}

fn sealed_fixture() -> OriginState {
    let mut state = fixture();
    let envelope = json!({"v":1,"alg":"A256GCM","nonce":"test","ciphertext":"test","tag":"test"});
    let sealed = super::Value {
        headers: Some([("durable-nats:key-alias".to_owned(), "fixture".to_owned())].into()),
        data: Some(URL_SAFE_NO_PAD.encode(envelope.to_string())),
    };
    for promise in state.promises.values_mut() {
        promise.param = sealed.clone();
        promise.value = sealed.clone();
    }
    state
}

#[test]
fn protected_export_refuses_clear_values_and_mixed_histories() {
    assert!(project(&fixture(), "run", 1, true).is_err());
    let mut state = sealed_fixture();
    assert!(project(&state, "run", 1, true).is_ok());
    assert!(project(&state, "run", 1, false).is_err());
    state.promises.get_mut("run/2").unwrap().value.data = Some(STANDARD.encode("42"));
    assert!(project(&state, "run", 1, true).is_err());
}

#[test]
fn protected_export_checks_error_headers_before_replay() {
    for (state, param_error, value_error, accepted) in [
        ("resolved", Some("application"), None, false),
        ("resolved", None, Some("application"), false),
        ("rejected", None, None, false),
        ("rejected", None, Some("unknown"), false),
        ("rejected", None, Some("application"), true),
        ("rejected", None, Some("interrupted"), true),
        ("rejected_timedout", None, Some("application"), false),
        ("rejected_canceled", None, None, false),
    ] {
        let mut history = sealed_fixture();
        let child = history.promises.get_mut("run/2").unwrap();
        child.state = state.into();
        for (field, kind) in [
            (&mut child.param, param_error),
            (&mut child.value, value_error),
        ] {
            if let Some(kind) = kind {
                field
                    .headers
                    .as_mut()
                    .unwrap()
                    .insert(ERROR_HEADER.into(), kind.into());
            }
        }
        assert_eq!(
            project(&history, "run", 1, true).is_ok(),
            accepted,
            "{state} param={param_error:?} value={value_error:?}"
        );
    }
}

#[test]
fn protected_export_only_allows_an_empty_value_while_pending() {
    for state in [
        "pending",
        "resolved",
        "rejected",
        "rejected_timedout",
        "rejected_canceled",
    ] {
        let mut history = sealed_fixture();
        let root = history.promises.get_mut("run").unwrap();
        root.state = state.into();
        root.value = super::Value::default();
        if state == "pending" {
            root.settled_at = None;
            root.value.headers = Some([(ERROR_HEADER.into(), "application".into())].into());
            assert!(project(&history, "run", 1, true).is_err());
            history.promises.get_mut("run").unwrap().value.headers = None;
        }
        assert_eq!(
            project(&history, "run", 1, true).is_ok(),
            state == "pending"
        );
    }
}
