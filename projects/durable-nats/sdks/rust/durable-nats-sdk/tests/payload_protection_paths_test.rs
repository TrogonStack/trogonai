#![cfg(feature = "payload-protection")]

use std::collections::{BTreeMap, VecDeque};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::context::DependencyMap;
use durable_nats_sdk::error::{ClientError, Result};
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::protection::{
    Field, KeyAlias, KeyEntry, OriginProtection, PayloadCodec, PayloadProtection, ProtectedCodec,
    SignalIdentity,
};
use durable_nats_sdk::replay::ReplayOutcome;
use durable_nats_sdk::signals::{SignalClient, SignalReceiveOptions, SignalSendOptions};
use durable_nats_sdk::wire::{Value, VERSION};
use durable_nats_sdk::worker::{process_task, Registry};
use futures::Stream;
use serde::Serialize;
use serde_json::{json, Value as JsonValue};

const ORIGIN: &str = "orders";
const SENTINEL: &str = "PROTECTED-SENTINEL-7f3a9c";

fn protection_with_only_k2() -> PayloadProtection {
    let keys = BTreeMap::from([(
        KeyAlias::parse("k2").expect("alias"),
        KeyEntry::new([3_u8; 32], [4_u8; 32], false).expect("key"),
    )]);
    PayloadProtection::single(
        ORIGIN,
        OriginProtection::new(KeyAlias::parse("k2").expect("alias"), keys)
            .expect("origin protection"),
    )
}

fn protection_with_only_k1() -> PayloadProtection {
    let keys = BTreeMap::from([(
        KeyAlias::parse("k1").expect("alias"),
        KeyEntry::new([1_u8; 32], [2_u8; 32], false).expect("key"),
    )]);
    PayloadProtection::single(
        ORIGIN,
        OriginProtection::new(KeyAlias::parse("k1").expect("alias"), keys)
            .expect("origin protection"),
    )
}

fn protection() -> PayloadProtection {
    let keys = BTreeMap::from([
        (
            KeyAlias::parse("k1").expect("alias"),
            KeyEntry::new([1_u8; 32], [2_u8; 32], true).expect("old key"),
        ),
        (
            KeyAlias::parse("k2").expect("alias"),
            KeyEntry::new([3_u8; 32], [4_u8; 32], false).expect("current key"),
        ),
    ]);
    PayloadProtection::single(
        ORIGIN,
        OriginProtection::new(KeyAlias::parse("k2").expect("current"), keys)
            .expect("origin protection"),
    )
}

fn client() -> Client {
    Client::local_with_config(
        ClientConfig::new("local://", "http://local")
            .group(ORIGIN)
            .payload_protection(protection()),
    )
}

fn protected_codec() -> ProtectedCodec {
    ProtectedCodec::new(ORIGIN, &protection()).expect("codec")
}

fn sentinel_forms() -> Vec<String> {
    let raw = SENTINEL.as_bytes();
    vec![
        SENTINEL.to_owned(),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw),
        BASE64_STANDARD.encode(raw),
    ]
}

fn assert_no_sentinel<T: Serialize>(value: &T) {
    let rendered = serde_json::to_string(value).expect("json");
    for form in sentinel_forms() {
        assert!(
            !rendered.contains(&form),
            "clear sentinel form in {rendered}"
        );
    }
}

fn assert_protected_alias(value: &Value) {
    assert_eq!(
        value
            .headers
            .as_ref()
            .and_then(|headers| headers.get("durable-nats:key-alias")),
        Some(&"k2".to_owned())
    );
}

fn decode_clear(value: &Value, promise_id: &str, field: Field, rejected: bool) -> JsonValue {
    let codec = protected_codec();
    let outcome = match field {
        Field::Value => Some(if rejected {
            durable_nats_sdk::protection::Outcome::Rejected
        } else {
            durable_nats_sdk::protection::Outcome::Resolved
        }),
        _ => None,
    };
    codec
        .decode_wire(value, promise_id, field, outcome, None)
        .expect("protected decode")
}

