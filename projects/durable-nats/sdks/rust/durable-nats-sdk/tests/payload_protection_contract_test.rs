#![cfg(feature = "payload-protection")]

use std::collections::{BTreeMap, HashMap};

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use durable_nats_sdk::error::ClientError;
use durable_nats_sdk::network::worker_subject;
use durable_nats_sdk::protection::{
    canonical_decode, canonical_encode, seal_protected_value, EncryptionKey, Field, FingerprintKey,
    KeyAlias, KeyEntry, OriginProtection, Outcome, PayloadCodec, PayloadProtection, ProtectedCodec,
    ERROR_HEADER, KEY_ALIAS_HEADER,
};
use durable_nats_sdk::retry::RetryPolicy;
use durable_nats_sdk::wire::Value;
use durable_nats_sdk::worker::RegistrationOptions;
use serde_json::{json, Value as JsonValue};

const ORIGIN: &str = "orders";

fn keys(current: &str) -> BTreeMap<KeyAlias, KeyEntry> {
    [
        ("k1", [1_u8; 32], [2_u8; 32]),
        ("k2", [3_u8; 32], [4_u8; 32]),
    ]
    .into_iter()
    .map(|(alias, encryption, fingerprint)| {
        (
            KeyAlias::parse(alias).expect("alias"),
            KeyEntry::new(encryption, fingerprint, alias != current).expect("key"),
        )
    })
    .collect()
}

fn protection_with(failure_stacks: bool) -> PayloadProtection {
    let origin = OriginProtection::new(KeyAlias::parse("k2").expect("current"), keys("k2"))
        .expect("origin protection");
    PayloadProtection::single(ORIGIN, origin).with_failure_stacks(failure_stacks)
}

fn codec() -> ProtectedCodec {
    ProtectedCodec::new(ORIGIN, &protection_with(false)).expect("codec")
}

fn raw_seal(
    codec: &ProtectedCodec,
    plaintext: &[u8],
    promise_id: &str,
    field: Field,
    headers: Option<&HashMap<String, String>>,
) -> Value {
    let alias = codec.current_alias();
    let entry = codec.keyring().get(alias).expect("current entry");
    seal_protected_value(
        plaintext,
        codec.origin(),
        promise_id,
        field,
        alias,
        entry.encryption_key(),
        &[0_u8; 12],
        headers,
        None,
    )
    .expect("raw seal")
    .value
}

fn sealed_json(value: &Value) -> JsonValue {
    serde_json::to_value(value).expect("wire json")
}

fn with_error_header(mut value: Value, kind: &str) -> Value {
    value
        .headers
        .get_or_insert_with(HashMap::new)
        .insert(ERROR_HEADER.to_owned(), kind.to_owned());
    value
}

fn without_error_header(mut value: Value) -> Value {
    if let Some(headers) = &mut value.headers {
        headers.remove(ERROR_HEADER);
    }
    value
}

fn assert_unsupported(error: &ClientError, reason: &str) {
    match error {
        ClientError::UnsupportedEnvelope { reason: actual, .. } => {
            assert_eq!(actual, reason, "{error:?}")
        }
        other => panic!("expected UnsupportedEnvelope({reason}), got {other:?}"),
    }
}

#[test]
fn seal_bytes_refuses_a_non_current_read_only_alias() {
    let codec = codec();
    let old = KeyAlias::parse("k1").expect("old alias");
    let error = codec
        .seal_bytes(
            b"secret",
            "run",
            Field::Value,
            &[0_u8; 12],
            &old,
            None,
            None,
        )
        .expect_err("read-only alias must be refused");
    assert!(
        matches!(error, ClientError::KeyNotFound { .. }),
        "{error:?}"
    );

    let current = KeyAlias::parse("k2").expect("current alias");
    codec
        .seal_bytes(
            b"secret",
            "run",
            Field::Value,
            &[0_u8; 12],
            &current,
            None,
            None,
        )
        .expect("current writable alias");
}

