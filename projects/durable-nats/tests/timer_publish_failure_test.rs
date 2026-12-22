//! Uses Docker by default. Set `DURABLE_TIMER_PUBLISH_NATS_URL` to an owned
//! literal-loopback broker to run the live publication cases without Docker.

use std::time::Duration;

use durable_nats::protocol::OutgoingTimeout;
use durable_nats::server::publish_timeouts;
use durable_nats::stream::{ensure_stream, publish_subject, STREAM_NAME};
use futures::StreamExt;
use testcontainers::{
    core::{IntoContainerPort, WaitFor},
    GenericImage, ImageExt,
};
use trogon_nats::test_support::{published_port, start_tied};

async fn broker() -> anyhow::Result<(
    Option<testcontainers::ContainerAsync<GenericImage>>,
    async_nats::Client,
)> {
    if let Ok(address) = std::env::var("DURABLE_TIMER_PUBLISH_NATS_URL") {
        anyhow::ensure!(
            address.starts_with("nats://127.0.0.1:") || address.starts_with("nats://[::1]:"),
            "timer publication regression requires a literal-loopback broker"
        );
        return Ok((None, {
            let __nats_address = address;
            trogon_nats::test_support::wait_until_nats_ready(&__nats_address).await;
            async_nats::connect(__nats_address).await
        }?));
    }
    broker_version("2.14.6").await
}

async fn broker_version(
    version: &str,
) -> anyhow::Result<(
    Option<testcontainers::ContainerAsync<GenericImage>>,
    async_nats::Client,
)> {
    let container = start_tied(|| {
        GenericImage::new("nats", version)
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
async fn bootstrap_upgrades_existing_stream_without_erasing_its_configuration() -> anyhow::Result<()>
{
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc);
    js.create_stream(async_nats::jetstream::stream::Config {
        name: STREAM_NAME.into(),
        subjects: vec!["workflow.requests.*".into(), "workflow.timeouts.>".into()],
        subject_transform: Some(async_nats::jetstream::stream::SubjectTransform {
            source: "workflow.requests.*".into(),
            destination: "workflow.requests.{{partition(1,1)}}".into(),
        }),
        description: Some("retained deployment configuration".into()),
        max_messages: 321,
        ..Default::default()
    })
    .await?;

    ensure_stream(&js, 1).await?;
    ensure_stream(&js, 1).await?;

    let response: serde_json::Value = js
        .request(format!("STREAM.INFO.{STREAM_NAME}"), &())
        .await?;
    assert_eq!(response["config"]["allow_msg_schedules"], true);
    assert_eq!(response["config"]["max_msgs"], 321);
    assert_eq!(
        response["config"]["description"],
        "retained deployment configuration"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn bootstrap_refuses_a_broker_without_scheduling_support() -> anyhow::Result<()> {
    let (_container, nc) = broker_version("2.10").await?;
    let js = async_nats::jetstream::new(nc);

    let result = ensure_stream(&js, 1).await;

    assert!(
        result.is_err(),
        "a broker that ignores scheduling must not appear ready"
    );
    Ok(())
}

fn purge(subject: &str) -> OutgoingTimeout {
    OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        op: "purge".into(),
        subject: subject.into(),
        schedule_at: String::new(),
        target: String::new(),
        headers: None,
        message: None,
        lease: None,
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn missing_stream_does_not_acknowledge_timer_cancellation() -> anyhow::Result<()> {
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc);

    let result = publish_timeouts(&js, &[purge("workflow.timeouts.promise.missing")]).await;

    assert!(
        result.is_err(),
        "stream lookup failure must remain retryable"
    );
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn refused_purge_does_not_acknowledge_timer_cancellation() -> anyhow::Result<()> {
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc);
    let mut stream = js
        .create_stream(async_nats::jetstream::stream::Config {
            name: STREAM_NAME.into(),
            subjects: vec!["workflow.timeouts.>".into()],
            deny_purge: true,
            ..Default::default()
        })
        .await?;
    let subject = "workflow.timeouts.promise.owned";
    js.publish(subject, "retained timer".into()).await?.await?;

    let result = publish_timeouts(&js, &[purge(subject)]).await;

    assert!(result.is_err(), "a refused purge must remain retryable");
    assert_eq!(stream.info().await?.state.messages, 1);
    Ok(())
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn bootstrap_enables_real_delayed_and_cron_delivery() -> anyhow::Result<()> {
    let (_container, nc) = broker().await?;
    let js = async_nats::jetstream::new(nc.clone());
    ensure_stream(&js, 1).await?;
    let stream = js.get_stream(STREAM_NAME).await?;
    let consumer = stream
        .create_consumer(async_nats::jetstream::consumer::pull::Config {
            filter_subject: "workflow.requests.>".into(),
            ..Default::default()
        })
        .await?;
    let mut delivered = consumer.messages().await?;

    let target = publish_subject("bootstrap");
    let at = chrono::Utc::now() + chrono::Duration::milliseconds(500);
    let timeouts: Vec<_> = [
        ("delayed", format!("@at {}", at.to_rfc3339())),
        ("cron", "* * * * * *".to_owned()),
    ]
    .into_iter()
    .map(|(name, schedule_at)| OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        op: "publish".into(),
        subject: format!("workflow.timeouts.test.{name}"),
        schedule_at,
        target: target.clone(),
        headers: None,
        message: Some(serde_json::value::RawValue::from_string(format!("\"{name}\"")).unwrap()),
        lease: None,
    })
    .collect();
    publish_timeouts(&js, &timeouts).await?;

    let mut names = std::collections::HashSet::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while names.len() < 2 {
            let msg = delivered
                .next()
                .await
                .expect("subscription closed")
                .expect("delivery failed");
            names.insert(serde_json::from_slice::<String>(&msg.payload).unwrap());
        }
    })
    .await
    .expect("broker must deliver both timers without a debug tick or request sweep");
    assert!(names.contains("delayed"));
    assert!(names.contains("cron"));
    Ok(())
}