#[tokio::test]
async fn client_param_and_result_are_protected() -> anyhow::Result<()> {
    let client = client();
    let promises = client.promises();
    let param = json!({"func": "workflow", "args": [SENTINEL], "kwargs": {}});
    let (_, handle) = promises
        .create(
            CreateOptions::new("run", i64::MAX)
                .param(codec::encode(&param)?)
                .tag("workflow:fn", "workflow"),
        )
        .await?;

    let stored = promises.get("run").await?;
    assert_protected_alias(&stored.param);
    assert_no_sentinel(&stored.param);
    assert_eq!(
        decode_clear(&stored.param, "run", Field::Param, false),
        param
    );

    let result = json!({"secret": SENTINEL, "nested": [SENTINEL], "empty": "", "none": null});
    promises.resolve("run", codec::encode(&result)?).await?;
    let stored = promises.get("run").await?;
    assert_protected_alias(&stored.value);
    assert_no_sentinel(&stored.value);
    assert_eq!(
        decode_clear(&stored.value, "run", Field::Value, false),
        result
    );

    let returned = handle.await_result().await?;
    let decoded: JsonValue = codec::decode(&returned)?.expect("returned value");
    assert_eq!(decoded, result);
    Ok(())
}

#[tokio::test]
async fn rejected_result_is_an_encrypted_structured_failure() -> anyhow::Result<()> {
    let client = client();
    let promises = client.promises();
    promises
        .create(CreateOptions::new("fail", i64::MAX))
        .await?;
    let failure = json!({"name": "PaymentDeclined", "message": SENTINEL});
    promises.reject("fail", codec::encode(&failure)?).await?;

    let stored = promises.get("fail").await?;
    assert_protected_alias(&stored.value);
    assert_no_sentinel(&stored.value);
    assert_eq!(
        stored
            .value
            .headers
            .as_ref()
            .and_then(|headers| headers.get("workflow:error")),
        Some(&"application".to_owned())
    );
    assert_eq!(
        decode_clear(&stored.value, "fail", Field::Value, true),
        failure
    );
    Ok(())
}

#[tokio::test]
async fn protected_payload_limit_rejection_stays_typed() -> anyhow::Result<()> {
    let codec = PayloadCodec::Protected(protected_codec());
    let error = ClientError::PayloadTooLarge {
        operation: "task.fulfill".to_owned(),
        observed: Some(99_999),
        limit: 32_768,
        kind: durable_nats_sdk::error::PayloadLimitKind::Transport,
        status: 400,
    };
    let compact = error.payload_too_large_failure_value().expect("compact");
    let sealed = codec.prepare_settlement("run", "rejected", &compact)?;
    assert_no_sentinel(&sealed);
    let decoded = codec.decode_rejection_error(&sealed, "run")?;
    assert!(matches!(
        decoded,
        ClientError::PayloadTooLarge {
            observed: Some(99_999),
            limit: 32_768,
            ..
        }
    ));
    Ok(())
}

#[tokio::test]
async fn worker_and_child_values_are_protected_and_replay_decodes() -> anyhow::Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let client = Client::with_network(
        ClientConfig::new("local://", "http://local")
            .group(ORIGIN)
            .payload_protection(protection()),
        network.clone(),
    );
    let mut registry = Registry::new();
    registry.register("child", |_ctx, args| async move {
        let value: JsonValue = codec::decode(&args[0])?.expect("child arg");
        codec::encode(&json!({"echo": value}))
    });
    registry.register("workflow", |ctx, args| async move {
        let value: JsonValue = codec::decode(&args[0])?.expect("workflow arg");
        let child = ctx.step("child", vec![codec::encode(&value)?]).await?;
        let child_value: JsonValue = codec::decode(&child)?.expect("child value");
        codec::encode(&json!({
            "child": child_value,
            "empty": "",
            "none": JsonValue::Null,
        }))
    });

    let input = json!({"secret": SENTINEL});
    let handle = client.workflows().start("run", "workflow", &input).await?;
    let transport = Arc::new(Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(protected_codec()),
    ));
    let registry = Arc::new(registry);
    process_task(
        registry.clone(),
        transport.clone(),
        "run",
        0,
        "worker-pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await?;
    let result = tokio::time::timeout(Duration::from_secs(30), handle.await_result())
        .await
        .expect("worker result")?;
    let expected = json!({
        "child": {"echo": input},
        "empty": "",
        "none": JsonValue::Null,
    });
    let decoded: JsonValue = codec::decode(&result)?.expect("result");
    assert_eq!(decoded, expected);

    let root = client.promises().get("run").await?;
    let child = client.promises().get("run/0").await?;
    for value in [&root.param, &root.value, &child.param, &child.value] {
        assert_protected_alias(value);
        assert_no_sentinel(value);
    }
    assert!(child
        .tags
        .get("workflow:args")
        .expect("args fingerprint")
        .starts_with("v1.k2."));
    assert_eq!(decode_clear(&root.param, "run", Field::Param, false), input);
    assert_eq!(
        decode_clear(&root.value, "run", Field::Value, false),
        expected
    );

    let report = durable_nats_sdk::replay::replay(transport, &registry, "run").await?;
    match &report.outcome {
        ReplayOutcome::Completed {
            value,
            matches_stored,
        } => {
            assert_eq!(*matches_stored, Some(true));
            let replayed: JsonValue = codec::decode(value)?.expect("replay value");
            assert_eq!(replayed, expected);
        }
        other => panic!("unexpected replay outcome {other:?}"),
    }

    Ok(())
}

