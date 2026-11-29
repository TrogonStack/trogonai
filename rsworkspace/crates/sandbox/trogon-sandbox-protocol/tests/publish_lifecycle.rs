//! Lifecycle publishing that logs instead of failing, against a real `nats-server`.

use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_contract::{LifecycleEvent, SandboxId};

use trogon_sandbox_protocol::{LifecyclePublishError, publish_lifecycle, store_lifecycle};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn a_subject_no_stream_captures_is_logged_and_never_fails() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let event = LifecycleEvent::Started {
        sandbox_id: SandboxId::new("sandbox-1")?,
    };
    let js = server.jetstream().await;
    publish_lifecycle(&js, "sandbox.lifecycle.nobody-captures", &event).await;
    // No stream acknowledges the event, so it is reported as not stored rather than passing as sent.
    let stored = store_lifecycle(&js, "sandbox.lifecycle.nobody-captures", &event).await;
    assert!(matches!(stored, Err(LifecyclePublishError::Publish(_))), "{stored:?}");
    // The logged message carries JetStream's reason, not only that the event was lost.
    let message = stored.err().map(|error| error.to_string()).unwrap_or_default();
    assert!(
        message.len() > "the lifecycle event was not stored: ".len(),
        "{message}"
    );
    Ok(())
}

#[tokio::test]
async fn a_captured_event_is_stored() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context
        .create_stream(async_nats::jetstream::stream::Config {
            name: "lifecycle_fixture".into(),
            subjects: vec!["sandbox.lifecycle.captured".into()],
            ..Default::default()
        })
        .await?;
    let event = LifecycleEvent::Started {
        sandbox_id: SandboxId::new("sandbox-1")?,
    };
    publish_lifecycle(&context, "sandbox.lifecycle.captured", &event).await;
    // The publish returns only once the stream has acknowledged storing the event.
    let mut stream = context.get_stream("lifecycle_fixture").await?;
    assert_eq!(stream.info().await?.state.messages, 1);
    Ok(())
}

#[tokio::test]
async fn an_event_too_large_to_publish_is_logged_and_never_fails() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let event = LifecycleEvent::Failed {
        sandbox_id: SandboxId::new("sandbox-1")?,
        error: "x".repeat(8 * 1024 * 1024),
    };
    publish_lifecycle(&server.jetstream().await, "sandbox.lifecycle.too-large", &event).await;
    Ok(())
}