#[test]
fn param_seal_refuses_workflow_error_header() {
    let codec = codec();
    let headers = HashMap::from([(ERROR_HEADER.to_owned(), "application".to_owned())]);
    let error = codec
        .seal_logical(
            &json!({"name": "Error", "message": "boom"}),
            "run",
            Field::Param,
            None,
            None,
            Some(&headers),
        )
        .expect_err("param error header must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn param_open_refuses_workflow_error_header() {
    let codec = codec();
    let sealed = codec
        .seal_logical(&json!({"x": 1}), "run", Field::Param, None, None, None)
        .expect("seal");
    let tampered = with_error_header(sealed, "application");
    let error = codec
        .decode_wire(&tampered, "run", Field::Param, None, None)
        .expect_err("param error header must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn resolved_open_refuses_workflow_error_header() {
    let codec = codec();
    let sealed = codec
        .seal_logical(&json!({"x": 1}), "run", Field::Value, None, None, None)
        .expect("seal");
    let tampered = with_error_header(sealed, "application");
    let error = codec
        .decode_wire(
            &tampered,
            "run",
            Field::Value,
            Some(Outcome::Resolved),
            None,
        )
        .expect_err("resolved error header must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn rejected_open_requires_workflow_error_header() {
    let codec = codec();
    let headers = HashMap::from([(ERROR_HEADER.to_owned(), "application".to_owned())]);
    let sealed = codec
        .seal_logical(
            &json!({"name": "Error", "message": "boom"}),
            "run",
            Field::Value,
            Some(Outcome::Rejected),
            None,
            Some(&headers),
        )
        .expect("seal");
    let tampered = without_error_header(sealed);
    let error = codec
        .decode_wire(
            &tampered,
            "run",
            Field::Value,
            Some(Outcome::Rejected),
            None,
        )
        .expect_err("rejected value without error header must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn unknown_workflow_error_kind_is_refused() {
    let codec = codec();
    let sealed = codec
        .seal_logical(&json!({"x": 1}), "run", Field::Value, None, None, None)
        .expect("seal");
    let tampered = with_error_header(sealed, "not-a-kind");
    let error = codec
        .decode_wire(
            &tampered,
            "run",
            Field::Value,
            Some(Outcome::Resolved),
            None,
        )
        .expect_err("unknown error kind must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn rejected_value_requires_failure_shape_on_write_and_read() {
    let codec = codec();
    let headers = HashMap::from([(ERROR_HEADER.to_owned(), "application".to_owned())]);
    let error = codec
        .seal_logical(
            &json!("scalar"),
            "run",
            Field::Value,
            Some(Outcome::Rejected),
            None,
            Some(&headers),
        )
        .expect_err("scalar rejection must be refused");
    assert_unsupported(&error, "invalid_plaintext");

    let plaintext = canonical_encode(&json!({"name": "Broken", "message": 7})).expect("canonical");
    let sealed = raw_seal(&codec, &plaintext, "run", Field::Value, Some(&headers));
    let error = codec
        .decode_wire(&sealed, "run", Field::Value, Some(Outcome::Rejected), None)
        .expect_err("malformed failure shape must be refused after authentication");
    assert_unsupported(&error, "invalid_plaintext");
}

#[test]
fn failure_stacks_are_removed_recursively_when_disabled() {
    let codec = ProtectedCodec::new(ORIGIN, &protection_with(false)).expect("codec");
    let failure = json!({
        "name": "Outer",
        "message": "boom",
        "stack": "outer-stack",
        "cause": {
            "name": "Inner",
            "message": "cause",
            "stack": "inner-stack",
            "cause": {"name": "Leaf", "message": "leaf", "stack": "leaf-stack"}
        }
    });
    let sealed = codec
        .encode_failure(&failure, "application", "run")
        .expect("encode failure");
    let decoded = codec
        .decode_wire(&sealed, "run", Field::Value, Some(Outcome::Rejected), None)
        .expect("decode failure");
    let rendered = serde_json::to_string(&decoded).expect("json");
    assert!(!rendered.contains("stack"), "{rendered}");
    assert_eq!(decoded["cause"]["name"], "Inner");
    assert_eq!(decoded["cause"]["cause"]["name"], "Leaf");
}

#[test]
fn failure_stacks_are_kept_when_enabled() {
    let codec = ProtectedCodec::new(ORIGIN, &protection_with(true)).expect("codec");
    let failure = json!({
        "name": "Outer",
        "message": "boom",
        "stack": "outer-stack",
        "cause": {"name": "Inner", "message": "cause", "stack": "inner-stack"}
    });
    let sealed = codec
        .encode_failure(&failure, "application", "run")
        .expect("encode failure");
    let decoded = codec
        .decode_wire(&sealed, "run", Field::Value, Some(Outcome::Rejected), None)
        .expect("decode failure");
    assert_eq!(decoded["stack"], "outer-stack");
    assert_eq!(decoded["cause"]["stack"], "inner-stack");
}

#[test]
fn secret_key_types_redact_debug_output() {
    let encryption = EncryptionKey::new([7_u8; 32]).expect("encryption key");
    let fingerprint = FingerprintKey::new([9_u8; 32]).expect("fingerprint key");
    assert_eq!(format!("{encryption:?}"), "EncryptionKey(<redacted>)");
    assert_eq!(format!("{fingerprint:?}"), "FingerprintKey(<redacted>)");
}

#[test]
fn protected_param_creation_without_a_value_seals_null() {
    let codec = codec();
    let payload_codec = PayloadCodec::Protected(codec.clone());
    let prepared = payload_codec
        .prepare_param(&Value::default(), "run")
        .expect("prepare param");
    assert!(prepared.data.is_some(), "empty param must be encrypted");
    let decoded = codec
        .decode_wire(&prepared, "run", Field::Param, None, None)
        .expect("decode param");
    assert_eq!(decoded, JsonValue::Null);
}

#[test]
fn envelope_version_above_max_safe_integer_is_rejected() {
    let codec = codec();
    let alias = codec.current_alias().to_string();
    let envelope = json!({
        "v": (1_u64 << 53),
        "alg": "A256GCM",
        "nonce": "AAAAAAAAAAAAAAAA",
        "ciphertext": "AA",
        "tag": "AAAAAAAAAAAAAAAAAAAAAA"
    });
    let data = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&envelope).expect("envelope json"));
    let value = Value {
        headers: Some(HashMap::from([(KEY_ALIAS_HEADER.to_owned(), alias)])),
        data: Some(data),
    };
    let error = codec
        .open_wire(&value, "run", Field::Value, None, None)
        .expect_err("unsafe envelope version must be rejected");
    assert_unsupported(&error, "malformed_envelope");
}

#[test]
fn canonical_depth_failures_are_typed_invalid_plaintext() {
    let mut deep = JsonValue::Null;
    for _ in 0..600 {
        deep = json!([deep]);
    }
    let error = codec()
        .seal_logical(&deep, "run", Field::Value, None, None, None)
        .expect_err("deep value must be refused");
    assert_unsupported(&error, "invalid_plaintext");

    let mut raw = vec![0x00];
    for _ in 0..2_000 {
        let mut next = vec![0x05];
        next.extend_from_slice(&1_u32.to_be_bytes());
        next.extend_from_slice(&raw);
        raw = next;
    }
    assert!(canonical_decode(&raw).is_err());
}

#[test]
fn canonical_encoding_distinguishes_bool_and_number_but_not_int_and_float() {
    assert_ne!(
        canonical_encode(&json!(true)).expect("bool"),
        canonical_encode(&json!(1)).expect("int")
    );
    assert_eq!(
        canonical_encode(&json!(1)).expect("int"),
        canonical_encode(&json!(1.0)).expect("float")
    );
}

#[test]
fn worker_subject_encodes_only_contract_characters() {
    let cases = [
        ("orders@staging", "workers.orders%40staging"),
        ("team:orders/eu?x#y", "workers.team%3Aorders%2Feu%3Fx%23y"),
        ("a b*>", "workers.a%20b%2A%3E"),
        ("a%40b", "workers.a%2540b"),
        ("a+b!$&'(),;_~-=", "workers.a+b!$&'(),;_~-="),
        ("orders.eu", "workers.orders.eu"),
    ];
    for (group, expected) in cases {
        assert_eq!(worker_subject(group), expected, "group {group:?}");
    }
}

#[test]
fn worker_subject_encoding_is_utf8_and_uppercase() {
    assert_eq!(worker_subject("caf\u{00e9} @"), "workers.caf\u{00e9}%20%40");
    assert_eq!(worker_subject("a\u{7f}b"), "workers.a%7Fb");
}

#[test]
fn seal_and_open_refuse_a_named_origin_other_than_the_keyring_origin() {
    let codec = codec();
    let error = codec
        .seal_bytes_with_origin(
            "other-origin",
            b"secret",
            "run",
            Field::Value,
            &[0_u8; 12],
            codec.current_alias(),
            None,
            None,
        )
        .expect_err("foreign seal origin must be refused");
    assert_unsupported(&error, "invalid_value");

    let sealed = codec
        .seal_logical(&json!({"x": 1}), "run", Field::Value, None, None, None)
        .expect("seal");
    let error = codec
        .open_with_origin(
            "other-origin",
            &sealed_json(&sealed),
            "run",
            Field::Value,
            None,
            None,
        )
        .expect_err("foreign open origin must be refused");
    assert_unsupported(&error, "invalid_value");
}

#[test]
fn restore_receipt_lists_fingerprint_only_aliases() {
    let old_codec = ProtectedCodec::new(
        ORIGIN,
        &PayloadProtection::single(
            ORIGIN,
            OriginProtection::new(KeyAlias::parse("k1").expect("current"), keys("k1"))
                .expect("origin protection"),
        ),
    )
    .expect("old codec");
    let current = codec();
    let param = current
        .seal_logical(
            &json!({"func": "child", "args": [], "kwargs": {}}),
            "run",
            Field::Param,
            None,
            None,
            None,
        )
        .expect("param");
    let fingerprint = old_codec
        .fingerprint(&json!({"args": [], "kwargs": {}}), None)
        .expect("fingerprint");
    let tags = HashMap::from([("workflow:args".to_owned(), fingerprint)]);

    let receipt = durable_nats_sdk::protection::restore_receipt_with_tags(
        ORIGIN,
        &[(Field::Param, &param)],
        &[&tags],
    )
    .expect("receipt");
    let entries = receipt["requiredKeys"].as_array().expect("required keys");
    let mut by_alias = BTreeMap::new();
    for entry in entries {
        by_alias.insert(
            entry["alias"].as_str().expect("alias").to_owned(),
            entry.clone(),
        );
    }
    assert_eq!(by_alias["k1"]["purposes"], json!(["fingerprint"]));
    assert_eq!(
        by_alias["k2"]["purposes"],
        json!(["decrypt", "fingerprint"])
    );
    assert_eq!(by_alias["k1"]["envelopeVersions"], json!([]));
    assert_eq!(by_alias["k1"]["algorithms"], json!([]));
}

#[test]
fn client_construction_refuses_a_known_transport_origin_mismatch() {
    use durable_nats_sdk::client::{Client, ClientConfig};
    use durable_nats_sdk::connect_network::ConnectNetwork;
    use std::sync::Arc;

    let network = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:4222",
        "transport-origin",
        "http://127.0.0.1:8080",
    ));
    let config = ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080")
        .group(ORIGIN)
        .payload_protection(protection_with(false));
    let error = match Client::try_with_network(config, network) {
        Ok(_) => panic!("mismatched transport origin must fail"),
        Err(error) => error,
    };
    assert_unsupported(&error, "invalid_value");

    let matching = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:4222",
        ORIGIN,
        "http://127.0.0.1:8080",
    ));
    let config = ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080")
        .group(ORIGIN)
        .payload_protection(protection_with(false));
    Client::try_with_network(config, matching).expect("matching origin");

    let unprotected = Arc::new(ConnectNetwork::new(
        "nats://127.0.0.1:4222",
        "transport-origin",
        "http://127.0.0.1:8080",
    ));
    let config = ClientConfig::new("nats://127.0.0.1:4222", "http://127.0.0.1:8080").group(ORIGIN);
    Client::try_with_network(config, unprotected).expect("clear client");
}