#[tokio::test]
async fn protected_tags_reject_application_metadata() -> anyhow::Result<()> {
    let client = client();
    let error = match client
        .promises()
        .create(CreateOptions::new("tagged", i64::MAX).tag("application", "secret"))
        .await
    {
        Ok(_) => panic!("application tag must be refused"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        ClientError::UnsupportedEnvelope { reason, .. } if reason == "forbidden_clear_metadata"
    ));

    let error = match client
        .promises()
        .create(CreateOptions::new("digest", i64::MAX).tag("workflow:args", "0".repeat(64)))
        .await
    {
        Ok(_) => panic!("unkeyed digest must be refused"),
        Err(error) => error,
    };
    assert!(matches!(
        error,
        ClientError::UnsupportedEnvelope { reason, .. } if reason == "invalid_fingerprint"
    ));
    Ok(())
}

#[tokio::test]
async fn schedule_creation_is_refused_before_a_write() -> anyhow::Result<()> {
    let client = client();
    let before = client.promises().get("schedule-run").await;
    assert!(matches!(
        before,
        Err(ClientError::ServerError { code: 404, .. })
    ));
    let error = client
        .schedules()
        .create(durable_nats_sdk::schedules::ScheduleCreateOptions::new(
            "schedule",
            "* * * * *",
            "schedule-run",
            i64::MAX,
        ))
        .await
        .expect_err("schedule refusal");
    assert!(matches!(
        error,
        ClientError::UnsupportedEnvelope { reason, .. } if reason == "schedule_binding_unsupported"
    ));
    Ok(())
}

#[tokio::test]
async fn rotation_keeps_old_values_readable_without_rewriting() -> anyhow::Result<()> {
    let old = ProtectedCodec::new(
        ORIGIN,
        &PayloadProtection::single(
            ORIGIN,
            OriginProtection::new(
                KeyAlias::parse("k1").expect("alias"),
                BTreeMap::from([(
                    KeyAlias::parse("k1").expect("alias"),
                    KeyEntry::new([1_u8; 32], [2_u8; 32], false).expect("key"),
                )]),
            )
            .expect("old protection"),
        ),
    )?;
    let old_value = old.seal_logical(
        &json!({"secret": SENTINEL}),
        "old",
        Field::Value,
        None,
        None,
        None,
    )?;
    let old_wire = serde_json::to_value(&old_value)?;

    let rotated = protected_codec();
    assert_eq!(
        rotated.decode_wire(&old_value, "old", Field::Value, None, None)?,
        json!({"secret": SENTINEL})
    );
    assert_eq!(serde_json::to_value(&old_value)?, old_wire);

    let missing = ProtectedCodec::new(
        ORIGIN,
        &PayloadProtection::single(
            ORIGIN,
            OriginProtection::new(
                KeyAlias::parse("k2").expect("alias"),
                BTreeMap::from([(
                    KeyAlias::parse("k2").expect("alias"),
                    KeyEntry::new([3_u8; 32], [4_u8; 32], false).expect("key"),
                )]),
            )
            .expect("new protection"),
        ),
    )?;
    let error = missing
        .decode_wire(&old_value, "old", Field::Value, None, None)
        .expect_err("missing old key");
    assert!(matches!(error, ClientError::KeyNotFound { .. }));
    Ok(())
}

// ─── Signals ─────────────────────────────────────────────────────────────────

struct ScriptedNetwork {
    requests: Mutex<Vec<JsonValue>>,
    replies: Mutex<VecDeque<JsonValue>>,
}

