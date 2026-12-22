use std::time::Duration;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::server::publish_timeouts;
use durable_nats::store::OriginState;
use durable_nats::stream::{
    ensure_stream, promise_timeout_subject, schedule_timeout_subject, task_timeout_subject,
    STREAM_NAME,
};
use futures::StreamExt;
use serde_json::{json, value::RawValue, Value};
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

#[test]
fn timer_subjects_bound_and_distinguish_the_full_identifiers() {
    let origin = "o".repeat(4096);
    let alternate_origin = format!("{}z", "o".repeat(4095));
    let id = "p".repeat(16 * 1024);
    let alternate_id = format!("{}z", "p".repeat(16 * 1024 - 1));
    let constructors: [fn(&str, &str) -> String; 3] = [
        promise_timeout_subject,
        task_timeout_subject,
        schedule_timeout_subject,
    ];
    let mut kinds = std::collections::HashSet::new();
    for subject in constructors {
        let identity = subject(&origin, &id);
        assert!(identity.len() < 256);
        assert_ne!(identity, subject(&alternate_origin, &id));
        assert_ne!(identity, subject(&origin, &alternate_id));
        assert_ne!(subject("ab", "c"), subject("a", "bc"));
        kinds.insert(identity);
    }
    assert_eq!(kinds.len(), 3);
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn a_large_legal_promise_id_still_arms_and_delivers_its_timer() -> anyhow::Result<()> {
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
    let js = async_nats::jetstream::new(nc);
    ensure_stream(&js, 1).await?;
    let stream = js.get_stream(STREAM_NAME).await?;
    let consumer = stream
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            filter_subject: "workflow.requests.>".to_owned(),
            ..Default::default()
        })
        .await?;
    let mut delivered = consumer.messages().await?;

    let id = "p".repeat(16 * 1024);
    let now = chrono::Utc::now().timestamp_millis();
    let mut state = OriginState::new("bounded-timer-origin");
    let request = RawRequest {
        kind: "promise.create".to_owned(),
        head: RequestHead {
            corr_id: "large-legal-promise".to_owned(),
            version: VERSION.to_owned(),
            origin: state.origin.clone(),
            debug_time: None,
        },
        data: RawValue::from_string(json!({"id": id, "timeoutAt": now + 1_500}).to_string())?,
    };
    let response = dispatch(&mut state, &request, None, None, now, false).unwrap();
    let response: Value = serde_json::from_slice(&response)?;
    assert_eq!(response["head"]["status"], 200);
    assert!(serde_json::to_vec(&state)?.len() < 256 * 1024);

    let published = tokio::time::timeout(
        Duration::from_secs(5),
        publish_timeouts(&js, &state.timeouts),
    )
    .await;
    let published = published
        .map_err(|e| e.to_string())
        .and_then(|result| result.map_err(|e| e.to_string()));
    if let Err(error) = published {
        let logs = String::from_utf8(container.stderr_to_vec().await?)?;
        panic!("accepted promise timer was not armed: {error}; broker: {logs}");
    }
    let message = tokio::time::timeout(Duration::from_secs(5), delivered.next())
        .await?
        .expect("consumer closed")?;
    let timeout: Value = serde_json::from_slice(&message.payload)?;
    assert_eq!(timeout["kind"], "promise.timeout");
    assert_eq!(timeout["data"]["id"], id);
    assert_eq!(timeout["head"]["workflow:origin"], state.origin);
    Ok(())
}