fn protected_client(
    network: std::sync::Arc<durable_nats_sdk::local_network::LocalNetwork>,
) -> durable_nats_sdk::client::Client {
    use durable_nats_sdk::client::{Client, ClientConfig};
    Client::with_network(
        ClientConfig::new("local://", "http://local")
            .group(ORIGIN)
            .payload_protection(protection_with(false)),
        network,
    )
}

fn protected_transport(
    network: std::sync::Arc<durable_nats_sdk::local_network::LocalNetwork>,
) -> std::sync::Arc<durable_nats_sdk::network::Transport> {
    std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(codec()),
    ))
}

async fn run_task(
    registry: durable_nats_sdk::worker::Registry,
    transport: std::sync::Arc<durable_nats_sdk::network::Transport>,
    task_id: &str,
) -> durable_nats_sdk::error::Result<()> {
    durable_nats_sdk::worker::process_task(
        std::sync::Arc::new(registry),
        transport,
        task_id,
        0,
        "worker-pid",
        30_000,
        std::sync::Arc::new(durable_nats_sdk::context::DependencyMap::new()),
    )
    .await
}

fn decode_value(value: &Value) -> JsonValue {
    durable_nats_sdk::codec::decode::<JsonValue>(value)
        .expect("decode")
        .expect("present")
}

#[tokio::test]
async fn protected_sleep_completes_only_on_the_empty_timer_marker() -> anyhow::Result<()> {
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::worker::Registry;
    use std::time::Duration;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let promises = client.promises();
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .tag("workflow:timer", "true")
                .tag("workflow:branch", "run")
                .tag("workflow:parent", "run"),
        )
        .await?;
    promises.resolve_empty("run/0").await?;

    let mut registry = Registry::new();
    registry.register("workflow", |ctx, _args| async move {
        ctx.sleep(Duration::from_millis(10)).await?;
        durable_nats_sdk::codec::encode(&json!("done"))
    });
    run_task(registry, protected_transport(network), "run").await?;
    let root = client.promises().get("run").await?;
    assert!(root.is_resolved(), "{root:?}");
    let result = codec().decode_wire(
        &root.value,
        "run",
        Field::Value,
        Some(Outcome::Resolved),
        None,
    )?;
    assert_eq!(result, json!("done"));
    Ok(())
}

#[tokio::test]
async fn protected_sleep_rejects_a_non_empty_timer_resolution() -> anyhow::Result<()> {
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::worker::Registry;
    use std::time::Duration;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let promises = client.promises();
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .tag("workflow:timer", "true")
                .tag("workflow:branch", "run")
                .tag("workflow:parent", "run"),
        )
        .await?;
    promises
        .resolve(
            "run/0",
            durable_nats_sdk::codec::encode(&json!({"unexpected": true}))?,
        )
        .await?;

    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            ctx.sleep(Duration::from_millis(10)).await?;
            durable_nats_sdk::codec::encode(&json!("unreachable"))
        },
        RegistrationOptions::new().retry_policy(RetryPolicy::no_retry()),
    );
    run_task(registry, protected_transport(network), "run").await?;
    let root = client.promises().get("run").await?;
    assert!(root.is_rejected(), "{root:?}");
    let message = PayloadCodec::Protected(codec()).decode_rejection_message(&root.value, "run")?;
    assert!(message.contains("timer promise resolved"), "{message}");
    Ok(())
}

