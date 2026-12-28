use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, ensure};
use async_nats::jetstream::{
    self,
    consumer::{PullConsumer, pull},
    object_store::GetError,
    stream::Config,
};
use futures_util::StreamExt;
use serde_json::json;
use tempfile::tempdir;
use trogon_nats::jetstream::{
    ClaimBucket, ClaimCheckPublisher, ClaimResolveError, ClaimRetention, HEADER_CLAIM_BUCKET, HEADER_CLAIM_CHECK,
    HEADER_CLAIM_KEY, MaxPayload, NatsJetStreamClient, NatsObjectStore,
};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_workflows::{
    activation::{Approval, Connector, Envelope, Event, On},
    journal::{Journal, QueueDecision, Start},
    recipe,
    runtime::{Request, Runner},
    stream,
};

const RECIPE: &str = r#"
name: review
inputs: {title: prompt}
on:
  source: tracker.issue
  filters: {state: [new, reopened]}
  inputs: {title: issue.title}
steps:
  - {type: step, id: review, agent: reviewer, prompt: "Review {{title}}", modelId: fast, effortLevel: high}
  - {type: step, id: draft, agent: editor, prompt: "Draft {{previous.output}}"}
"#;

fn delivery() -> Event {
    Event {
        source: "tracker.issue".into(),
        id: "delivery".into(),
        payload: json!({"state":"new","issue":{"title":"test"}}),
        approval: None,
    }
}

#[derive(Default)]
struct Agent {
    calls: AtomicUsize,
    interrupt: bool,
}

impl Runner for Agent {
    fn run(&self, r: &Request) -> Result<String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        match r.agent.as_str() {
            "reviewer" => {
                ensure!(
                    r.prompt == "Review test"
                        && r.model.as_deref() == Some("fast")
                        && r.effort.as_deref() == Some("high")
                );
                Ok("findings".into())
            }
            "editor" => {
                ensure!(r.prompt == "Draft findings");
                ensure!(!self.interrupt, "lost response");
                Ok("private draft".into())
            }
            _ => anyhow::bail!("unknown agent"),
        }
    }
}

fn start(event: &Event) -> Start<'_> {
    Start::Delivery {
        event,
        approved_revision: None,
    }
}

#[test]
fn lost_response_requires_evidence_and_never_dispatches_twice() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("review.yaml");
    std::fs::write(
        &file,
        RECIPE.replace("inputs: {title: issue.title}", "context: {title: summary}"),
    )?;
    let connector = ContextSource::default();
    let recipe = recipe::load(&file)?;
    let path = dir.path().join("journal");
    let agent = Agent {
        interrupt: true,
        ..Default::default()
    };
    let event = delivery();
    let journal = Journal::open(&path)?;
    let error = journal
        .start(&recipe, start(&event), "v1", &agent, &connector)
        .err()
        .context("expected interruption")?;
    let message = error.to_string();
    let id = message.split_whitespace().nth(1).context("run id")?;
    drop(journal);
    let journal = Journal::open(&path)?;
    assert!(journal.start(&recipe, start(&event), "v1", &agent, &connector).is_err());
    journal.reconcile(id, "/draft", "confirmed draft")?;
    assert!(journal.reconcile(id, "/draft", "replacement").is_err());
    let outcome = journal
        .start(&recipe, start(&event), "v1", &agent, &connector)?
        .context("missing run")?;
    assert_eq!(outcome.output, "confirmed draft");
    assert!(journal.start(&recipe, start(&event), "v2", &agent, &connector).is_err());
    let mut changed = event.clone();
    changed.payload["issue"]["title"] = json!("different");
    assert!(
        journal
            .start(&recipe, start(&changed), "v1", &agent, &connector)
            .is_err()
    );
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    assert_eq!(connector.0.load(Ordering::SeqCst), 1);
    Ok(())
}

#[tokio::test]
async fn normalized_delivery_starts_one_run_and_is_acknowledged() -> Result<()> {
    check_delivery(None).await
}

#[tokio::test]
async fn claim_check_is_resolved_before_decode_and_acknowledgment() -> Result<()> {
    check_delivery(Some(ClaimBucket::new("workflow-claims")?)).await
}

