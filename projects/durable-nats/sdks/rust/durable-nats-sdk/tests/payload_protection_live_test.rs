#![cfg(feature = "payload-protection")]

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD as BASE64_STANDARD, Engine as _};
use durable_nats_sdk::client::{Client, ClientConfig};
use durable_nats_sdk::codec;
use durable_nats_sdk::network::{NatsNetwork, Network};
use durable_nats_sdk::promises::CreateOptions;
use durable_nats_sdk::protection::{KeyAlias, KeyEntry, OriginProtection, PayloadProtection};
use durable_nats_sdk::signals::{SignalBindOptions, SignalReceiveOptions, SignalSendOptions};
use durable_nats_sdk::wire::VERSION;
use serde_json::{json, Value as JsonValue};

mod support;

use support::live_harness::{HarnessOptions, LiveHarness};

fn unique(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    format!("{prefix}-{nanos}")
}

fn protection(origin: &str) -> PayloadProtection {
    let keys = BTreeMap::from([(
        KeyAlias::parse("live").expect("alias"),
        KeyEntry::new(
            (0_u8..32).collect::<Vec<_>>(),
            (32_u8..64).collect::<Vec<_>>(),
            false,
        )
        .expect("key"),
    )]);
    PayloadProtection::single(
        origin,
        OriginProtection::new(KeyAlias::parse("live").expect("alias"), keys)
            .expect("origin protection"),
    )
}

fn client_config(nats_url: &str, http_url: &str, group: &str) -> ClientConfig {
    ClientConfig::new(nats_url, http_url)
        .group(group)
        .pid(format!("{group}-pid"))
        .payload_protection(protection(group))
}

async fn debug_snapshot(nats_url: &str, group: &str) -> anyhow::Result<String> {
    let network = NatsNetwork::connect(nats_url, group).await?;
    let request = json!({
        "kind": "debug.snap",
        "head": {
            "corrId": "debug-snap",
            "version": VERSION,
            "workflow:origin": group,
        },
        "data": {},
    });
    let response = network.send(request.to_string()).await?;
    let response: JsonValue = serde_json::from_str(&response)?;
    assert_eq!(response["head"]["status"], 200, "{response}");
    Ok(response["data"].to_string())
}

fn assert_no_sentinel(rendered: &str, sentinel: &str) {
    let bytes = sentinel.as_bytes();
    for form in [
        sentinel.to_owned(),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes),
        BASE64_STANDARD.encode(bytes),
    ] {
        assert!(!rendered.contains(&form), "clear sentinel in {rendered}");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn protected_promise_round_trip_and_snapshot_redaction() -> anyhow::Result<()> {
    let options = HarnessOptions {
        extra_args: vec!["--debug".to_owned()],
        ..HarnessOptions::from_env()
    };
    let Some(live) = LiveHarness::start_or_skip(options).await else {
        return Ok(());
    };
    let group = unique("payload-protection-live");
    let promise_id = unique("protected");
    let sentinel = unique("LIVE-SENTINEL");
    let client = Client::connect(client_config(live.nats_url(), &live.http_url(), &group)).await?;

    let param = json!({"secret": sentinel, "nested": [sentinel]});
    let (_, handle) = client
        .promises()
        .create(CreateOptions::new(&promise_id, i64::MAX).param(codec::encode(&param)?))
        .await?;
    client
        .promises()
        .resolve(&promise_id, codec::encode(&param)?)
        .await?;
    let result = handle.await_result().await?;
    let decoded: JsonValue = codec::decode(&result)?.expect("result");
    assert_eq!(decoded, param);

    let snapshot = debug_snapshot(live.nats_url(), &group).await?;
    assert_no_sentinel(&snapshot, &sentinel);
    live.close().await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires Docker and a pre-built durable-nats binary"]
async fn protected_signal_send_retry_receive_and_snapshot() -> anyhow::Result<()> {
    let options = HarnessOptions {
        extra_args: vec!["--debug".to_owned()],
        ..HarnessOptions::from_env()
    };
    let Some(live) = LiveHarness::start_or_skip(options).await else {
        return Ok(());
    };
    let group = unique("payload-protection-signal");
    let inbox = unique("inbox");
    let sentinel = unique("LIVE-SIGNAL-SENTINEL");
    let client = Client::connect(client_config(live.nats_url(), &live.http_url(), &group)).await?;
    let signals = client.signals();

    let payload = json!({"secret": sentinel});
    let first = signals
        .send(SignalSendOptions::new(&inbox, "approval", "m-1").payload_json(payload.clone()))
        .await?;
    assert!(!first.duplicate);
    let retry = signals
        .send(SignalSendOptions::new(&inbox, "approval", "m-1").payload_json(payload.clone()))
        .await?;
    assert!(retry.duplicate);

    signals
        .bind(SignalBindOptions::new(&inbox, 1, unique("task")))
        .await?;
    let received = signals
        .receive(
            SignalReceiveOptions::new(&inbox, "approval")
                .generation(1)
                .cursor(0),
        )
        .await?;
    let message = received.message.expect("message");
    let decoded: JsonValue = codec::decode(&message.payload)?.expect("payload");
    assert_eq!(decoded, payload);

    let snapshot = debug_snapshot(live.nats_url(), &group).await?;
    assert_no_sentinel(&snapshot, &sentinel);
    live.close().await?;
    Ok(())
}