#[tokio::test]
async fn protected_sleep_rejected_timer_is_a_failure() -> anyhow::Result<()> {
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::worker::Registry;
    use std::time::Duration;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let promises = client.promises();
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .tag("workflow:timer", "true")
                .tag("workflow:branch", "run")
                .tag("workflow:parent", "run"),
        )
        .await?;
    promises
        .reject(
            "run/0",
            durable_nats_sdk::codec::encode(&json!({
                "name": "Error",
                "message": "timer-rejected"
            }))?,
        )
        .await?;

    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            ctx.sleep(Duration::from_millis(10)).await?;
            durable_nats_sdk::codec::encode(&json!("unreachable"))
        },
        RegistrationOptions::new().retry_policy(RetryPolicy::no_retry()),
    );
    run_task(registry, protected_transport(network), "run").await?;
    let root = client.promises().get("run").await?;
    assert!(root.is_rejected(), "{root:?}");
    let message = PayloadCodec::Protected(codec()).decode_rejection_message(&root.value, "run")?;
    assert!(message.contains("timer-rejected"), "{message}");
    Ok(())
}

#[tokio::test]
async fn lifecycle_child_rejection_is_not_decrypted() -> anyhow::Result<()> {
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let transport = protected_transport(network.clone());
    let promises = durable_nats_sdk::promises::PromiseClient::new(transport.clone());
    let fingerprint = codec().fingerprint(&json!([]), None)?;
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .tag("workflow:fn", "child")
                .tag("workflow:branch", "run")
                .tag("workflow:parent", "run")
                .tag("workflow:args", fingerprint),
        )
        .await?;
    transport
        .send(
            "promise.settle",
            &json!({"id": "run/0", "state": "rejected_timedout", "value": {}}),
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("child", |_ctx, _args| async move { Ok(Value::default()) });
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            ctx.step("child", Vec::new()).await?;
            Ok(Value::default())
        },
        RegistrationOptions::new().retry_policy(RetryPolicy::no_retry()),
    );
    run_task(registry, transport.clone(), "run").await?;
    let root = client.promises().get("run").await?;
    assert!(root.is_rejected(), "{root:?}");
    let message = PayloadCodec::Protected(codec()).decode_rejection_message(&root.value, "run")?;
    assert!(message.contains("child promise rejected"), "{message}");
    assert_eq!(
        transport.parked_tasks().lock().expect("parked").get("run"),
        None
    );
    Ok(())
}

#[tokio::test]
async fn protected_inline_child_gets_canonical_args_and_decoded_result() -> anyhow::Result<()> {
    use durable_nats_sdk::worker::Registry;
    use std::sync::atomic::{AtomicBool, Ordering};

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;

    let saw_integer = std::sync::Arc::new(AtomicBool::new(false));
    let child_seen = saw_integer.clone();
    let mut registry = Registry::new();
    registry.register("child", move |_ctx, args| {
        let child_seen = child_seen.clone();
        async move {
            let value = decode_value(&args[0]);
            child_seen.store(value.as_i64() == Some(2), Ordering::SeqCst);
            durable_nats_sdk::codec::encode(&value)
        }
    });
    registry.register("workflow", |ctx, _args| async move {
        let value = ctx
            .step("child", vec![durable_nats_sdk::codec::encode(&json!(2.0))?])
            .await?;
        let decoded = decode_value(&value);
        assert_eq!(decoded.as_i64(), Some(2), "live child result: {decoded}");
        durable_nats_sdk::codec::encode(&decoded)
    });
    run_task(registry, protected_transport(network), "run").await?;
    let root = client.promises().get("run").await?;
    assert!(root.is_resolved(), "{root:?}");
    assert!(saw_integer.load(Ordering::SeqCst));
    assert_eq!(
        codec().decode_wire(
            &root.value,
            "run",
            Field::Value,
            Some(Outcome::Resolved),
            None
        )?,
        json!(2)
    );
    Ok(())
}