impl ScriptedNetwork {
    fn new(replies: Vec<JsonValue>) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            replies: Mutex::new(replies.into()),
        }
    }

    fn requests(&self) -> Vec<JsonValue> {
        self.requests.lock().expect("requests").clone()
    }
}

#[async_trait]
impl Network for ScriptedNetwork {
    async fn send(&self, request_json: String) -> Result<String> {
        let request: JsonValue = serde_json::from_str(&request_json)?;
        self.requests
            .lock()
            .expect("requests")
            .push(request.clone());
        let mut reply = self
            .replies
            .lock()
            .expect("replies")
            .pop_front()
            .expect("scripted reply");
        reply["kind"] = request["kind"].clone();
        reply["head"]["corrId"] = request["head"]["corrId"].clone();
        Ok(reply.to_string())
    }

    async fn subscribe(
        &self,
        _subject: &str,
    ) -> Result<Pin<Box<dyn Stream<Item = Vec<u8>> + Send>>> {
        Err(ClientError::ConnectionError("no subscribe".to_owned()))
    }

    fn new_inbox(&self) -> String {
        "_INBOX.test".to_owned()
    }
}

fn signal_reply(data: JsonValue) -> JsonValue {
    json!({
        "kind": "signal",
        "head": {"corrId": "@echo", "status": 200, "version": VERSION},
        "data": data,
    })
}

fn receipt() -> JsonValue {
    json!({
        "inbox": "inbox",
        "signal": "approval",
        "messageId": "message",
        "sequence": 1,
        "state": "accepted",
        "payloadHash": "hash",
        "acceptedAt": 123,
        "deliveryCount": 0,
        "generation": 1,
    })
}

fn delivery(payload: JsonValue) -> JsonValue {
    json!({
        "inbox": "inbox",
        "signal": "approval",
        "messageId": "message",
        "sequence": 1,
        "state": "delivered",
        "payloadHash": "hash",
        "acceptedAt": 123,
        "deliveredAt": 124,
        "deliveryCount": 1,
        "generation": 1,
        "payload": payload,
    })
}

fn signal_client(network: Arc<ScriptedNetwork>, codec: ProtectedCodec) -> SignalClient {
    let codec = PayloadCodec::Protected(codec);
    let transport = Arc::new(Transport::with_codec(network, ORIGIN, codec));
    SignalClient::new(transport)
}

#[tokio::test]
async fn signal_send_uses_synthetic_nonces_and_hides_the_payload() -> anyhow::Result<()> {
    let network = Arc::new(ScriptedNetwork::new(vec![
        signal_reply(json!({"receipt": receipt(), "duplicate": false, "activeGeneration": 1})),
        signal_reply(json!({"receipt": receipt(), "duplicate": true, "activeGeneration": 1})),
        signal_reply(json!({"receipt": receipt(), "duplicate": false, "activeGeneration": 1})),
    ]));
    let codec = protected_codec();
    let signals = signal_client(network.clone(), codec.clone());

    let first = signals
        .send(
            SignalSendOptions::new("inbox", "approval", "message")
                .payload_json(json!({"token": SENTINEL})),
        )
        .await?;
    assert!(!first.duplicate);
    let second = signals
        .send(
            SignalSendOptions::new("inbox", "approval", "message")
                .payload_json(json!({"token": SENTINEL})),
        )
        .await?;
    assert!(second.duplicate);
    signals
        .send(
            SignalSendOptions::new("inbox", "approval", "other-message")
                .payload_json(json!({"token": SENTINEL})),
        )
        .await?;

    let requests = network.requests();
    let payloads: Vec<Value> = requests
        .iter()
        .map(|request| serde_json::from_value(request["data"]["payload"].clone()).expect("payload"))
        .collect();
    for payload in &payloads {
        assert_no_sentinel(payload);
        assert_protected_alias(payload);
    }
    assert_eq!(
        serde_json::to_value(&payloads[0])?,
        serde_json::to_value(&payloads[1])?
    );
    assert_ne!(
        serde_json::to_value(&payloads[0])?,
        serde_json::to_value(&payloads[2])?
    );

    let identity = SignalIdentity::new("inbox", "approval", "message");
    assert_eq!(
        codec.decode_wire(
            &payloads[0],
            &identity.error_id(),
            Field::Signal,
            None,
            Some(&identity)
        )?,
        json!({"token": SENTINEL})
    );
    Ok(())
}