async fn check_delivery(claim_bucket: Option<ClaimBucket>) -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "verified.tracker.events";
    let mut consumer = delivery_consumer(&js, subject).await?;
    let event = delivery();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, event.id.as_str());
    let body = serde_json::to_vec(&event)?.into();
    if let Some(bucket) = &claim_bucket {
        let binding =
            NatsObjectStore::provision_claim_bucket(&js, bucket.clone(), ClaimRetention::EventSourced).await?;
        let publisher = ClaimCheckPublisher::new(
            NatsJetStreamClient::new(js.clone()),
            binding,
            MaxPayload::from_server_limit(1),
        );
        let result = publisher
            .publish_event(subject.into(), headers, body, std::time::Duration::from_secs(5))
            .await;
        ensure!(result.is_ok(), "claim publication failed");
    } else {
        js.publish_with_headers(subject, headers, body).await?.await?;
    }
    let dir = tempdir()?;
    let file = dir.path().join("review.yml");
    std::fs::write(&file, RECIPE)?;
    let recipe = recipe::load(&file)?;
    let journal = Journal::open(&dir.path().join("journal"))?;
    let agent = Agent::default();
    let handle = |delivery: Event| -> Result<()> {
        let outcome = journal
            .start(&recipe, start(&delivery), "v1", &agent, &Envelope)?
            .context("missing run")?;
        ensure!(outcome.output == "private draft");
        Ok(())
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        stream::consume(
            &js,
            stream::Subscription {
                stream: "TRACKER",
                consumer: "reviews",
                subject,
                claim_bucket,
            },
            &Envelope,
            handle,
            true,
        ),
    )
    .await??;
    assert_eq!(consumer.info().await?.num_ack_pending, 0);
    handle(event)?;
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[derive(Default)]
struct ContextSource(AtomicUsize);

impl Connector for ContextSource {
    fn identity(&self) -> serde_json::Value {
        json!("tracker")
    }
    fn decode(&self, id: &str, headers: &async_nats::HeaderMap, body: &[u8]) -> Result<Option<Event>> {
        Envelope.decode(id, headers, body)
    }
    fn resolve(&self, _: &Event, key: &str) -> Result<serde_json::Value> {
        ensure!(key == "summary");
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!("test"))
    }
}

#[test]
fn approval_and_replay_precede_context_resolution() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("review.yaml");
    std::fs::write(
        &file,
        RECIPE.replace("inputs: {title: issue.title}", "context: {title: summary}"),
    )?;
    let recipe = recipe::load(&file)?;
    let path = dir.path().join("runs");
    let journal = Journal::open(&path)?;
    let mut event = delivery();
    event.approval = Some(Approval {
        revision: "rev-1".into(),
        subject: "Project report".into(),
    });
    let agent = Agent::default();
    let connector = ContextSource::default();
    let QueueDecision::Pending { id, revision } = journal.queue_if_needed(&recipe, &event, "v1")? else {
        anyhow::bail!("missing approval")
    };
    let journal = Journal::open(&path)?;
    let open = journal.approvals()?;
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].subject, "Project report");
    assert_eq!(open[0].revision, revision);
    assert_eq!(open[0].run_id, id);
    assert!(journal.pending(&id, &recipe, "changed").is_err());
    assert!(journal.start(&recipe, start(&event), "v1", &agent, &connector).is_err());
    let mut downgraded = event.clone();
    downgraded.approval = None;
    assert!(
        journal
            .start(&recipe, start(&downgraded), "v1", &agent, &connector)
            .is_err()
    );
    let saved = journal.pending(&id, &recipe, "v1")?;
    let approved = |rev: &str| {
        journal.start(
            &recipe,
            Start::Delivery {
                event: &saved,
                approved_revision: Some(rev),
            },
            "v1",
            &agent,
            &connector,
        )
    };
    assert!(approved("rev-2").is_err());
    assert_eq!(connector.0.load(Ordering::SeqCst), 0);
    assert_eq!(agent.calls.load(Ordering::SeqCst), 0);
    event.payload["state"] = json!("reopened");
    assert!(journal.queue_if_needed(&recipe, &event, "v1").is_err());
    for _ in 0..2 {
        let output = approved("rev-1")?.context("expected approval to execute")?;
        assert_eq!(id, output.run_id);
    }
    assert!(journal.approvals()?.is_empty());
    assert!(matches!(
        journal.queue_if_needed(&recipe, &saved, "v1")?,
        QueueDecision::Completed
    ));
    assert_eq!(connector.0.load(Ordering::SeqCst), 1);
    assert_eq!(agent.calls.load(Ordering::SeqCst), 2);
    Ok(())
}