#[tokio::test]
async fn protected_detached_child_gets_canonical_args() -> anyhow::Result<()> {
    use durable_nats_sdk::worker::Registry;
    use std::sync::atomic::{AtomicBool, Ordering};

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;

    let saw_integer = std::sync::Arc::new(AtomicBool::new(false));
    let child_seen = saw_integer.clone();
    let mut registry = Registry::new();
    registry.register("child", move |_ctx, args| {
        let child_seen = child_seen.clone();
        async move {
            let value = decode_value(&args[0]);
            child_seen.store(value.as_i64() == Some(2), Ordering::SeqCst);
            durable_nats_sdk::codec::encode(&value)
        }
    });
    registry.register("workflow", |ctx, _args| async move {
        ctx.detached("child", vec![durable_nats_sdk::codec::encode(&json!(2.0))?])
            .await?;
        Ok(Value::default())
    });
    let transport = protected_transport(network.clone());
    run_task(registry, transport.clone(), "run").await?;
    for _ in 0..50 {
        if client.promises().get("run/0").await?.is_settled() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let mut child_registry = Registry::new();
    let child_seen = saw_integer.clone();
    child_registry.register("child", move |_ctx, args| {
        let child_seen = child_seen.clone();
        async move {
            let value = decode_value(&args[0]);
            child_seen.store(value.as_i64() == Some(2), Ordering::SeqCst);
            durable_nats_sdk::codec::encode(&value)
        }
    });
    run_task(child_registry, transport, "run/0").await?;
    assert!(saw_integer.load(Ordering::SeqCst));
    Ok(())
}

#[test]
fn protected_replay_reports_redact_render_and_export_but_keep_typed_values() {
    use durable_nats_sdk::context::CallKind;
    use durable_nats_sdk::replay::{ReplayCall, ReplayOutcome, ReplayReport, StoredOutcome};

    let secret = Value {
        headers: None,
        data: Some("root-secret".to_owned()),
    };
    let report = ReplayReport {
        root_id: "run".to_owned(),
        function: "workflow".to_owned(),
        calls: vec![ReplayCall {
            seq: 0,
            child_id: "run/0".to_owned(),
            kind: CallKind::Step,
            function: Some("child".to_owned()),
            stored: StoredOutcome::Rejected(Value {
                headers: None,
                data: Some("child-secret-stack".to_owned()),
            }),
        }],
        outcome: ReplayOutcome::Completed {
            value: secret,
            matches_stored: Some(true),
        },
        provider_calls: 0,
        protected: true,
    };

    let debug = format!("{report:?}");
    let display = format!("{report}");
    let exported = serde_json::to_string(&report).expect("serialize");
    for rendered in [&debug, &display, &exported] {
        assert!(!rendered.contains("root-secret"), "{rendered}");
        assert!(!rendered.contains("child-secret-stack"), "{rendered}");
        assert!(rendered.contains("redacted"), "{rendered}");
    }

    match &report.outcome {
        ReplayOutcome::Completed { value, .. } => {
            assert_eq!(value.data.as_deref(), Some("root-secret"));
        }
        other => panic!("unexpected outcome {other:?}"),
    }

    let clear = ReplayReport {
        protected: false,
        ..report
    };
    assert!(format!("{clear:?}").contains("root-secret"));
    assert!(serde_json::to_string(&clear)
        .expect("serialize")
        .contains("root-secret"));
}

#[test]
fn protected_replay_failure_text_is_redacted() {
    use durable_nats_sdk::replay::{ReplayOutcome, ReplayReport};

    let report = ReplayReport {
        root_id: "run".to_owned(),
        function: "workflow".to_owned(),
        calls: Vec::new(),
        outcome: ReplayOutcome::Failed {
            error: "failure-secret".to_owned(),
            matches_stored: Some(true),
        },
        provider_calls: 0,
        protected: true,
    };
    for rendered in [
        format!("{report:?}"),
        format!("{report}"),
        serde_json::to_string(&report).expect("serialize"),
    ] {
        assert!(!rendered.contains("failure-secret"), "{rendered}");
        assert!(rendered.contains("redacted"), "{rendered}");
    }
}

fn tamper_ciphertext(value: &Value) -> Value {
    let raw = URL_SAFE_NO_PAD
        .decode(value.data.as_deref().expect("data"))
        .expect("base64");
    let envelope: JsonValue = serde_json::from_slice(&raw).expect("envelope");
    let ciphertext = envelope["ciphertext"].as_str().expect("ciphertext");
    let mut chars: Vec<char> = ciphertext.chars().collect();
    chars[0] = if chars[0] == 'A' { 'B' } else { 'A' };
    let tampered = format!(
        concat!(
            "{{\"v\":{},\"alg\":\"{}\",\"nonce\":\"{}\",",
            "\"ciphertext\":\"{}\",\"tag\":\"{}\"}}"
        ),
        envelope["v"].as_u64().expect("v"),
        envelope["alg"].as_str().expect("alg"),
        envelope["nonce"].as_str().expect("nonce"),
        chars.into_iter().collect::<String>(),
        envelope["tag"].as_str().expect("tag"),
    );
    Value {
        headers: value.headers.clone(),
        data: Some(URL_SAFE_NO_PAD.encode(tampered.as_bytes())),
    }
}

async fn replay_with_root_value(
    stored: JsonValue,
    returned: JsonValue,
) -> anyhow::Result<durable_nats_sdk::replay::ReplayReport> {
    use durable_nats_sdk::replay::replay;
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let clear_stored = durable_nats_sdk::codec::encode(&stored)?;
    client.promises().resolve("run", clear_stored).await?;

    let mut registry = Registry::new();
    registry.register("workflow", move |_ctx, _args| {
        let returned = returned.clone();
        async move { durable_nats_sdk::codec::encode(&returned) }
    });
    let transport = protected_transport(network);
    Ok(replay(transport, &registry, "run").await?)
}

#[tokio::test]
async fn protected_replay_uses_canonical_equality() -> anyhow::Result<()> {
    use durable_nats_sdk::replay::ReplayOutcome;

    for (stored, returned, expected) in [
        (json!(true), json!(1), Some(false)),
        (json!(1), json!(1.0), Some(true)),
        (json!(1.0), json!(1), Some(true)),
    ] {
        let report = replay_with_root_value(stored.clone(), returned.clone()).await?;
        match report.outcome {
            ReplayOutcome::Completed { matches_stored, .. } => {
                assert_eq!(
                    matches_stored, expected,
                    "stored={stored} returned={returned}"
                );
            }
            other => panic!("unexpected outcome {other:?}"),
        }
    }
    Ok(())
}

#[tokio::test]
async fn protected_replay_authenticates_a_rejected_root_when_code_returns() -> anyhow::Result<()> {
    use durable_nats_sdk::replay::{replay, ReplayOutcome};
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let stored = codec().encode_failure(
        &json!({"name": "Error", "message": "stored-boom"}),
        "application",
        "run",
    )?;
    let tampered = tamper_ciphertext(&stored);
    let transport = protected_transport(network.clone());
    transport
        .send(
            "promise.settle",
            &json!({"id": "run", "state": "rejected", "value": tampered}),
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move {
        durable_nats_sdk::codec::encode(&json!("patched"))
    });
    let report = replay(transport, &registry, "run").await?;
    assert!(
        matches!(report.outcome, ReplayOutcome::Corrupt { .. }),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn protected_replay_authenticates_a_resolved_root_when_code_raises() -> anyhow::Result<()> {
    use durable_nats_sdk::replay::{replay, ReplayOutcome};
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let stored = codec().seal_logical(
        &json!({"answer": 42}),
        "run",
        Field::Value,
        Some(Outcome::Resolved),
        None,
        None,
    )?;
    let tampered = tamper_ciphertext(&stored);
    let transport = protected_transport(network.clone());
    transport
        .send(
            "promise.settle",
            &json!({"id": "run", "state": "resolved", "value": tampered}),
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("workflow", |_ctx, _args| async move {
        Err(ClientError::Rejected("patched-boom".to_owned()))
    });
    let report = replay(transport, &registry, "run").await?;
    assert!(
        matches!(report.outcome, ReplayOutcome::Corrupt { .. }),
        "{report:?}"
    );
    Ok(())
}

#[tokio::test]
async fn replay_lifecycle_root_markers_keep_their_outcome() -> anyhow::Result<()> {
    use durable_nats_sdk::replay::{replay, ReplayOutcome};
    use durable_nats_sdk::worker::Registry;

    for state in ["rejected_timedout", "rejected_canceled"] {
        let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
        let client = protected_client(network.clone());
        client
            .workflows()
            .start("run", "workflow", &json!([]))
            .await?;
        let transport = protected_transport(network.clone());
        transport
            .send(
                "promise.settle",
                &json!({"id": "run", "state": state, "value": {}}),
            )
            .await?;

        let mut registry = Registry::new();
        registry.register("workflow", |_ctx, _args| async move {
            durable_nats_sdk::codec::encode(&json!("patched"))
        });
        let report = replay(transport.clone(), &registry, "run").await?;
        match report.outcome {
            ReplayOutcome::Completed { matches_stored, .. } => {
                assert_eq!(matches_stored, None);
            }
            other => panic!("unexpected outcome {other:?}"),
        }

        let mut registry = Registry::new();
        registry.register("workflow", |_ctx, _args| async move {
            Err(ClientError::Rejected("replayed-boom".to_owned()))
        });
        let report = replay(transport, &registry, "run").await?;
        match report.outcome {
            ReplayOutcome::Failed {
                error,
                matches_stored,
            } => {
                assert!(error.contains("replayed-boom"), "{error}");
                assert_eq!(matches_stored, None);
            }
            other => panic!("unexpected outcome {other:?}"),
        }
    }
    Ok(())
}

fn protection_only(alias: &str) -> PayloadProtection {
    let (encryption, fingerprint) = match alias {
        "k1" => ([1_u8; 32], [2_u8; 32]),
        _ => ([3_u8; 32], [4_u8; 32]),
    };
    let keys = BTreeMap::from([(
        KeyAlias::parse(alias).expect("alias"),
        KeyEntry::new(encryption, fingerprint, false).expect("key"),
    )]);
    PayloadProtection::single(
        ORIGIN,
        OriginProtection::new(KeyAlias::parse(alias).expect("current"), keys)
            .expect("origin protection"),
    )
}

fn protection_with_current(current: &str) -> PayloadProtection {
    let origin = OriginProtection::new(KeyAlias::parse(current).expect("current"), keys(current))
        .expect("origin protection");
    PayloadProtection::single(ORIGIN, origin)
}

#[tokio::test]
async fn race_choice_fingerprints_use_the_outer_alias_after_rotation() -> anyhow::Result<()> {
    use durable_nats_sdk::context::{DependencyMap, Race};
    use durable_nats_sdk::replay::{replay, ReplayOutcome};
    use durable_nats_sdk::worker::Registry;
    use std::time::Duration;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let old_codec = ProtectedCodec::new(ORIGIN, &protection_with_current("k1"))?;
    let old_transport = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(old_codec),
    ));
    let old_promises = durable_nats_sdk::promises::PromiseClient::new(old_transport.clone());
    old_promises
        .create(
            durable_nats_sdk::promises::CreateOptions::new("race", i64::MAX)
                .tag("workflow:fn", "workflow")
                .tag("workflow:target", "nats://workers.orders"),
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("workflow", |ctx, _args| async move {
        let outcome = ctx
            .race(
                Race::new()
                    .step("child-a", Vec::new())
                    .timeout(Duration::from_secs(120))
                    .step("child-b", Vec::new())
                    .timeout(Duration::from_secs(120)),
            )
            .await?;
        durable_nats_sdk::codec::encode(&outcome.branch)
    });
    registry.register("child-a", |_ctx, _args| async move {
        durable_nats_sdk::codec::encode(&json!("a"))
    });
    registry.register("child-b", |_ctx, _args| async move {
        durable_nats_sdk::codec::encode(&json!("b"))
    });
    let registry = std::sync::Arc::new(registry);

    let run_with = |transport: std::sync::Arc<durable_nats_sdk::network::Transport>| {
        let registry = registry.clone();
        async move {
            let response = transport.send("task.get", json!({"id": "race"})).await?;
            let version = response.data["task"]["version"].as_i64().unwrap_or(0) as i32;
            durable_nats_sdk::worker::process_task(
                registry,
                transport,
                "race",
                version,
                "worker-pid",
                30_000,
                std::sync::Arc::new(DependencyMap::new()),
            )
            .await
        }
    };

    run_with(old_transport.clone()).await?;
    let choice = old_promises.get("race/0").await?;
    assert!(choice.is_pending(), "{choice:?}");
    old_promises
        .resolve("race/2", durable_nats_sdk::codec::encode(&json!("b"))?)
        .await?;
    old_promises
        .resolve("race/1", durable_nats_sdk::codec::encode(&json!("a"))?)
        .await?;

    let rotated = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(ProtectedCodec::new(ORIGIN, &protection_with_current("k2"))?),
    ));
    run_with(rotated.clone()).await?;

    let root = old_promises.get("race").await?;
    if root.is_rejected() {
        let rotated_codec =
            PayloadCodec::Protected(ProtectedCodec::new(ORIGIN, &protection_with_current("k2"))?);
        eprintln!(
            "root rejection: {}",
            rotated_codec.decode_rejection_message(&root.value, "race")?
        );
    }
    assert!(root.is_resolved(), "{root:?}");
    let choice = old_promises.get("race/0").await?;
    assert!(
        choice
            .tags
            .get("workflow:args")
            .is_some_and(|value| value.starts_with("v1.k1.")),
        "{:?}",
        choice.tags
    );
    let report = replay(rotated, &registry, "race").await?;
    assert!(
        matches!(report.outcome, ReplayOutcome::Completed { .. }),
        "{report:?}"
    );
    Ok(())
}

async fn task_version(
    transport: &std::sync::Arc<durable_nats_sdk::network::Transport>,
    task_id: &str,
) -> i32 {
    let response = transport
        .send("task.get", json!({"id": task_id}))
        .await
        .expect("task.get");
    response.data["task"]["version"].as_i64().unwrap_or(0) as i32
}

#[tokio::test]
async fn missing_key_before_any_effect_closes_the_marker_and_parks() -> anyhow::Result<()> {
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let old_codec = ProtectedCodec::new(ORIGIN, &protection_with_current("k1"))?;
    let old_transport = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(old_codec.clone()),
    ));
    let old_promises = durable_nats_sdk::promises::PromiseClient::new(old_transport);
    let param = old_codec.seal_logical(
        &json!({"func": "workflow", "args": [], "kwargs": {}}),
        "run",
        Field::Param,
        None,
        None,
        None,
    )?;
    old_promises
        .create(
            durable_nats_sdk::promises::CreateOptions::new("run", i64::MAX)
                .param(param)
                .tag("workflow:fn", "workflow")
                .tag("workflow:target", "nats://workers.orders"),
        )
        .await?;

    let missing = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(ProtectedCodec::new(ORIGIN, &protection_only("k2"))?),
    ));
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |_ctx, _args| async move { durable_nats_sdk::codec::encode(&json!("ok")) },
        RegistrationOptions::new().not_idempotent(),
    );
    durable_nats_sdk::worker::process_task(
        std::sync::Arc::new(registry),
        missing.clone(),
        "run",
        0,
        "worker-pid",
        30_000,
        std::sync::Arc::new(durable_nats_sdk::context::DependencyMap::new()),
    )
    .await?;

    let marker = old_promises.get("run/inflight/0").await?;
    assert!(marker.is_resolved(), "{marker:?}");
    let root = old_promises.get("run").await?;
    assert!(root.is_pending(), "{root:?}");
    assert_eq!(
        missing
            .parked_tasks()
            .lock()
            .expect("parked")
            .get("run")
            .map(String::as_str),
        Some("key_not_found")
    );

    let version = task_version(&missing, "run").await;
    durable_nats_sdk::promises::task_release(&missing, "run", version).await?;
    let restored = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(ProtectedCodec::new(ORIGIN, &protection_with(false))?),
    ));
    let mut registry = Registry::new();
    registry.register_with_options(
        "workflow",
        |_ctx, _args| async move { durable_nats_sdk::codec::encode(&json!("ok")) },
        RegistrationOptions::new().not_idempotent(),
    );
    durable_nats_sdk::worker::process_task(
        std::sync::Arc::new(registry),
        restored,
        "run",
        version,
        "worker-pid",
        30_000,
        std::sync::Arc::new(durable_nats_sdk::context::DependencyMap::new()),
    )
    .await?;
    let root = old_promises.get("run").await?;
    assert!(root.is_resolved(), "{root:?}");
    Ok(())
}

