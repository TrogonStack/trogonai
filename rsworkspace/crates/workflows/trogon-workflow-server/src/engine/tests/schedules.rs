use super::{Engine, worker};
use crate::{
    api::SaveWorkflowRequest,
    schedule::{Scheduler, Subscription},
};
use anyhow::Result;
use async_nats::{
    HeaderMap,
    jetstream::{consumer::pull, stream::Config},
};
use serde_json::json;
use std::{fs, time::Duration};
use tempfile::tempdir;
use tokio::time::timeout;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_scheduler_domain::domain::ScheduleId;
use trogon_workflows::activation::{Connector, ContextRejected};

fn schedule(number: u64) -> ScheduleId {
    ScheduleId::from_recorded(&format!("{number:032x}")).unwrap()
}

fn settings() -> serde_json::Value {
    json!({
        "stream":"T3CODE_DUE",
        "consumer":"reports",
        "subject":"t3code.due.v1.person.alice.report",
        "bindings":[{"schedule_id":schedule(1).to_string(),"workflow":"daily-report"}]
    })
}

fn headers(id: &str, sequence: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, "transport");
    headers.insert("Trogon-Schedule-Id", id);
    headers.insert("Trogon-Schedule-Occurrence-Sequence", sequence);
    headers.insert("Trogon-Schedule-Occurrence-At", "2026-01-01T10:30:00Z");
    headers.insert("Content-Type", "application/json");
    headers
}

#[test]
fn schedules_require_canonical_bindings_and_a_dedicated_consumer() -> Result<()> {
    let subscription: Subscription = serde_json::from_value(settings())?;
    subscription.validate(None)?;
    let mut events: crate::Subscription = serde_json::from_value(json!({
        "stream":"T3CODE_DUE","consumer":"reports","subject":"other"
    }))?;
    assert!(subscription.validate(Some(&events)).is_err());
    events.consumer = "events".into();
    subscription.validate(Some(&events))?;
    events.subject = "t3code.due.v1.person.alice.report".into();
    assert!(subscription.validate(Some(&events)).is_err());

    for (path, value) in [
        ("/stream", json!("")),
        ("/consumer", json!("invalid.*")),
        ("/subject", json!("wildcard.*")),
        ("/subject", json!("empty..token")),
        ("/bindings", json!([])),
        (
            "/bindings",
            json!([settings()["bindings"][0], settings()["bindings"][0]]),
        ),
        ("/bindings/0/schedule_id", json!(schedule(1).as_uuid().to_string())),
        ("/bindings/0/workflow", json!("invalid/name")),
    ] {
        let mut config = settings();
        *config.pointer_mut(path).unwrap() = value;
        let subscription: Subscription = serde_json::from_value(config)?;
        assert!(subscription.validate(None).is_err(), "{path}");
    }
    Ok(())
}

#[test]
fn schedules_reject_ambiguous_headers_and_external_context() -> Result<()> {
    let id = schedule(1).to_string();
    let mut ambiguous = headers(&id, "1");
    ambiguous.append("trogon-schedule-id", schedule(2).to_string().as_str());
    let mut repeated = headers(&id, "1");
    repeated.append("Trogon-Schedule-Occurrence-Sequence", "2");
    let mut duplicate = headers(&id, "1");
    duplicate.append("nats-msg-id", "other");
    for invalid in [
        ambiguous,
        repeated,
        duplicate,
        headers(&id, "0"),
        headers("invalid", "1"),
    ] {
        assert!(Scheduler.decode("transport", &invalid, b"{}").is_err());
    }
    for (key, value) in [
        ("Content-Type", "text/plain"),
        ("trogon-claim-check", "v1"),
        ("Trogon-Schedule-Occurrence-Expired", "false"),
        ("Trogon-Schedule-Occurrence-At", "later"),
    ] {
        let mut invalid = headers(&id, "1");
        invalid.insert(key, value);
        assert!(Scheduler.decode("transport", &invalid, b"{}").is_err());
    }
    let valid = headers(&id, "1");
    assert!(Scheduler.decode("transport", &valid, b"[]").is_err());
    let oversized = serde_json::to_vec(&json!({"title":"x".repeat(1_048_576)}))?;
    assert!(Scheduler.decode("transport", &valid, &oversized).is_err());
    let event = Scheduler.decode("transport", &valid, b"{}")?.unwrap();
    assert!(Scheduler.resolve(&event, "diff").unwrap_err().is::<ContextRejected>());
    Ok(())
}