#[test]
fn releasing_an_unstarted_reservation_requires_matching_attempt_and_evidence() -> Result<()> {
    let dir = tempdir()?;
    let file = dir.path().join("review.yaml");
    std::fs::write(&file, RECIPE)?;
    let recipe = recipe::load(&file)?;
    let journal = Journal::open(&dir.path().join("runs"))?;
    let event = delivery();
    let agent = Agent {
        interrupt: true,
        ..Default::default()
    };
    let interrupted = || {
        journal
            .start(&recipe, start(&event), "v1", &agent, &Envelope)
            .err()
            .context("expected interruption")
    };
    let message = interrupted()?.to_string();
    let id = message.split_whitespace().nth(1).context("run id")?;
    let evidence = "verified no agent process launched";
    assert!(journal.release(id, "/review", 1, evidence).is_err());
    assert!(journal.release(id, "/draft", 2, " ").is_err());
    journal.release(id, "/draft", 2, evidence)?;
    interrupted()?;
    assert!(journal.release(id, "/draft", 2, evidence).is_err());
    interrupted()?;
    assert_eq!(agent.calls.load(Ordering::SeqCst), 3);
    journal.reconcile(id, "/draft", "result")?;
    let output = journal
        .start(&recipe, start(&event), "v1", &agent, &Envelope)?
        .context("expected run")?;
    assert_eq!(output.output, "result");
    Ok(())
}

async fn delivery_consumer(js: &jetstream::Context, subject: &str) -> Result<PullConsumer> {
    let source = js
        .create_stream(Config {
            name: "TRACKER".into(),
            subjects: vec![subject.into()],
            ..Default::default()
        })
        .await?;
    let consumer = source
        .create_consumer(pull::Config {
            durable_name: Some("reviews".into()),
            filter_subject: subject.into(),
            max_ack_pending: 1,
            ..Default::default()
        })
        .await?;
    Ok(consumer)
}

fn bucket_claim_headers(id: &str, bucket: &str) -> async_nats::HeaderMap {
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, id);
    headers.insert(HEADER_CLAIM_CHECK, "v1");
    headers.insert(HEADER_CLAIM_KEY, "missing");
    headers.insert(HEADER_CLAIM_BUCKET, bucket);
    headers
}

async fn consume_claim(js: &jetstream::Context, subject: &str, claim_bucket: Option<ClaimBucket>) -> Result<()> {
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream::consume(
            js,
            stream::Subscription {
                stream: "TRACKER",
                consumer: "reviews",
                subject,
                claim_bucket,
            },
            &Envelope,
            |_| anyhow::bail!("unexpected delivery"),
            true,
        ),
    )
    .await?
}

#[tokio::test]
async fn claim_bucket_failures_leave_mismatches_and_fetch_errors_pending() -> Result<()> {
    for named in ["another-bucket", "workflow-claims"] {
        let server = JetStreamTestServer::start().await;
        let js = server.jetstream().await;
        let subject = "verified.tracker.events";
        let mut consumer = delivery_consumer(&js, subject).await?;
        let bucket = ClaimBucket::new("workflow-claims")?;
        NatsObjectStore::provision_claim_bucket(&js, bucket.clone(), ClaimRetention::EventSourced).await?;
        js.publish_with_headers(subject, bucket_claim_headers("valid-bucket", named), Default::default())
            .await?
            .await?;
        let error = consume_claim(&js, subject, Some(bucket))
            .await
            .err()
            .context("claim was acknowledged")?;
        let error = error.downcast::<ClaimResolveError<GetError>>()?;
        if named == "another-bucket" {
            assert!(matches!(error, ClaimResolveError::BucketMismatch { .. }));
        } else {
            assert!(matches!(error, ClaimResolveError::StoreFailed(_)));
        }
        assert_eq!(consumer.info().await?.num_ack_pending, 1);
    }
    Ok(())
}