#[tokio::test]
async fn missing_key_after_a_new_effect_keeps_the_marker_pending() -> anyhow::Result<()> {
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let missing_codec = ProtectedCodec::new(ORIGIN, &protection_only("k2"))?;
    let missing = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(missing_codec.clone()),
    ));
    let missing_promises = durable_nats_sdk::promises::PromiseClient::new(missing.clone());
    missing_promises
        .create(
            durable_nats_sdk::promises::CreateOptions::new("run", i64::MAX)
                .tag("workflow:fn", "workflow")
                .tag("workflow:target", "nats://workers.orders"),
        )
        .await?;

    let old_codec = ProtectedCodec::new(ORIGIN, &protection_with_current("k1"))?;
    let old_transport = std::sync::Arc::new(durable_nats_sdk::network::Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(old_codec.clone()),
    ));
    let old_promises = durable_nats_sdk::promises::PromiseClient::new(old_transport);
    let child_param = old_codec.seal_logical(
        &json!({"func": "child", "args": [], "kwargs": {}}),
        "run/1",
        Field::Param,
        None,
        None,
        None,
    )?;
    let fingerprint = old_codec.fingerprint(&json!([]), None)?;
    old_promises
        .create(
            durable_nats_sdk::promises::CreateOptions::new("run/1", i64::MAX)
                .param(child_param)
                .tag("workflow:fn", "child")
                .tag("workflow:parent", "run")
                .tag("workflow:args", fingerprint),
        )
        .await?;
    old_promises
        .resolve(
            "run/1",
            durable_nats_sdk::codec::encode(&json!("child-result"))?,
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("child", |_ctx, _args| async move {
        durable_nats_sdk::codec::encode(&json!("child-result"))
    });
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            ctx.step("child", Vec::new()).await?;
            ctx.step("child", Vec::new()).await?;
            durable_nats_sdk::codec::encode(&json!("done"))
        },
        RegistrationOptions::new().not_idempotent(),
    );
    let registry = std::sync::Arc::new(registry);
    let version = task_version(&missing, "run").await;
    durable_nats_sdk::worker::process_task(
        registry,
        missing.clone(),
        "run",
        version,
        "worker-pid",
        30_000,
        std::sync::Arc::new(durable_nats_sdk::context::DependencyMap::new()),
    )
    .await?;

    let marker = old_promises.get("run/inflight/0").await?;
    assert!(marker.is_pending(), "{marker:?}");
    assert_eq!(
        missing
            .parked_tasks()
            .lock()
            .expect("parked")
            .get("run")
            .map(String::as_str),
        Some("key_not_found")
    );
    Ok(())
}

