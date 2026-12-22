//! Uses Docker by default. Set `DURABLE_LISTENER_NATS_URL` to an owned
//! literal-loopback broker to run the listener publication cases without
//! Docker.

use std::time::Duration;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{OutgoingMessage, RawRequest, RequestHead, VERSION};
use durable_nats::server::publish_messages;
use durable_nats::store::OriginState;
use futures::StreamExt;
use serde_json::{json, value::RawValue, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

fn call(state: &mut OriginState, kind: &str, data: Value) {
    let request = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "listener-delivery".to_owned(),
            version: VERSION.to_owned(),
            origin: state.origin.clone(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    let response = dispatch(state, &request, None, None, 1_000, false).unwrap();
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
}

async fn broker() -> anyhow::Result<(
    Option<testcontainers::ContainerAsync<GenericImage>>,
    async_nats::Client,
)> {
    if let Ok(address) = std::env::var("DURABLE_LISTENER_NATS_URL") {
        anyhow::ensure!(
            address.starts_with("nats://127.0.0.1:") || address.starts_with("nats://[::1]:"),
            "listener delivery regression requires a literal-loopback broker"
        );
        return Ok((None, {
            let __nats_address = address;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?));
    }
    let container = start_tied(|| {
        GenericImage::new("nats", "2.14.6")
            .with_exposed_port(4222.tcp())
            .with_wait_for(WaitFor::message_on_stderr("Server is ready"))
            .with_cmd(["-js"])
    })
    .await?;
    let port = published_port(&container, 4222).await;
    let nc = {
        let __nats_address = format!("nats://127.0.0.1:{port}");
        trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
        async_nats::connect(__nats_address).await
    }?;
    Ok((Some(container), nc))
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn settled_promises_deliver_to_bare_and_prefixed_nats_listener_addresses(
) -> anyhow::Result<()> {
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc.clone());
    for (id, address, subject) in [
        ("bare", "_INBOX.Listener.Bare", "_INBOX.Listener.Bare"),
        ("uri", "nats://_INBOX.Listener.Uri", "_INBOX.Listener.Uri"),
        ("unicode-uri", "nats://workers.💧", "workers.💧"),
    ] {
        let mut listener = nc.subscribe(subject).await?;
        nc.flush().await?;
        let mut state = OriginState::new("listener-owner");
        call(
            &mut state,
            "promise.create",
            json!({"id": id, "timeoutAt": 10_000, "tags": {"workflow:external": "true"}}),
        );
        call(
            &mut state,
            "promise.register_listener",
            json!({"awaited": id, "address": address}),
        );
        call(
            &mut state,
            "promise.settle",
            json!({"id": id, "state": "resolved"}),
        );

        publish_messages(&nc, &js, &state.messages).await?;

        let message = tokio::time::timeout(Duration::from_secs(2), listener.next())
            .await
            .expect("accepted NATS listener must receive its settled promise")
            .expect("listener closed");
        let value: Value = serde_json::from_slice(&message.payload)?;
        assert_eq!(value["kind"], "unblock");
        assert_eq!(value["data"]["promise"]["id"], id);
        assert_eq!(value["data"]["promise"]["state"], "resolved");
    }
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn undeliverable_addresses_cannot_acknowledge_an_outbox_entry() -> anyhow::Result<()> {
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc.clone());
    for address in [
        "",
        "nats://",
        "nats:///missing-host",
        "_INBOX.*",
        "_INBOX..bad",
        "unsupported://destination",
    ] {
        let message = OutgoingMessage {
            key: "unblock".into(),
            address: address.into(),
            headers: None,
            message: RawValue::from_string("{}".to_owned())?,
            confirm: false,
            lease: None,
        };
        assert!(
            publish_messages(&nc, &js, &[message]).await.is_err(),
            "an undelivered entry must remain retryable"
        );
    }
    Ok(())
}
