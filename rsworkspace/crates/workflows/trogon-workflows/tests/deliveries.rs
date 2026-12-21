use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::{Context, Result, ensure};
use serde_json::json;
use tempfile::tempdir;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_workflows::{
    activation::{Approval, Connector, Envelope, Event},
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
    use async_nats::jetstream::{consumer::pull, stream::Config};
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let subject = "verified.tracker.events";
    let source = js
        .create_stream(Config {
            name: "TRACKER".into(),
            subjects: vec![subject.into()],
            ..Default::default()
        })
        .await?;
    let mut consumer = source
        .create_consumer(pull::Config {
            durable_name: Some("reviews".into()),
            filter_subject: subject.into(),
            ..Default::default()
        })
        .await?;
    let event = delivery();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert(async_nats::header::NATS_MESSAGE_ID, event.id.as_str());
    js.publish_with_headers(subject, headers, serde_json::to_vec(&event)?.into())
        .await?
        .await?;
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
        stream::consume(&js, "TRACKER", "reviews", subject, &Envelope, handle, true),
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