#[tokio::test]
async fn detached_failure_fallback_settles_a_redacted_protection_failure() -> anyhow::Result<()> {
    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let transport = protected_transport(network);
    let (task, _) =
        durable_nats_sdk::promises::task_acquire(&transport, "run", 0, "worker-pid", 30_000)
            .await?;
    let settled =
        durable_nats_sdk::worker::settle_detached_failure(&transport, "run", task.version).await?;
    assert!(settled);

    let root = client.promises().get("run").await?;
    assert!(root.is_rejected(), "{root:?}");
    assert_eq!(
        root.value
            .headers
            .as_ref()
            .and_then(|headers| headers.get(ERROR_HEADER))
            .map(String::as_str),
        Some("protection_failed")
    );
    let decoded = codec().decode_wire(
        &root.value,
        "run",
        Field::Value,
        Some(Outcome::Rejected),
        None,
    )?;
    assert_eq!(decoded["name"], "ProtectionError");
    assert_eq!(
        decoded["message"],
        "detached child failure could not be encoded"
    );
    Ok(())
}

#[test]
fn protected_rejection_is_authenticated_before_interrupted_is_acted_on() {
    let codec = codec();
    let sealed = codec
        .encode_failure(
            &json!({"name": "Error", "message": "stopped"}),
            "interrupted",
            "run",
        )
        .expect("seal");
    let payload = PayloadCodec::Protected(codec);
    let error = payload
        .decode_rejection_error(&sealed, "run")
        .expect("authenticated interrupted");
    assert!(
        matches!(error, ClientError::Interrupted { .. }),
        "{error:?}"
    );

    let tampered = tamper_ciphertext(&sealed);
    let error = payload
        .decode_rejection_error(&tampered, "run")
        .expect_err("tampered interrupted must fail authentication");
    assert!(
        matches!(error, ClientError::AuthenticationFailed { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn child_interrupted_header_that_fails_to_open_is_a_protection_failure() -> anyhow::Result<()>
{
    use durable_nats_sdk::promises::CreateOptions;
    use durable_nats_sdk::retry::RetryPolicy;
    use durable_nats_sdk::worker::Registry;

    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let transport = protected_transport(network.clone());
    let codec = codec();
    let fingerprint = codec.fingerprint(&json!([]), None)?;
    let param = codec.seal_logical(&json!([]), "run/0", Field::Param, None, None, None)?;
    let rejected = codec.encode_failure(
        &json!({"name": "Error", "message": "stopped"}),
        "interrupted",
        "run/0",
    )?;
    let tampered = tamper_ciphertext(&rejected);
    let promises = durable_nats_sdk::promises::PromiseClient::new(transport.clone());
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .param(param)
                .tag("workflow:fn", "child")
                .tag("workflow:parent", "run")
                .tag("workflow:args", fingerprint),
        )
        .await?;
    transport
        .send(
            "promise.settle",
            &json!({"id": "run/0", "state": "rejected", "value": tampered}),
        )
        .await?;

    let mut registry = Registry::new();
    registry.register("child", |_ctx, _args| async move { Ok(Value::default()) });
    registry.register_with_options(
        "workflow",
        |ctx, _args| async move {
            ctx.step("child", Vec::new()).await?;
            Ok(Value::default())
        },
        RegistrationOptions::new().retry_policy(RetryPolicy::no_retry()),
    );
    durable_nats_sdk::worker::process_task(
        std::sync::Arc::new(registry),
        transport.clone(),
        "run",
        0,
        "worker-pid",
        30_000,
        std::sync::Arc::new(durable_nats_sdk::context::DependencyMap::new()),
    )
    .await?;

    let root = client.promises().get("run").await?;
    assert!(root.is_pending(), "{root:?}");
    assert_eq!(
        transport
            .parked_tasks()
            .lock()
            .expect("parked")
            .get("run")
            .map(String::as_str),
        Some("authentication_failed")
    );
    Ok(())
}

#[test]
fn protected_failure_messages_use_only_name_and_message() {
    let codec = ProtectedCodec::new(ORIGIN, &protection_with(true)).expect("codec");
    let sealed = codec
        .encode_failure(
            &json!({
                "name": "RuntimeError",
                "message": "race-secret",
                "stack": "Traceback secret",
                "cause": {"name": "Cause", "message": "cause-secret", "stack": "cause-stack"}
            }),
            "application",
            "run/0",
        )
        .expect("seal");
    let message = PayloadCodec::Protected(codec)
        .decode_rejection_message(&sealed, "run/0")
        .expect("message");
    assert_eq!(message, "RuntimeError: race-secret");
    assert!(!message.contains("Traceback"));
    assert!(!message.contains("cause-secret"));
}

#[tokio::test]
async fn lifecycle_rejection_awaits_without_protection_errors() -> anyhow::Result<()> {
    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    let handle = client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let transport = protected_transport(network);
    transport
        .send(
            "promise.settle",
            &json!({"id": "run", "state": "rejected_canceled", "value": {}}),
        )
        .await?;
    let error = handle
        .await_result()
        .await
        .expect_err("lifecycle rejection");
    assert!(
        matches!(&error, ClientError::Rejected(message) if message.contains("promise rejected")),
        "{error:?}"
    );
    Ok(())
}

#[tokio::test]
async fn interrupted_header_that_fails_to_open_is_not_an_interruption() -> anyhow::Result<()> {
    let network = std::sync::Arc::new(durable_nats_sdk::local_network::LocalNetwork::new());
    let client = protected_client(network.clone());
    let handle = client
        .workflows()
        .start("run", "workflow", &json!([]))
        .await?;
    let codec = codec();
    let sealed = codec.encode_failure(
        &json!({"name": "Error", "message": "stopped"}),
        "interrupted",
        "run",
    )?;
    let tampered = tamper_ciphertext(&sealed);
    let transport = protected_transport(network);
    transport
        .send(
            "promise.settle",
            &json!({"id": "run", "state": "rejected", "value": tampered}),
        )
        .await?;
    let error = handle.await_result().await.expect_err("protection failure");
    assert!(
        matches!(error, ClientError::AuthenticationFailed { .. }),
        "{error:?}"
    );
    Ok(())
}

#[test]
fn protected_pending_replay_summary_redacts_inner_reports() {
    use durable_nats_sdk::replay::{OutcomeCounts, PendingReport, ReplayOutcome, ReplayReport};

    let inner = ReplayReport {
        root_id: "run".to_owned(),
        function: "workflow".to_owned(),
        calls: Vec::new(),
        outcome: ReplayOutcome::Completed {
            value: Value {
                headers: None,
                data: Some("inner-secret".to_owned()),
            },
            matches_stored: Some(true),
        },
        provider_calls: 0,
        protected: false,
    };
    let summary = PendingReport {
        function: "workflow".to_owned(),
        runs: vec![inner],
        counts: OutcomeCounts {
            completed: 1,
            ..OutcomeCounts::default()
        },
        truncated: false,
        inventory_uncertain: false,
        protected: true,
    };
    for rendered in [
        format!("{summary:?}"),
        format!("{summary}"),
        serde_json::to_string(&summary).expect("serialize"),
    ] {
        assert!(!rendered.contains("inner-secret"), "{rendered}");
        assert!(rendered.contains("redacted"), "{rendered}");
    }
}

#[test]
fn unknown_workflow_error_kind_on_a_rejection_is_refused() {
    let codec = codec();
    let headers = HashMap::from([(ERROR_HEADER.to_owned(), "application".to_owned())]);
    let sealed = codec
        .seal_logical(
            &json!({"name": "Error", "message": "boom"}),
            "run",
            Field::Value,
            Some(Outcome::Rejected),
            None,
            Some(&headers),
        )
        .expect("seal");
    let tampered = with_error_header(sealed, "not-a-kind");
    let error = codec
        .decode_wire(
            &tampered,
            "run",
            Field::Value,
            Some(Outcome::Rejected),
            None,
        )
        .expect_err("unknown error kind must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn rejected_settlement_refuses_an_unknown_clear_error_kind() {
    let codec = codec();
    let mut value = durable_nats_sdk::codec::encode(&json!({
        "name": "Error",
        "message": "boom"
    }))
    .expect("encode");
    value.headers = Some(HashMap::from([(
        ERROR_HEADER.to_owned(),
        "not-a-kind".to_owned(),
    )]));
    let error = PayloadCodec::Protected(codec)
        .prepare_settlement("run", "rejected", &value)
        .expect_err("unknown error kind must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn resolved_settlement_refuses_a_clear_error_header() {
    let codec = codec();
    let mut value = durable_nats_sdk::codec::encode(&json!({"ok": true})).expect("encode");
    value.headers = Some(HashMap::from([(
        ERROR_HEADER.to_owned(),
        "application".to_owned(),
    )]));
    let error = PayloadCodec::Protected(codec)
        .prepare_settlement("run", "resolved", &value)
        .expect_err("resolved error header must be refused");
    assert_unsupported(&error, "forbidden_clear_metadata");
}

#[test]
fn validated_configuration_is_read_only_and_isolated_from_inputs() {
    let mut entries = keys("k2");
    let config = OriginProtection::new(KeyAlias::parse("k2").expect("current"), entries.clone())
        .expect("origin protection");
    entries.insert(
        KeyAlias::parse("k3").expect("alias"),
        KeyEntry::new([5_u8; 32], [6_u8; 32], false).expect("key"),
    );
    assert!(!config
        .keys()
        .contains_key(&KeyAlias::parse("k3").expect("alias")));

    let protection = PayloadProtection::single(ORIGIN, config);
    let mut origins = protection.origins().clone();
    origins.remove(ORIGIN);
    assert!(protection.for_origin(ORIGIN).is_some());
}

#[test]
fn failure_normalization_errors_are_invalid_plaintext() {
    let codec = codec();
    let mut deep = JsonValue::Null;
    for _ in 0..600 {
        deep = json!([deep]);
    }
    let error = codec
        .encode_failure(&deep, "application", "run")
        .expect_err("deep failure must be refused");
    assert_unsupported(&error, "invalid_plaintext");
}