#[tokio::test]
async fn unconfigured_listener_terminates_invalid_bucket_names_but_keeps_valid_claims_pending() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "verified.tracker.events";
    let mut consumer = delivery_consumer(&js, subject).await?;
    let client = server.client().await;
    let mut terminations = client
        .subscribe("$JS.EVENT.ADVISORY.CONSUMER.MSG_TERMINATED.TRACKER.reviews")
        .await?;
    client.flush().await?;
    let invalid = js
        .publish_with_headers(
            subject,
            bucket_claim_headers("invalid", "bad bucket"),
            Default::default(),
        )
        .await?
        .await?;
    consume_claim(&js, subject, None).await?;
    let termination = tokio::time::timeout(std::time::Duration::from_secs(10), terminations.next())
        .await?
        .context("missing termination advisory")?;
    let advisory: serde_json::Value = serde_json::from_slice(&termination.payload)?;
    assert_eq!(advisory["stream_seq"], invalid.sequence);
    assert_eq!(consumer.info().await?.num_ack_pending, 0);

    js.publish_with_headers(
        subject,
        bucket_claim_headers("valid", "workflow-claims"),
        Default::default(),
    )
    .await?
    .await?;
    let error = consume_claim(&js, subject, None)
        .await
        .err()
        .context("valid claim was acknowledged")?;
    assert_eq!(error.to_string(), "claim check requires --claim-bucket");
    assert_eq!(consumer.info().await?.num_ack_pending, 1);
    Ok(())
}

#[tokio::test]
async fn invalid_deliveries_are_terminal_but_retryable_failures_remain_pending() -> Result<()> {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "verified.tracker.events";
    let mut consumer = delivery_consumer(&js, subject).await?;
    let on: On = serde_json::from_value(json!({
        "source": "tracker.issue", "inputs": {"title": "issue.title"}
    }))?;
    let event = delivery();
    let rejected = Event {
        id: "rejected".into(),
        payload: json!({"issue": {}}),
        ..event.clone()
    };
    let client = server.client().await;
    let mut terminations = client
        .subscribe("$JS.EVENT.ADVISORY.CONSUMER.MSG_TERMINATED.TRACKER.reviews")
        .await?;
    client.flush().await?;
    let malformed = Event {
        id: "malformed-claim".into(),
        ..event.clone()
    };
    let mut claim_headers = async_nats::HeaderMap::new();
    claim_headers.insert(async_nats::header::NATS_MESSAGE_ID, malformed.id.as_str());
    claim_headers.insert(HEADER_CLAIM_CHECK, "invalid-version");
    let malformed_ack = js
        .publish_with_headers(subject, claim_headers, serde_json::to_vec(&malformed)?.into())
        .await?
        .await?;
    let bucket = ClaimBucket::new("workflow-claims")?;
    NatsObjectStore::provision_claim_bucket(&js, bucket.clone(), ClaimRetention::EventSourced).await?;
    let mut missing_key_headers = async_nats::HeaderMap::new();
    missing_key_headers.insert(async_nats::header::NATS_MESSAGE_ID, "missing-claim-key");
    missing_key_headers.insert(HEADER_CLAIM_CHECK, "v1");
    let missing_key_ack = js
        .publish_with_headers(subject, missing_key_headers, Default::default())
        .await?
        .await?;
    let invalid_bucket_ack = js
        .publish_with_headers(
            subject,
            bucket_claim_headers("bad-bucket", "invalid bucket"),
            Default::default(),
        )
        .await?
        .await?;
    let mut terminal = vec![malformed_ack, missing_key_ack, invalid_bucket_ack];
    for (id, body) in [
        ("bad", b"{".to_vec()),
        (rejected.id.as_str(), serde_json::to_vec(&rejected)?),
        (event.id.as_str(), serde_json::to_vec(&event)?),
    ] {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(async_nats::header::NATS_MESSAGE_ID, id);
        let ack = js.publish_with_headers(subject, headers, body.into()).await?.await?;
        if id != event.id {
            terminal.push(ack);
        }
    }
    let mut handled = Vec::new();
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        stream::consume(
            &js,
            stream::Subscription {
                stream: "TRACKER",
                consumer: "reviews",
                subject,
                claim_bucket: Some(bucket),
            },
            &Envelope,
            |event| {
                let inputs = on.inputs(&event, &Envelope);
                handled.push(event);
                inputs.context("resolve context")?;
                anyhow::bail!("temporary handler failure")
            },
            false,
        ),
    )
    .await?;
    assert_eq!(handled, [rejected, event]);
    assert_eq!(
        result.err().context("expected handler failure")?.to_string(),
        "temporary handler failure"
    );
    assert_eq!(consumer.info().await?.num_ack_pending, 1);
    for ack in terminal {
        let termination = tokio::time::timeout(std::time::Duration::from_secs(10), terminations.next())
            .await?
            .context("missing termination advisory")?;
        let advisory: serde_json::Value = serde_json::from_slice(&termination.payload)?;
        assert_eq!(advisory["stream_seq"], ack.sequence);
    }
    Ok(())
}