#[tokio::test]
async fn signal_receive_decodes_and_enforces_the_binding() -> anyhow::Result<()> {
    let codec = protected_codec();
    let identity = SignalIdentity::new("inbox", "approval", "message");
    let sealed = codec.seal_logical(
        &json!({"token": SENTINEL}),
        &identity.error_id(),
        Field::Signal,
        None,
        Some(&identity),
        None,
    )?;
    let network = Arc::new(ScriptedNetwork::new(vec![signal_reply(json!({
        "message": delivery(serde_json::to_value(&sealed)?),
        "waiting": false,
        "activeGeneration": 1,
    }))]));
    let signals = signal_client(network, codec.clone());
    let received = signals
        .receive(
            SignalReceiveOptions::new("inbox", "approval")
                .generation(1)
                .cursor(0),
        )
        .await?;
    let message = received.message.expect("message");
    let decoded: JsonValue = codec::decode(&message.payload)?.expect("payload");
    assert_eq!(decoded, json!({"token": SENTINEL}));

    let other_identity = SignalIdentity::new("inbox", "approval", "other");
    let sealed_other = codec.seal_logical(
        &json!({"token": SENTINEL}),
        &other_identity.error_id(),
        Field::Signal,
        None,
        Some(&other_identity),
        None,
    )?;
    let network = Arc::new(ScriptedNetwork::new(vec![signal_reply(json!({
        "message": delivery(serde_json::to_value(&sealed_other)?),
        "waiting": false,
        "activeGeneration": 1,
    }))]));
    let signals = signal_client(network, codec);
    let error = signals
        .receive(
            SignalReceiveOptions::new("inbox", "approval")
                .generation(1)
                .cursor(0),
        )
        .await
        .expect_err("binding must be enforced");
    assert!(matches!(error, ClientError::AuthenticationFailed { .. }));
    Ok(())
}

#[tokio::test]
async fn signal_send_refuses_a_prebuilt_value_in_a_protected_origin() -> anyhow::Result<()> {
    let network = Arc::new(ScriptedNetwork::new(Vec::new()));
    let signals = signal_client(network, protected_codec());
    let error = signals
        .send(SignalSendOptions::new("inbox", "approval", "message").payload(Value::default()))
        .await
        .expect_err("prebuilt value must be refused");
    assert!(matches!(
        error,
        ClientError::UnsupportedEnvelope { reason, .. } if reason == "invalid_value"
    ));
    Ok(())
}