fn recipe(engine: &Engine, name: &str, enabled: bool, revision: &str) -> Result<String> {
    let source = r#"
inputs: {title: prompt, at: prompt}
on: {source: scheduler.occurrence, inputs: {title: data.title, at: occurrence_at}}
steps:
  - {type: step, id: report, agent: reviewer, prompt: "{{title}} at {{at}}"}
"#;
    Ok(engine
        .catalog
        .save(
            "owner",
            SaveWorkflowRequest {
                name: name.into(),
                recipe: format!("name: {name}{source}"),
                enabled,
                expected_revision: revision.into(),
                ..Default::default()
            },
        )?
        .revision)
}

#[tokio::test]
async fn schedules_dispatch_bound_slots_once_across_restart_without_review_access() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "t3code.due.v1.person.alice.report";
    let stream = js
        .create_stream(Config {
            name: "T3CODE_DUE".into(),
            subjects: vec![subject.into()],
            ..Default::default()
        })
        .await?;
    let mut consumer = stream
        .create_consumer(pull::Config {
            durable_name: Some("reports".into()),
            filter_subject: subject.into(),
            ..Default::default()
        })
        .await?;
    let subscription: Subscription = serde_json::from_value(settings())?;
    let root = tempdir()?;
    let open = || {
        let github = serde_json::from_value(json!({
            "repository":"example/demo","repository_id":42,"token_file":root.path().join("absent"),
            "review_workflow":"daily-report"
        }))?;
        worker(root.path(), "alpha", Some(github))
    };
    let engine = open()?;
    let revision = recipe(&engine, "daily-report", true, "")?;
    recipe(&engine, "other", true, "")?;
    let id = schedule(1);
    let body = br#"{"title":"News"}"#;
    let event = Scheduler
        .decode("transport", &headers(&id.to_string(), "1"), body)?
        .unwrap();
    assert!(engine.deliver(event).unwrap_err().is::<ContextRejected>());
    let mut expired = headers(&id.to_string(), "2");
    expired.insert("Trogon-Schedule-Occurrence-Expired", "true");
    let mut claim = headers(&id.to_string(), "3");
    claim.insert("Trogon-Claim-Check", "v1");
    claim.insert("Trogon-Claim-Key", "unused");
    for (i, mut dispatch) in [
        expired,
        claim,
        headers(&schedule(2).to_string(), "1"),
        headers(&id.as_uuid().to_string(), "1"),
        headers(&id.to_string(), "1"),
        headers(&id.to_string(), "4"),
        headers(&id.to_string(), "5"),
    ]
    .into_iter()
    .enumerate()
    {
        dispatch.insert(async_nats::header::NATS_MESSAGE_ID, format!("dispatch-{i}").as_str());
        let payload: &[u8] = if i == 1 { b"" } else { body };
        js.publish_with_headers(subject, dispatch, payload.to_vec().into())
            .await?
            .await?;
    }
    for _ in 0..4 {
        timeout(Duration::from_secs(10), subscription.consume(&js, &engine, true)).await??;
    }
    assert_eq!(engine.catalog.history("")?.len(), 1);
    drop(engine);
    let engine = open()?;
    timeout(Duration::from_secs(10), subscription.consume(&js, &engine, true)).await??;
    assert!(engine.tick()?);
    assert!(!engine.tick()?);
    assert_eq!(engine.catalog.history("daily-report")?[0].status, "completed");
    assert_eq!(
        fs::read_to_string(engine.catalog.home.join("agent/calls"))?,
        "News at 2026-01-01T10:30:00Z"
    );
    timeout(Duration::from_secs(10), subscription.consume(&js, &engine, true)).await??;
    assert!(engine.tick()?);
    recipe(&engine, "daily-report", false, &revision)?;
    timeout(Duration::from_secs(10), subscription.consume(&js, &engine, true)).await??;
    assert!(!engine.tick()?);
    assert_eq!(engine.catalog.history("daily-report")?.len(), 2);
    assert!(engine.catalog.history("other")?.is_empty());
    let info = consumer.info().await?;
    assert_eq!(info.num_ack_pending, 0);
    assert_eq!(info.num_pending, 0);
    Ok(())
}