#[tokio::test]
async fn missing_and_wrong_keys_park_without_running_or_retrying() -> anyhow::Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let old_codec = ProtectedCodec::new(ORIGIN, &protection_with_only_k1())?;
    let old_transport = Arc::new(Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(old_codec.clone()),
    ));
    let old_promises = durable_nats_sdk::promises::PromiseClient::new(old_transport);
    let param = old_codec.seal_logical(
        &json!({"secret": SENTINEL}),
        "run",
        Field::Param,
        None,
        None,
        None,
    )?;
    old_promises
        .create(
            CreateOptions::new("run", i64::MAX)
                .param(param)
                .tag("workflow:target", "nats://workers.orders")
                .tag("workflow:fn", "workflow"),
        )
        .await?;

    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("workflow", move |_ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(Value::default())
        }
    });
    let new_codec = ProtectedCodec::new(ORIGIN, &protection_with_only_k2())?;
    let transport = Arc::new(Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(new_codec),
    ));
    process_task(
        Arc::new(registry),
        transport.clone(),
        "run",
        0,
        "worker-pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await?;

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);
    let stored = old_promises.get("run").await?;
    assert!(stored.is_pending());
    assert_eq!(
        transport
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
async fn child_decode_failure_parks_the_parent() -> anyhow::Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let codec = protected_codec();
    let transport = Arc::new(Transport::with_codec(
        network.clone(),
        ORIGIN,
        PayloadCodec::Protected(codec.clone()),
    ));
    let promises = durable_nats_sdk::promises::PromiseClient::new(transport.clone());
    let root_param = codec.seal_logical(
        &json!({"secret": SENTINEL}),
        "run",
        Field::Param,
        None,
        None,
        None,
    )?;
    promises
        .create(
            CreateOptions::new("run", i64::MAX)
                .param(root_param)
                .tag("workflow:target", "nats://workers.orders")
                .tag("workflow:fn", "workflow"),
        )
        .await?;

    let old_codec = ProtectedCodec::new(ORIGIN, &protection_with_only_k1())?;
    let old_value = old_codec.seal_logical(
        &json!({"secret": SENTINEL}),
        "run/0",
        Field::Value,
        None,
        None,
        None,
    )?;
    let fingerprint = codec.fingerprint(&json!([]), None)?;
    let child_param = codec.seal_logical(&json!([]), "run/0", Field::Param, None, None, None)?;
    promises
        .create(
            CreateOptions::new("run/0", i64::MAX)
                .param(child_param)
                .tag("workflow:fn", "child")
                .tag("workflow:parent", "run")
                .tag("workflow:args", fingerprint),
        )
        .await?;
    promises.resolve("run/0", old_value).await?;

    let new_codec = ProtectedCodec::new(ORIGIN, &protection_with_only_k2())?;
    let new_transport = Arc::new(Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(new_codec),
    ));
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let handler_calls = calls.clone();
    let mut registry = Registry::new();
    registry.register("workflow", move |ctx, _args| {
        let calls = handler_calls.clone();
        async move {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            ctx.step("child", Vec::new()).await?;
            Ok(Value::default())
        }
    });
    registry.register("child", |_ctx, _args| async move { Ok(Value::default()) });
    let registry = Arc::new(registry);
    process_task(
        registry.clone(),
        new_transport.clone(),
        "run",
        0,
        "worker-pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await?;

    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(registry.retry_attempt("run"), 0);
    let stored = promises.get("run").await?;
    assert!(stored.is_pending());
    assert_eq!(
        new_transport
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
async fn recorded_and_version_markers_are_protected() -> anyhow::Result<()> {
    let network = Arc::new(LocalNetwork::new());
    let mut registry = Registry::new();
    registry.register("workflow", |ctx, _args| async move {
        let _now = ctx.now().await?;
        let _random = ctx.random().await?;
        let _uuid = ctx.uuid().await?;
        let version = ctx.version("change", 1).await?;
        codec::encode(&json!({"version": version}))
    });
    let transport = Arc::new(Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(protected_codec()),
    ));
    let promises = durable_nats_sdk::promises::PromiseClient::new(transport.clone());
    let param = protected_codec().seal_logical(
        &json!({"secret": SENTINEL}),
        "run",
        Field::Param,
        None,
        None,
        None,
    )?;
    promises
        .create(
            CreateOptions::new("run", i64::MAX)
                .param(param)
                .tag("workflow:target", "nats://workers.orders")
                .tag("workflow:fn", "workflow"),
        )
        .await?;
    process_task(
        Arc::new(registry),
        transport,
        "run",
        0,
        "worker-pid",
        30_000,
        Arc::new(DependencyMap::new()),
    )
    .await?;

    for id in ["run/0", "run/1", "run/2"] {
        let marker = promises.get(id).await?;
        assert_protected_alias(&marker.value);
        assert_no_sentinel(&marker.value);
    }
    let version_marker = promises.get("run/version/change").await?;
    assert_protected_alias(&version_marker.param);
    assert_protected_alias(&version_marker.value);
    assert_no_sentinel(&version_marker.param);
    assert_no_sentinel(&version_marker.value);
    let root = promises.get("run").await?;
    assert_eq!(
        decode_clear(&root.value, "run", Field::Value, false),
        json!({"version": 1})
    );
    Ok(())
}

#[tokio::test]
async fn protected_journal_validates_every_entry_before_caching_a_batch() {
    use durable_nats_sdk::durable::{DurableEngine, EffectsCache};
    use durable_nats_sdk::promises::PromiseClient;
    let network = Arc::new(LocalNetwork::new());
    let client = PromiseClient::new(Arc::new(Transport::new(network.clone(), ORIGIN)));
    client
        .create(CreateOptions::new("run/0", i64::MAX))
        .await
        .unwrap();
    client
        .create(CreateOptions::new("run/1", i64::MAX).tag("unapproved", "value"))
        .await
        .unwrap();
    let engine = DurableEngine::new(Arc::new(Transport::with_codec(
        network,
        ORIGIN,
        PayloadCodec::Protected(protected_codec()),
    )));
    let cache = EffectsCache::new();
    assert!(engine.load_cache("run", &cache).await.is_err());
    assert!(cache.get("run/0").await.is_none());
}
